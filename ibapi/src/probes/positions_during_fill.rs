//! Whether a position reply counts exactly the executions listed right before and right after it.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use ibapi::accounts::PositionUpdate;
use ibapi::contracts::Contract;
use ibapi::orders::{Action, ExecutionFilter, ExecutionSide, Executions};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::mes_months;
use crate::orders::{self, market, next_before};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 899;
const ORDERS: usize = 20;
const WATCH: Duration = Duration::from_secs(3);
const FILL_WAIT: Duration = Duration::from_secs(10);
const CLOSE: &str = "--close";
const PAUSE: Duration = Duration::from_millis(70);

pub const PROBE: Probe = Probe {
    name: "positions_during_fill",
    question: "Does a position reply count exactly the executions listed right before and right after it, also while an order fills?",
    steps: &[
        "buy and sell one MES at market, 10 times each",
        "around each fill, request executions, positions, and executions again, about every 0.1 s",
        "compare each position with the executions, where both execution lists agree",
    ],
    expected: "it does: all 1,309 replies of two runs on 2026-12-29 whose two execution lists were equal",
    places: "20 MES market orders of one contract, bought and sold in turn; the position ends where it began",
    duration: "2 minutes",
    needs: Need::MarketOpen("CME"),
    options: &[(CLOSE, "only close the MES position an interrupted run left")],
    clients: &[CLIENT],
};

/// One read of executions, position, and executions.
#[derive(Debug)]
struct Pass {
    before: HashSet<String>,
    position: f64,
    after: HashSet<String>,
    /// The signed quantity of the executions in `after`.
    executed: f64,
}

#[derive(Debug, PartialEq, Eq)]
enum Reading {
    /// An execution arrived between the two lists.
    Moved,
    Agrees,
    Differs,
}

impl Pass {
    fn read(&self, base: f64) -> Reading {
        if self.before != self.after {
            Reading::Moved
        } else if self.position == base + self.executed {
            Reading::Agrees
        } else {
            Reading::Differs
        }
    }
}

/// The ids and the signed quantity of this client's executions in the contract.
async fn executed(client: &Client, contract_id: i32) -> Result<(HashSet<String>, f64), Error> {
    let filter = ExecutionFilter {
        client_id: Some(CLIENT),
        ..Default::default()
    };
    let mut stream = client.executions(filter).await?;
    let (mut ids, mut quantity) = (HashSet::new(), 0.0);
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Some(item) = next_before(&mut stream, deadline).await {
        match item? {
            SubscriptionItem::Data(Executions::ExecutionData(row))
                if row.contract.contract_id == contract_id =>
            {
                if ids.insert(row.execution.execution_id) {
                    quantity += match row.execution.side {
                        ExecutionSide::Bought => row.execution.shares,
                        ExecutionSide::Sold => -row.execution.shares,
                    };
                }
            }
            _ => {}
        }
    }
    Ok((ids, quantity))
}

/// The position in the contract; `None` when the reply did not reach its end.
async fn position(client: &Client, contract_id: i32) -> Result<Option<f64>, Error> {
    let mut stream = client.positions().await?;
    let mut held = 0.0;
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Some(item) = next_before(&mut stream, deadline).await {
        match item? {
            SubscriptionItem::Data(PositionUpdate::Position(row))
                if row.contract.contract_id == contract_id =>
            {
                held = row.position;
            }
            SubscriptionItem::Data(PositionUpdate::End) => return Ok(Some(held)),
            _ => {}
        }
    }
    Ok(None)
}

async fn passes(client: &Client, contract_id: i32) -> Result<Vec<Pass>, Error> {
    let started = Instant::now();
    let mut passes = Vec::new();
    while started.elapsed() < WATCH {
        let (before, _) = executed(client, contract_id).await?;
        let held = position(client, contract_id).await?;
        let (after, executed) = executed(client, contract_id).await?;
        if let Some(position) = held {
            passes.push(Pass {
                before,
                position,
                after,
                executed,
            });
        }
        tokio::time::sleep(PAUSE).await;
    }
    Ok(passes)
}

/// Trades the position in `contract` to `wanted`, and returns the position left.
async fn trade_to(
    run: &Run,
    client: &Client,
    contract: &Contract,
    wanted: f64,
) -> Result<Option<f64>, Error> {
    let Some(held) = position(client, contract.contract_id).await? else {
        return Ok(None);
    };
    if held == wanted {
        return Ok(Some(held));
    }
    let action = if held < wanted { Action::Buy } else { Action::Sell };
    let id = client.next_order_id();
    let order = market(action, (wanted - held).abs());
    let placed = orders::place(run, client, id, contract, &order, FILL_WAIT).await?;
    if !orders::statuses(&placed).iter().any(|s| s == "Filled") {
        orders::cancel(run, client, id, WATCH).await?;
    }
    position(client, contract.contract_id).await
}

pub async fn run(run: Run, args: Args) -> Outcome {
    const CLAIM: &str = "A position reply between two equal execution lists counts exactly those executions";
    let client = tws::connect(&run, CLIENT).await?;
    let _updates = Updates::watch(&run, &client, "client").await?;
    let [contract, _] = mes_months(&client).await?;
    let id = contract.contract_id;
    if args.has(CLOSE) {
        let left = trade_to(&run, &client, &contract, 0.0).await?;
        run.line("positions", format!("MES position now {left:?}"));
        client.disconnect().await;
        return Ok(vec![Finding::not_observed(CLAIM, "--close only closes the position")]);
    }
    let (_, executed_before) = executed(&client, id).await?;
    let Some(held_before) = position(&client, id).await? else {
        return Ok(vec![Finding::not_observed(CLAIM, "no complete position reply")]);
    };
    let base = held_before - executed_before;
    let (mut moved, mut agree, mut differ, mut fills) = (0, 0, Vec::new(), 0);
    for number in 0..ORDERS {
        let action = if number % 2 == 0 {
            Action::Buy
        } else {
            Action::Sell
        };
        let order_id = client.next_order_id();
        let order = market(action, 1.0);
        let (replies, passes) = tokio::join!(
            orders::place(&run, &client, order_id, &contract, &order, WATCH),
            passes(&client, id)
        );
        let filled = orders::statuses(&replies?).iter().any(|s| s == "Filled");
        for (index, pass) in passes?.into_iter().enumerate() {
            match pass.read(base) {
                Reading::Moved => moved += 1,
                Reading::Agrees => agree += 1,
                Reading::Differs => {
                    let text = format!(
                        "order {order_id} pass {index}: position {}, executions sum to {}",
                        pass.position,
                        base + pass.executed
                    );
                    run.line("differs", &text);
                    differ.push(text);
                }
            }
        }
        if filled {
            fills += 1;
        } else {
            orders::cancel(&run, &client, order_id, WATCH).await?;
        }
    }
    let held_after = trade_to(&run, &client, &contract, held_before).await?;
    run.line(
        "positions",
        format!("MES before {held_before} after {held_after:?}"),
    );
    client.disconnect().await;
    let mut evidence = vec![format!(
        "{fills} fills; passes: {agree} agree, {} differ, {moved} with an execution in between",
        differ.len()
    )];
    let refuted = !differ.is_empty();
    evidence.extend(differ);
    Ok(vec![Finding::new(
        CLAIM,
        Verdict::judge(!refuted && fills >= ORDERS / 2, refuted),
        evidence,
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_counts_only_between_equal_lists() {
        let ids = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<HashSet<_>>();
        let pass = |before: &[&str], position, after: &[&str], executed| Pass {
            before: ids(before),
            position,
            after: ids(after),
            executed,
        };
        assert_eq!(pass(&["a"], 3.0, &["a"], 1.0).read(2.0), Reading::Agrees);
        assert_eq!(pass(&["a"], 2.0, &["a"], 1.0).read(2.0), Reading::Differs);
        assert_eq!(pass(&["a"], 2.0, &["a", "b"], 1.0).read(2.0), Reading::Moved);
    }
}
