use std::time::{Duration, Instant};

use ibapi::contracts::{ComboLeg, Contract, Currency, Exchange, LegAction, SecurityType};
use ibapi::orders::{Action, ExecutionFilter, Executions};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::positions;
use crate::orders::{self, market, next_before};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 912;

pub const PROBE: Probe = Probe {
    name: "orders_combo_fills",
    question: "How are the fills of a futures calendar spread reported: which executions and which commission reports?",
    steps: &["resolve the two nearest MES months", "buy one calendar spread at market, then sell it back", "read the executions of both orders and their commission reports"],
    expected: "each fill is one BAG execution plus one per leg under one perm id; commission reports come for the legs only",
    places: "MES calendar spread bought and sold back at market, one contract a leg",
    duration: "30 s",
    needs: Need::MarketOpen("CME"),
    options: &[],
    clients: &[CLIENT],
};

/// The two nearest MES months.
async fn months(client: &Client) -> Result<[Contract; 2], Error> {
    let query = Contract { symbol: "MES".into(), security_type: Some(SecurityType::Future), exchange: Exchange::from("CME"), currency: Currency::from("USD"), ..Default::default() };
    let mut details = client.contract_details(&query).fetch().await?;
    details.retain(|d| d.contract.trading_class == "MES");
    details.sort_by_key(|d| d.contract_month.as_ref().map(ToString::to_string));
    match &details[..] {
        [near, far, ..] => Ok([near.contract.clone(), far.contract.clone()]),
        _ => Err(Error::InvalidArgument("fewer than two MES months".into())),
    }
}

struct Execution {
    order_id: i32,
    perm_id: i64,
    security_type: String,
    execution_id: String,
}

/// The executions of `orders` and the execution ids that have a commission report.
async fn executions(run: &Run, client: &Client, orders: &[i32]) -> Result<(Vec<Execution>, Vec<String>), Error> {
    let mut stream = client.executions(ExecutionFilter { client_id: Some(CLIENT), ..Default::default() }).await?;
    let (mut executions, mut reports) = (Vec::new(), Vec::new());
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Some(item) = next_before(&mut stream, deadline).await {
        match item {
            Ok(SubscriptionItem::Data(Executions::ExecutionData(d))) if orders.contains(&d.execution.order_id) => {
                let e = d.execution;
                let security_type = d.contract.security_type.as_ref().map(ToString::to_string).unwrap_or_default();
                run.line("execution", format!("order {} {security_type} {} {:?} {} @ {}", e.order_id, d.contract.local_symbol, e.side, e.shares, e.price));
                executions.push(Execution { order_id: e.order_id, perm_id: e.perm_id, security_type, execution_id: e.execution_id });
            }
            Ok(SubscriptionItem::Data(Executions::CommissionAndFeesReport(r))) => reports.push(r.execution_id),
            Ok(SubscriptionItem::Data(_)) => {}
            Ok(SubscriptionItem::Notice(n)) => run.line("execution", format!("notice {}", crate::notices::describe(&n))),
            Ok(SubscriptionItem::Gap(gap)) => run.line("execution", format!("gap {gap:?}")),
            Err(e) => return Err(e),
        }
    }
    Ok((executions, reports))
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    const SHAPE: &str = "Each spread fill is one BAG execution plus one FUT execution per leg, under one order id and perm id";
    const COMMISSION: &str = "Commission reports come for the leg executions only";
    let client = tws::connect(&run, CLIENT).await?;
    let _updates = Updates::watch(&run, &client, "client").await?;
    let [near, far] = months(&client).await?;
    let before = positions(&run, &client, "before").await;
    let leg = |contract: &Contract, action| ComboLeg { contract_id: contract.contract_id, ratio: 1, action, exchange: "CME".into(), ..Default::default() };
    let spread = Contract {
        symbol: "MES".into(),
        security_type: Some(SecurityType::Spread),
        exchange: "CME".into(),
        currency: "USD".into(),
        combo_legs: vec![leg(&near, LegAction::Buy), leg(&far, LegAction::Sell)],
        ..Default::default()
    };
    let mut ids = Vec::new();
    for action in [Action::Buy, Action::Sell] {
        let id = client.next_order_id();
        let replies = orders::place(&run, &client, id, &spread, &market(action, 1.0), Duration::from_secs(8)).await?;
        if !orders::statuses(&replies).iter().any(|s| s == "Filled") {
            orders::cancel(&run, &client, id, Duration::from_secs(5)).await?;
            break;
        }
        ids.push(id);
    }
    let (executions, reports) = executions(&run, &client, &ids).await?;
    let after = positions(&run, &client, "after").await;
    let net = |held: &[crate::instruments::Held]| held.iter().filter(|h| h.symbol == "MES").map(|h| h.quantity).sum::<f64>();
    run.line("positions", format!("MES net before {} after {}", net(&before), net(&after)));
    client.disconnect().await;

    if ids.len() < 2 {
        let why = "a spread order did not fill in 8 s";
        return Ok(vec![Finding::not_observed(SHAPE, why), Finding::not_observed(COMMISSION, why)]);
    }
    let mut shaped = true;
    let mut evidence = Vec::new();
    for id in &ids {
        let of_order: Vec<&Execution> = executions.iter().filter(|e| e.order_id == *id).collect();
        let types: Vec<&str> = of_order.iter().map(|e| e.security_type.as_str()).collect();
        let one_perm = of_order.windows(2).all(|w| w[0].perm_id == w[1].perm_id);
        shaped &= types.iter().filter(|t| **t == "BAG").count() == 1 && types.iter().filter(|t| **t == "FUT").count() == 2 && one_perm;
        evidence.push(format!("order {id}: executions {types:?}, one perm id {one_perm}"));
    }
    let reported = |security_type: &str| executions.iter().filter(|e| e.security_type == security_type && reports.contains(&e.execution_id)).count();
    let legs = executions.iter().filter(|e| e.security_type == "FUT").count();
    Ok(vec![
        Finding::new(SHAPE, Verdict::judge(shaped, !shaped && !executions.is_empty()), evidence),
        Finding::new(
            COMMISSION,
            Verdict::judge(legs > 0 && reported("FUT") == legs && reported("BAG") == 0, reported("BAG") > 0),
            vec![format!("{} of {legs} leg executions and {} BAG executions have a report", reported("FUT"), reported("BAG"))],
        ),
    ])
}
