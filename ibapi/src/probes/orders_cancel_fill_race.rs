use std::time::{Duration, Instant};

use ibapi::orders::Action;

use super::Outcome;
use crate::instruments::eurusd;
use crate::orders::{self, market};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::{Kind, Updates};
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 911;
/// How long after each order the cancel is sent: early ones beat the fill, late ones lose to it.
const DELAYS_US: [u64; 8] = [0, 3_000, 20_000, 50_000, 100_000, 200_000, 350_000, 600_000];

pub const PROBE: Probe = Probe {
    name: "orders_cancel_fill_race",
    question: "When a cancel races a fill, what does the cancel draw, and can the order end Cancelled after it filled?",
    steps: &["send eight EUR.USD market orders, each cancelled 0 to 600 ms later", "record the statuses and codes of each", "trade back the net quantity filled"],
    expected: "a filled order ends Filled, never Cancelled; the losing cancel draws 10148 or nothing",
    places: "eight EUR.USD market orders of 20000, alternating buy and sell, and one order to flatten",
    duration: "40 s",
    needs: Need::MarketOpen("FX"),
    options: &[],
    clients: &[CLIENT],
};

pub async fn run(run: Run, _args: Args) -> Outcome {
    const CLAIM: &str = "A cancel that loses the race to a fill never leaves the order Cancelled, and draws 10148 or nothing";
    let client = tws::connect(&run, CLIENT).await?;
    let updates = Updates::watch(&run, &client, "client").await?;
    let contract = eurusd();
    let start = Instant::now();
    let (mut raced, mut wrong) = (0, 0);
    let mut evidence = Vec::new();
    for (n, delay) in DELAYS_US.into_iter().enumerate() {
        let action = if n % 2 == 0 { Action::Buy } else { Action::Sell };
        let id = client.next_order_id();
        let from = Instant::now();
        client.submit_order(id, &contract, &market(action, 20_000.0)).await?;
        tokio::time::sleep(Duration::from_micros(delay)).await;
        drop(client.cancel_order(id).await?);
        tokio::time::sleep(Duration::from_secs(3)).await;
        let sequence = updates.sequence(id, from);
        let filled = updates.since(from).iter().any(|e| e.order_id == id && matches!(e.kind, Kind::Execution { .. }));
        let line = format!("{action:?} order {id}, cancel {delay} us later: filled {filled}, {sequence:?}");
        run.line("race", &line);
        evidence.push(line);
        if filled {
            raced += 1;
            let cancelled = sequence.iter().any(|s| s == "Cancelled" || s == "202");
            let other = sequence.iter().any(|s| s.parse::<i32>().is_ok_and(|c| c != 10148));
            wrong += usize::from(cancelled || other);
        }
    }

    let net: f64 = updates
        .since(start)
        .into_iter()
        .filter_map(|e| match e.kind {
            Kind::Execution { side, shares, .. } => Some(if side == "Bought" { shares } else { -shares }),
            _ => None,
        })
        .sum::<f64>()
        + 0.0;
    if net != 0.0 {
        let action = if net > 0.0 { Action::Sell } else { Action::Buy };
        let id = client.next_order_id();
        orders::place(&run, &client, id, &contract, &market(action, net.abs()), Duration::from_secs(10)).await?;
    }
    evidence.push(format!("net EUR filled by the eight orders {net}, traded back"));
    client.disconnect().await;
    Ok(vec![Finding::new(CLAIM, Verdict::judge(raced > 0 && wrong == 0, wrong > 0), evidence)])
}
