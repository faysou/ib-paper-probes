use std::time::{Duration, Instant};

use ibapi::orders::{Action, ApiOnly};

use super::Outcome;
use crate::instruments::{aapl, eurusd};
use crate::orders::{self, limit, Listing};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::{Kind, Updates};
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 910;

pub const PROBE: Probe = Probe {
    name: "orders_whatif",
    question: "What does a what-if order return, does it show as an order, and can its order id be used again?",
    steps: &[
        "analyze AAPL and EUR.USD limit orders",
        "read the open and completed lists and the order update stream",
        "place a real order under the what-if's order id",
    ],
    expected: "margin and commission come back; the what-if is in no list; a real order under its id is refused with 103",
    places: "what-if orders, which TWS does not transmit, and one AAPL BUY 1 LMT 1.00 under a used id",
    duration: "30 s",
    needs: Need::Nothing,
    options: &[],
    clients: &[CLIENT],
};

pub async fn run(run: Run, _args: Args) -> Outcome {
    let client = tws::connect(&run, CLIENT).await?;
    let updates = Updates::watch(&run, &client, "client").await?;
    let from = Instant::now();
    let mut evidence = Vec::new();
    let mut answered = true;
    let mut first_id = None;
    let reference = orders::unique_ref();
    for (contract, mut order) in [(aapl(), limit(Action::Buy, 10.0, 100.0)), (eurusd(), limit(Action::Buy, 20_000.0, 1.0))] {
        order.order_ref.clone_from(&reference);
        let id = client.next_order_id();
        first_id.get_or_insert(id);
        let state = client.analyze_order(id, &contract, &order).await;
        let line = match &state {
            Ok(s) => format!(
                "{} id {id}: status {}, initial margin after {}, commission {}",
                contract.symbol,
                s.status,
                if s.initial_margin_after.is_some() { "present" } else { "absent" },
                s.commission_and_fees.map_or("absent".into(), |c| format!("{c}"))
            ),
            Err(e) => format!("{} id {id}: {e}", contract.symbol),
        };
        answered &= state.is_ok_and(|s| s.initial_margin_after.is_some() && s.commission_and_fees.is_some());
        run.line("whatif", &line);
        evidence.push(line);
    }
    let mut findings = vec![Finding::new("A what-if returns the margin after the order and the commission", Verdict::judge(answered, !answered), evidence)];
    tokio::time::sleep(Duration::from_secs(5)).await;

    let limit_wait = Duration::from_secs(15);
    let open = orders::list(&run, &client, Listing::AllOpen, limit_wait).await;
    let done = orders::read_listing(&run, "completed", client.completed_orders(ApiOnly::No).await?, limit_wait).await;
    let used = first_id.unwrap_or_default();
    findings.push(match (open, done) {
        (Ok(open), Ok(done)) => {
            let listed = open.iter().filter(|r| r.client_id == CLIENT).count();
            let completed = done.iter().filter(|r| r.order_ref == reference).count();
            Finding::new(
                "A what-if appears in neither the open nor the completed list",
                Verdict::judge(listed == 0 && completed == 0, listed > 0 || completed > 0),
                vec![format!("open rows of this client {listed}, completed rows of the what-ifs {completed}")],
            )
        }
        (open, done) => Finding::not_observed("A what-if appears in neither the open nor the completed list", format!("{:?} {:?}", open.err(), done.err())),
    });
    let statuses: Vec<String> = updates
        .since(from)
        .into_iter()
        .filter_map(|e| match e.kind {
            Kind::Status(status) => Some(format!("order {} status {status}", e.order_id)),
            Kind::Open { status } => Some(format!("order {} openOrder {status}", e.order_id)),
            _ => None,
        })
        .collect();
    run.line("whatif", format!("order update stream carried: {statuses:?}"));

    let (contract, order) = orders::far_limit(true);
    let replies = orders::place(&run, &client, used, &contract, &order, Duration::from_secs(5)).await?;
    let refused = replies.iter().any(|r| r.code == Some(103));
    let working = orders::statuses(&replies).iter().any(|s| orders::is_working(s));
    if working {
        orders::cancel(&run, &client, used, Duration::from_secs(5)).await?;
    }
    findings.push(Finding::new(
        "A real order under a what-if's order id is refused with 103 duplicate order id",
        Verdict::judge(refused, working),
        orders::lines(&run, &replies),
    ));
    client.disconnect().await;
    Ok(findings)
}
