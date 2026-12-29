use std::time::{Duration, Instant};

use ibapi::orders::Action;
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::{self, eurusd};
use crate::orders::{self, far_limit, market};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 905;
const WAIT: Duration = Duration::from_secs(5);

pub const PROBE: Probe = Probe {
    name: "orders_cancel_refusals",
    question: "Which code does TWS answer a cancel with when the order is working, already being cancelled, or finished?",
    steps: &[
        "cancel a working order",
        "cancel a working order twice, 1 ms apart",
        "reconnect with the same client id and cancel an order cancelled before",
        "with --filled: cancel a filled order, then cancel it again after a reconnect",
    ],
    expected: "a working order's cancel draws Cancelled and 202 and no 161; a second cancel in flight draws 10148; a new connection's cancel of a finished order drew 10148 on server 223 and 10147 on server 228",
    places: "AAPL BUY 1 LMT 1.00; with --filled a EUR.USD market buy of 20000 and its sell",
    duration: "1 minute",
    needs: Need::Nothing,
    options: &[("--filled", "also cancel a filled order; needs FX open")],
    clients: &[CLIENT],
};

async fn cancel(run: &Run, client: &Client, id: i32) -> Result<(Vec<String>, Vec<String>), Error> {
    let replies = orders::cancel(run, client, id, WAIT).await?;
    Ok((orders::sequence(&replies), orders::lines(run, &replies)))
}

/// Places a resting order and returns its id.
async fn rest(run: &Run, client: &Client) -> Result<i32, Error> {
    let (contract, order) = far_limit(true);
    let id = client.next_order_id();
    orders::place(run, client, id, &contract, &order, WAIT).await?;
    Ok(id)
}

fn first_is(drawn: &[String], code: &str) -> Verdict {
    Verdict::judge(drawn.first().is_some_and(|c| c == code), !drawn.is_empty() && drawn[0] != code)
}

pub async fn run(run: Run, args: Args) -> Outcome {
    let client = tws::connect(&run, CLIENT).await?;
    let mut findings = Vec::new();

    let updates = Updates::watch(&run, &client, "client").await?;
    let working = rest(&run, &client).await?;
    let from = Instant::now();
    let (mut drawn, mut evidence) = cancel(&run, &client, working).await?;
    // A 161 behind the 202 reaches only the order update stream.
    let streamed = updates.sequence(working, from);
    evidence.push(format!("on the order update stream: {streamed:?}"));
    drawn.extend(streamed);
    let has = |code: &str| drawn.iter().any(|c| c == code);
    findings.push(Finding::new(
        "Cancelling a working order answers Cancelled and 202, with no 161",
        Verdict::judge(has("Cancelled") && has("202") && !has("161"), has("161")),
        evidence,
    ));

    let id = rest(&run, &client).await?;
    let (first, second) = tokio::join!(cancel(&run, &client, id), async {
        tokio::time::sleep(Duration::from_millis(1)).await;
        cancel(&run, &client, id).await
    });
    let ((first, _), (second, evidence)) = (first?, second?);
    findings.push(Finding::new(
        "A second cancel sent while the first is in flight answers 10148, not 161",
        Verdict::judge(second.iter().any(|c| c == "10148"), second.iter().any(|c| c == "161")),
        [format!("first cancel: {first:?}; second: {second:?}")].into_iter().chain(evidence).collect(),
    ));

    client.disconnect().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let client = tws::connect(&run, CLIENT).await?;
    let (drawn, evidence) = cancel(&run, &client, working).await?;
    findings.push(Finding::new(
        "A new connection's cancel of an order cancelled on an earlier one answers 10148, not 10147",
        first_is(&drawn, "10148"),
        evidence,
    ));

    if args.has("--filled") {
        findings.extend(filled(&run, client).await?);
    } else {
        client.disconnect().await;
    }
    Ok(findings)
}

async fn filled(run: &Run, client: Client) -> Outcome {
    const SAME: &str = "A cancel of a filled order answers 10148 state Filled";
    const NEW: &str = "So does a new connection's cancel of it";
    let before = instruments::positions(run, &client, "before").await;
    let contract = eurusd();
    let buy = client.next_order_id();
    let replies = orders::place(run, &client, buy, &contract, &market(Action::Buy, 20_000.0), Duration::from_secs(20)).await?;
    if !orders::statuses(&replies).iter().any(|s| s == "Filled") {
        cancel(run, &client, buy).await?;
        client.disconnect().await;
        return Ok([SAME, NEW].map(|claim| Finding::not_observed(claim, format!("buy {buy} did not fill in 20 s"))).into());
    }
    let (same, mut evidence) = cancel(run, &client, buy).await?;
    let sell = client.next_order_id();
    let flat = orders::place(run, &client, sell, &contract, &market(Action::Sell, 20_000.0), Duration::from_secs(20)).await?;
    evidence.push(format!("sold back with {sell}: {:?}", orders::statuses(&flat)));
    let after = instruments::positions(run, &client, "after").await;
    evidence.push(format!("positions {} before, {} after", before.len(), after.len()));
    let mut findings = vec![Finding::new(SAME, first_is(&same, "10148"), evidence)];
    client.disconnect().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let client = tws::connect(run, CLIENT).await?;
    let (drawn, evidence) = cancel(run, &client, buy).await?;
    findings.push(Finding::new(NEW, first_is(&drawn, "10148"), evidence));
    client.disconnect().await;
    Ok(findings)
}
