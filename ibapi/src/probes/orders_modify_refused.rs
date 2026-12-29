use std::time::{Duration, Instant};

use ibapi::contracts::Contract;
use ibapi::orders::{Action, Order};
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::{aapl, details_with_rule, increment_at, recent_lows, smart_stock};
use crate::orders::{self, is_working, limit, Listing, Row};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 908;

pub const PROBE: Probe = Probe {
    name: "orders_modify_refused",
    question: "Is a working order still working after TWS refuses a modify of it, and what does a cancel racing that modify do?",
    steps: &[
        "AAPL: modify a resting order to an off-tick price, list it, modify it validly",
        "7203 (TSEJ): modify its size below the board lot of 100",
        "AAPL: send a refused modify and a cancel back to back, then a cancel and a modify back to back",
        "with --lse: the off-tick and racing cases on SHEL, where the order is Submitted",
    ],
    expected: "the refused modify changes nothing and the order keeps working; a cancel behind it still cancels; a modify behind a cancel does not revive the order",
    places: "AAPL BUY LMT 1.00; 7203 BUY 100 and with --lse SHEL BUY 1, SMART-routed limits 25 percent below the market (7203 near 2000 JPY without bars); all cancelled",
    duration: "1 minute",
    needs: Need::Nothing,
    options: &[("--lse", "add the cases on a Submitted SHEL order; needs LSE open")],
    clients: &[CLIENT],
};

fn error(why: String) -> Error {
    Error::InvalidArgument(why)
}

/// A working order to modify: what was sent, and the price a refused modify asks for.
struct Working {
    label: &'static str,
    contract: Contract,
    order: Order,
    refused: Order,
}

async fn send(run: &Run, client: &Client, contract: &Contract, id: i32, order: &Order) -> Result<(), Error> {
    run.line("order", format!("send order {id}: {} quantity={} lmt={:?}", contract.symbol, order.total_quantity, order.limit_price));
    client.submit_order(id, contract, order).await
}

async fn row(run: &Run, client: &Client, id: i32) -> Result<Option<Row>, Error> {
    orders::find(run, client, Listing::Open, id).await.map_err(error)
}

fn shown(row: &Option<Row>) -> String {
    row.as_ref().map_or("absent".into(), |r| format!("{} quantity={} lmt={:?}", r.status, r.quantity, r.limit_price))
}

/// Places the order and waits until it has a working status.
async fn place(run: &Run, client: &Client, updates: &Updates, case: &Working) -> Result<Option<i32>, Error> {
    let id = client.next_order_id();
    let from = Instant::now();
    send(run, client, &case.contract, id, &case.order).await?;
    let deadline = from + Duration::from_secs(15);
    while Instant::now() < deadline && !updates.last_status(id, from).is_some_and(|s| is_working(&s)) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let working = row(run, client, id).await?.is_some_and(|r| is_working(&r.status));
    Ok(working.then_some(id))
}

async fn remove(run: &Run, client: &Client, id: i32) -> Result<(), Error> {
    orders::cancel(run, client, id, Duration::from_secs(4)).await?;
    Ok(())
}

/// A refused modify alone, then a valid one.
async fn refused_alone(run: &Run, client: &Client, updates: &Updates, case: &Working) -> Result<Finding, Error> {
    let claim = format!("{}: the refused modify leaves the order working with its old terms, and a valid modify is then accepted", case.label);
    let Some(id) = place(run, client, updates, case).await? else {
        return Ok(Finding::not_observed(claim, "the order never had a working status"));
    };
    let from = Instant::now();
    send(run, client, &case.contract, id, &case.refused).await?;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let codes = updates.codes(id, from);
    let after = row(run, client, id).await?;
    let unchanged = after.as_ref().is_some_and(|r| is_working(&r.status) && r.quantity == case.order.total_quantity && r.limit_price == case.order.limit_price);
    let mut valid = case.order.clone();
    valid.total_quantity *= 2.0;
    send(run, client, &case.contract, id, &valid).await?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let modified = row(run, client, id).await?;
    let accepted = modified.as_ref().is_some_and(|r| is_working(&r.status) && r.quantity == valid.total_quantity);
    remove(run, client, id).await?;
    Ok(Finding::new(
        claim,
        Verdict::judge(!codes.is_empty() && unchanged && accepted, !codes.is_empty() && (!unchanged || !accepted)),
        vec![
            format!("refused modify of order {id} drew {codes:?}; listed afterwards: {}", shown(&after)),
            format!("after the valid modify: {}", shown(&modified)),
        ],
    ))
}

/// A refused modify and a cancel back to back.
async fn cancel_behind(run: &Run, client: &Client, updates: &Updates, case: &Working) -> Result<Finding, Error> {
    let claim = format!("{}: a cancel sent right after a refused modify still cancels the order", case.label);
    let Some(id) = place(run, client, updates, case).await? else {
        return Ok(Finding::not_observed(claim, "the order never had a working status"));
    };
    let from = Instant::now();
    send(run, client, &case.contract, id, &case.refused).await?;
    remove(run, client, id).await?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let after = row(run, client, id).await?;
    let sequence = updates.sequence(id, from);
    let cancelled = after.is_none() && sequence.iter().any(|s| s == "Cancelled" || s == "ApiCancelled");
    Ok(Finding::new(
        claim,
        Verdict::judge(cancelled, after.is_some()),
        vec![format!("order {id}: {sequence:?}; listed afterwards: {}", shown(&after))],
    ))
}

/// A cancel and a modify back to back.
async fn modify_behind(run: &Run, client: &Client, updates: &Updates, case: &Working) -> Result<Finding, Error> {
    let claim = format!("{}: a modify sent right after a cancel does not revive the order", case.label);
    let Some(id) = place(run, client, updates, case).await? else {
        return Ok(Finding::not_observed(claim, "the order never had a working status"));
    };
    let from = Instant::now();
    let mut valid = case.order.clone();
    valid.total_quantity *= 2.0;
    drop(client.cancel_order(id).await?);
    send(run, client, &case.contract, id, &valid).await?;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let after = row(run, client, id).await?;
    let sequence = updates.sequence(id, from);
    let revived = after.as_ref().is_some_and(|r| r.status != "PendingCancel");
    if after.is_some() {
        remove(run, client, id).await?;
    }
    Ok(Finding::new(
        claim,
        Verdict::judge(after.is_none(), revived),
        vec![format!("order {id}: {sequence:?}; listed afterwards: {}", shown(&after))],
    ))
}

fn round6(value: f64) -> f64 {
    (value * 1e6).round() / 1e6
}

/// A limit 25 percent below the lowest recent bar (or below `usual` where the account has no
/// bars), on the market rule's grid, with the tick
/// there. For a contract with a price magnifier the rule rows are in the contract currency.
async fn resting_price(run: &Run, client: &Client, contract: &Contract, usual: Option<f64>) -> Result<(Contract, f64, f64), Error> {
    let (details, rows) = details_with_rule(client, contract).await?;
    let magnifier = f64::from(details.price_magnifier.max(1));
    let lowest = match recent_lows(client, &details.contract).await {
        Ok((lows, _)) => lows.into_iter().reduce(f64::min),
        Err(e) => {
            run.line("price", format!("{}: no bars: {e}", contract.symbol));
            usual
        }
    };
    let lowest = lowest.ok_or_else(|| error(format!("{}: no reference price", contract.symbol)))?;
    let target = lowest * 0.75;
    let tick = increment_at(&rows, target / magnifier).ok_or_else(|| error("no increment at the price".into()))? * magnifier;
    let price = round6((target / tick).floor() * tick);
    run.line("price", format!("{}: lowest recent low {lowest}, limit {price}, tick {tick}", contract.symbol));
    Ok((contract.clone(), price, tick))
}

fn case(label: &'static str, contract: Contract, quantity: f64, price: f64, change: impl Fn(&mut Order)) -> Working {
    let order = limit(Action::Buy, quantity, price);
    let mut refused = order.clone();
    change(&mut refused);
    Working { label, contract, order, refused }
}

pub async fn run(run: Run, args: Args) -> Outcome {
    let client = tws::connect(&run, CLIENT).await?;
    let updates = Updates::watch(&run, &client, "client").await?;
    let mut findings = Vec::new();

    let off_tick = case("AAPL off-tick price", aapl(), 1.0, 1.0, |o| o.limit_price = Some(1.001));
    findings.push(refused_alone(&run, &client, &updates, &off_tick).await?);
    match resting_price(&run, &client, &smart_stock("7203", "TSEJ", "JPY"), Some(2600.0)).await {
        Ok((contract, price, _)) => {
            let below_lot = case("7203 size below the lot", contract, 100.0, price, |o| o.total_quantity = 50.0);
            findings.push(refused_alone(&run, &client, &updates, &below_lot).await?);
        }
        Err(e) => findings.push(Finding::not_observed("7203 size below the lot: the refused modify leaves the order working", e.to_string())),
    }
    findings.push(cancel_behind(&run, &client, &updates, &off_tick).await?);
    findings.push(modify_behind(&run, &client, &updates, &off_tick).await?);

    if args.has("--lse") {
        let (contract, price, tick) = resting_price(&run, &client, &smart_stock("SHEL", "LSE", "GBP"), None).await?;
        let shel = case("SHEL off-tick price", contract, 1.0, price, |o| o.limit_price = Some(round6(price + tick / 2.0)));
        findings.push(refused_alone(&run, &client, &updates, &shel).await?);
        findings.push(cancel_behind(&run, &client, &updates, &shel).await?);
        findings.push(modify_behind(&run, &client, &updates, &shel).await?);
    }
    client.disconnect().await;
    Ok(findings)
}
