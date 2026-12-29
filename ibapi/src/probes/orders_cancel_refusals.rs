use std::time::{Duration, Instant};

use ibapi::orders::Action;
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::{self, eurusd};
use crate::orders::{self, far_limit, market, Listing};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 905;
const WAIT: Duration = Duration::from_secs(5);
const TIMING: &str = "--timing";
const TIMING_FILLED: &str = "--timing-filled";
/// Long enough for TWS to answer a request, and short enough to keep a delay of 1 s.
const SHORT: Duration = Duration::from_millis(400);
const DELAYS: [u64; 8] = [1, 2, 4, 6, 8, 10, 15, 30];
const BETWEEN_DELAYS: [u64; 2] = [2, 15];
const FILLED_DELAYS: [u64; 4] = [5, 15, 60, 180];

pub const PROBE: Probe = Probe {
    name: "orders_cancel_refusals",
    question: "Which code does TWS answer a cancel with when the order is working, already being cancelled, or finished?",
    steps: &[
        "cancel a working order",
        "cancel a working order twice, 1 ms apart",
        "cancel a cancelled order again, 2 s and 15 s later",
        "cancel a held order, which discards it",
        "cancel another order, reconnect with the same client id, and cancel all three again",
        "with --filled: cancel a filled order, fill another, reconnect, and cancel both",
    ],
    expected: "on server 228: a working order's cancel draws Cancelled and 202 and no 161; a second cancel draws 10148 for some seconds after the order ended and 10147 later, on the same connection or a new one (server 223 answered 10148 after a reconnect); a held order its cancel discarded draws 10148 soon after",
    places: "AAPL BUY 1 LMT 1.00, resting or held; with --filled or --timing-filled, EUR.USD market buys of 20000, each sold back",
    duration: "1.5 minutes",
    needs: Need::Nothing,
    options: &[
        ("--filled", "also cancel a filled order; needs FX open"),
        (TIMING, "instead: second cancels 1 to 30 s after an order cancelled; 6 minutes"),
        (TIMING_FILLED, "instead: second cancels 5 to 180 s after an order filled; 6 minutes, needs FX open"),
    ],
    clients: &[CLIENT],
};

async fn cancel(run: &Run, client: &Client, id: i32) -> Result<(Vec<String>, Vec<String>), Error> {
    let replies = orders::cancel(run, client, id, WAIT).await?;
    Ok((orders::sequence(&replies), orders::lines(run, &replies)))
}

/// Places a resting order, reads its replies for `wait`, and returns its id.
async fn rest(run: &Run, client: &Client, wait: Duration) -> Result<i32, Error> {
    let (contract, order) = far_limit(true);
    let id = client.next_order_id();
    orders::place(run, client, id, &contract, &order, wait).await?;
    Ok(id)
}

fn first_is(drawn: &[String], code: &str) -> Verdict {
    Verdict::judge(drawn.first().is_some_and(|c| c == code), !drawn.is_empty() && drawn[0] != code)
}

/// What is sent between an order's last status and the second cancel of it.
#[derive(Clone, Copy, Debug)]
enum Between {
    Nothing,
    ServerTime,
    OpenOrders,
    CancelOfAnother,
    PlacementOfAnother,
}

/// How the order under a second cancel finished.
#[derive(Clone, Copy, Debug)]
enum Finish {
    Cancelled,
    Filled,
}

struct Observation {
    delay: u64,
    /// The code the second cancel drew, when it drew one.
    code: Option<i32>,
    line: String,
}

/// Refuted when a second cancel drew another code, and not observed without one.
fn all_drew<'a>(claim: &str, observations: impl Iterator<Item = &'a Observation>, code: i32) -> Finding {
    let seen: Vec<_> = observations.collect();
    let verdict = Verdict::judge(
        !seen.is_empty() && seen.iter().all(|o| o.code == Some(code)),
        seen.iter().any(|o| o.code.is_some_and(|c| c != code)),
    );
    Finding::new(claim, verdict, seen.iter().map(|o| o.line.clone()).collect())
}

/// Finishes a fresh order, sends `between`, and cancels the order again `delay` seconds after the
/// status that finished it. `None` when the order did not finish as `finish` says.
async fn observe(
    run: &Run,
    client: &Client,
    finish: Finish,
    delay: u64,
    between: Between,
) -> Result<Option<Observation>, Error> {
    let other = match between {
        Between::CancelOfAnother => Some(rest(run, client, SHORT).await?),
        _ => None,
    };
    let (id, replies, last) = match finish {
        Finish::Cancelled => {
            let id = rest(run, client, SHORT).await?;
            (id, orders::cancel(run, client, id, SHORT).await?, "Cancelled")
        }
        Finish::Filled => {
            let id = client.next_order_id();
            let buy = market(Action::Buy, 20_000.0);
            let replies = orders::place(run, client, id, &eurusd(), &buy, Duration::from_secs(3)).await?;
            (id, replies, "Filled")
        }
    };
    let finished = replies.iter().find(|r| r.status.as_deref() == Some(last)).map(|r| r.at);
    if let (Finish::Filled, None) = (finish, finished) {
        // A market order that did not fill in time can fill later, which the series must undo
        let (drawn, _) = cancel(run, client, id).await?;
        if !drawn.iter().any(|code| code == "Cancelled") {
            sell_back(run, client).await?;
        }
        return Err(Error::InvalidArgument(format!("market buy {id} did not fill in 3 s; its cancel drew {drawn:?}")));
    }
    let mut resting = None;
    match between {
        Between::Nothing => {}
        Between::ServerTime => {
            client.server_time().await?;
        }
        Between::OpenOrders => {
            let listed = orders::list(run, client, Listing::Open, SHORT).await;
            run.line("list", format!("open orders between: {} rows", listed.map_or(0, |rows| rows.len())));
        }
        Between::CancelOfAnother => {
            if let Some(other) = other {
                orders::cancel(run, client, other, SHORT).await?;
            }
        }
        Between::PlacementOfAnother => resting = Some(rest(run, client, SHORT).await?),
    }
    let observation = match finished {
        Some(finished) => {
            tokio::time::sleep((finished + Duration::from_secs(delay)).saturating_duration_since(Instant::now())).await;
            let sent = Instant::now();
            let replies = orders::cancel(run, client, id, Duration::from_secs(2)).await?;
            let answer = replies.iter().find(|r| r.code.is_some());
            Some(Observation {
                delay,
                code: answer.and_then(|r| r.code),
                line: format!(
                    "order {id}: {last} at {}; between: {between:?}; second cancel at {} (+{:.1} s): {}",
                    run.clock(finished),
                    run.clock(sent),
                    sent.duration_since(finished).as_secs_f64(),
                    answer.map_or("no answer in 2 s", |r| r.text.trim_end_matches(" (ends the subscription)")),
                ),
            })
        }
        None => None,
    };
    if let Some(observation) = &observation {
        run.line("timing", &observation.line);
    }
    if let Some(resting) = resting {
        orders::cancel(run, client, resting, SHORT).await?;
    }
    if let (Finish::Filled, Some(_)) = (finish, &observation) {
        sell_back(run, client).await?;
    }
    Ok(observation)
}

async fn sell_back(run: &Run, client: &Client) -> Result<(), Error> {
    let id = client.next_order_id();
    orders::place(run, client, id, &eurusd(), &market(Action::Sell, 20_000.0), Duration::from_secs(3)).await?;
    Ok(())
}

/// The delays and messages of a series, in the order they run.
fn cases(finish: Finish) -> Vec<(u64, Between)> {
    use Between::{CancelOfAnother, Nothing, OpenOrders, PlacementOfAnother, ServerTime};
    let others = [ServerTime, OpenOrders, CancelOfAnother, PlacementOfAnother];
    match finish {
        Finish::Cancelled => {
            let quiet = DELAYS.iter().flat_map(|d| [(*d, Nothing); 2]);
            let busy = BETWEEN_DELAYS
                .iter()
                .flat_map(|d| others.iter().flat_map(|b| [(*d, *b); 2]));
            quiet.chain(busy).collect()
        }
        Finish::Filled => FILLED_DELAYS
            .iter()
            .map(|d| (*d, Nothing))
            .chain(others.iter().map(|b| (FILLED_DELAYS[0], *b)))
            .collect(),
    }
}

async fn timing(run: &Run, finish: Finish) -> Outcome {
    let client = tws::connect(run, CLIENT).await?;
    let mut observations = Vec::new();
    for (delay, between) in cases(finish) {
        observations.extend(observe(run, &client, finish, delay, between).await?);
    }
    client.disconnect().await;
    let (order, early, late) = match finish {
        Finish::Cancelled => ("was cancelled", 8, 15),
        Finish::Filled => ("filled", 15, 60),
    };
    Ok(vec![
        all_drew(
            &format!("Up to {early} s after an order {order}, a second cancel on the same connection answers 10148, whatever is sent in between"),
            observations.iter().filter(|o| o.delay <= early),
            10148,
        ),
        all_drew(
            &format!("From {late} s after an order {order}, a second cancel on the same connection answers 10147, whatever is sent in between"),
            observations.iter().filter(|o| o.delay >= late),
            10147,
        ),
    ])
}

pub async fn run(run: Run, args: Args) -> Outcome {
    if args.has(TIMING) {
        return timing(&run, Finish::Cancelled).await;
    }
    if args.has(TIMING_FILLED) {
        return timing(&run, Finish::Filled).await;
    }
    let client = tws::connect(&run, CLIENT).await?;
    let mut findings = Vec::new();

    let updates = Updates::watch(&run, &client, "client").await?;
    let working = rest(&run, &client, WAIT).await?;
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

    let id = rest(&run, &client, WAIT).await?;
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

    for (delay, code, claim) in [
        (2, 10148, "A second cancel on the same connection, 2 s after an order was cancelled, answers 10148"),
        (15, 10147, "A second cancel on the same connection, 15 s after an order was cancelled, answers 10147"),
    ] {
        let seen = observe(&run, &client, Finish::Cancelled, delay, Between::Nothing).await?;
        findings.push(all_drew(claim, seen.iter(), code));
    }

    let (contract, order) = far_limit(false);
    let held = client.next_order_id();
    orders::place(&run, &client, held, &contract, &order, WAIT).await?;
    let (discard, _) = cancel(&run, &client, held).await?;

    let recent = rest(&run, &client, SHORT).await?;
    orders::cancel(&run, &client, recent, SHORT).await?;
    client.disconnect().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let client = tws::connect(&run, CLIENT).await?;
    let (drawn, evidence) = cancel(&run, &client, recent).await?;
    findings.push(Finding::new(
        "A new connection's cancel some 3 s after an order was cancelled answers 10148, as the same connection's does",
        first_is(&drawn, "10148"),
        evidence,
    ));
    let (drawn, evidence) = cancel(&run, &client, working).await?;
    findings.push(Finding::new(
        "A new connection's cancel of an order cancelled more than 15 s earlier answers 10147",
        first_is(&drawn, "10147"),
        evidence,
    ));
    let (drawn, mut evidence) = cancel(&run, &client, held).await?;
    evidence.insert(0, format!("held order {held}, discarded on the earlier connection: {discard:?}"));
    findings.push(Finding::new(
        "A new connection's cancel about 19 s after a held order's cancel discarded it still answers 10148",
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
    const SAME: &str = "A cancel just after the fill, on the same connection, answers 10148 state Filled";
    const RECENT: &str = "A new connection's cancel some 6 s after a fill answers 10148 state Filled, as the same connection's does";
    const NEW: &str = "A new connection's cancel some 60 s after a fill answers 10147";
    let before = instruments::positions(run, &client, "before").await;
    let contract = eurusd();
    let buy = client.next_order_id();
    let replies = orders::place(run, &client, buy, &contract, &market(Action::Buy, 20_000.0), Duration::from_secs(20)).await?;
    if !orders::statuses(&replies).iter().any(|s| s == "Filled") {
        cancel(run, &client, buy).await?;
        client.disconnect().await;
        return Ok([SAME, RECENT, NEW].map(|claim| Finding::not_observed(claim, format!("buy {buy} did not fill in 20 s"))).into());
    }
    let (same, mut evidence) = cancel(run, &client, buy).await?;
    let sell = client.next_order_id();
    let flat = orders::place(run, &client, sell, &contract, &market(Action::Sell, 20_000.0), Duration::from_secs(20)).await?;
    evidence.push(format!("sold back with {sell}: {:?}", orders::statuses(&flat)));
    let after = instruments::positions(run, &client, "after").await;
    evidence.push(format!("positions {} before, {} after", before.len(), after.len()));
    let mut findings = vec![Finding::new(SAME, first_is(&same, "10148"), evidence)];
    let recent = client.next_order_id();
    let replies = orders::place(run, &client, recent, &contract, &market(Action::Buy, 20_000.0), Duration::from_secs(3)).await?;
    client.disconnect().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let client = tws::connect(run, CLIENT).await?;
    let (drawn, evidence) = cancel(run, &client, recent).await?;
    findings.push(if orders::statuses(&replies).iter().any(|s| s == "Filled") {
        Finding::new(RECENT, first_is(&drawn, "10148"), evidence)
    } else {
        Finding::not_observed(RECENT, format!("buy {recent} did not fill in 3 s; its cancel drew {drawn:?}"))
    });
    if !drawn.iter().any(|code| code == "Cancelled") {
        sell_back(run, &client).await?;
    }
    let (drawn, evidence) = cancel(run, &client, buy).await?;
    findings.push(Finding::new(NEW, first_is(&drawn, "10147"), evidence));
    client.disconnect().await;
    Ok(findings)
}
