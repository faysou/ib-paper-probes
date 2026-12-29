use std::io::IsTerminal;
use std::time::{Duration, Instant};

use ibapi::orders::{ApiOnly, Orders};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use super::Outcome;
use crate::net::Operator;
use crate::orders::{self, far_limit, is_working, next_before};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::{Kind, Updates};
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 927;
const WAIT: Duration = Duration::from_secs(5);
const WATCH: Duration = Duration::from_secs(120);

pub const PROBE: Probe = Probe {
    name: "orders_api_hold",
    question: "Does TWS still send an order whose cancel it answered with ApiCancelled and permanent id 0?",
    steps: &[
        "in TWS, make API orders wait for a confirmation: see the README",
        "place a far limit order and confirm it reads ApiPending",
        "cancel it, cancel it again 5 s later, read the open and completed orders",
        "release the hold in TWS when prompted, then watch both lists and all frames for 2 minutes",
        "do so three times: confirm the held order, reject it, and leave it alone",
    ],
    expected: "TWS never sends it, and the second cancel answers 10147; no run has checked this yet",
    places: "three AAPL BUY 1 LMT 1.00, one at a time, held by TWS; cancelled",
    duration: "about 10 minutes with a person at TWS",
    needs: Need::Operator,
    options: &[],
    clients: &[CLIENT],
};

/// How the person at TWS releases the hold in one round.
const ROUNDS: [(&str, &str); 3] = [
    ("confirmed", "In TWS, confirm (transmit) the held order."),
    ("rejected", "In TWS, reject (discard) the held order."),
    ("left alone", "Leave TWS as it is: touch neither the order nor a dialog."),
];

/// What one round saw of its order.
#[derive(Default)]
struct Seen {
    /// A status-only `ApiPending` before the cancel.
    held: bool,
    /// The statuses and codes the first cancel drew.
    first_cancel: Vec<String>,
    /// The permanent id seen up to the first cancel's answer.
    cancel_perm_id: i64,
    second_cancel: Vec<String>,
    /// `(status, permanent id)` of every frame and list row after the first cancel.
    later: Vec<(String, i64)>,
}

/// Confirmed when a held order answered `ApiCancelled` with permanent id 0 and nothing later
/// shows that TWS sent it: a working or filled status, or a permanent id.
fn not_sent(seen: &Seen) -> Verdict {
    let cancelled = seen.held && seen.cancel_perm_id == 0 && seen.first_cancel.iter().any(|s| s == "ApiCancelled");
    let sent = seen.later.iter().any(|(status, perm_id)| is_working(status) || status == "Filled" || *perm_id != 0);
    Verdict::judge(cancelled && !sent, cancelled && sent)
}

/// Whether every held round's second cancel answered 10147.
fn second_cancel(rounds: &[Seen]) -> Verdict {
    let answered: Vec<&Seen> = rounds.iter().filter(|s| s.held && !s.second_cancel.is_empty()).collect();
    let not_found = answered.iter().filter(|s| s.second_cancel.iter().any(|c| c == "10147")).count();
    Verdict::judge(answered.len() == ROUNDS.len() && not_found == answered.len(), not_found < answered.len())
}

/// The statuses and permanent ids the open and completed lists hold for the order, status-only
/// rows included.
async fn listed(run: &Run, client: &Client, order_id: i32, order_ref: &str) -> Result<Vec<(String, i64)>, Error> {
    let mut rows = Vec::new();
    let mut open = client.open_orders().await?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Some(item) = next_before(&mut open, deadline).await {
        match item? {
            SubscriptionItem::Data(Orders::OrderStatus(s)) if s.order_id == order_id => rows.push((s.status.to_string(), s.perm_id)),
            SubscriptionItem::Data(Orders::OpenOrder(d)) if d.order.order_id == order_id => {
                rows.push((d.order_state.status.to_string(), d.order.perm_id));
            }
            _ => {}
        }
    }
    let mut completed = client.completed_orders(ApiOnly::No).await?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Some(item) = next_before(&mut completed, deadline).await {
        match item? {
            SubscriptionItem::Data(d) if d.order.order_ref == order_ref => rows.push((d.order_state.status.to_string(), d.order.perm_id)),
            _ => {}
        }
    }
    run.line("list", format!("order {order_id} in the open and completed lists: {rows:?}"));
    Ok(rows)
}

/// The statuses and permanent ids of the order's update-stream frames since `from`.
fn frames(updates: &Updates, order_id: i32, from: Instant) -> Vec<(String, i64)> {
    updates
        .since(from)
        .into_iter()
        .filter(|e| e.order_id == order_id)
        .filter_map(|e| match e.kind {
            Kind::Status(status) | Kind::Open { status } => Some((status, e.perm_id)),
            _ => None,
        })
        .collect()
}

async fn cancel(run: &Run, client: &Client, order_id: i32) -> Result<Vec<String>, Error> {
    Ok(orders::sequence(&orders::cancel(run, client, order_id, WAIT).await?))
}

async fn round(run: &Run, client: &Client, updates: &Updates, operator: &mut Operator, release: &str, prompt: &str) -> Result<(Seen, Vec<String>), Error> {
    let mut seen = Seen::default();
    let (contract, mut order) = far_limit(true);
    order.order_ref = orders::unique_ref();
    let id = client.next_order_id();
    let placed = Instant::now();
    orders::place(run, client, id, &contract, &order, WAIT).await?;
    let before = listed(run, client, id, &order.order_ref).await?;
    let sent = before.iter().chain(&frames(updates, id, placed)).any(|(status, perm_id)| is_working(status) || *perm_id != 0);
    seen.held = !sent && before.iter().any(|(status, _)| status == "ApiPending");
    let mut evidence = vec![format!("{release}: order {id} listed before the cancel: {before:?}; held: {}", seen.held)];
    if !seen.held {
        cancel(run, client, id).await?;
        evidence.push(format!("TWS did not hold it; frames: {:?}", frames(updates, id, placed)));
        return Ok((seen, evidence));
    }

    let from = Instant::now();
    seen.first_cancel = cancel(run, client, id).await?;
    seen.cancel_perm_id = frames(updates, id, placed).iter().map(|(_, perm_id)| *perm_id).find(|p| *p != 0).unwrap_or(0);
    let again = Instant::now();
    seen.second_cancel = cancel(run, client, id).await?;
    evidence.push(format!("first cancel: {:?}; second, {} s later: {:?}", seen.first_cancel, again.duration_since(from).as_secs(), seen.second_cancel));
    seen.later = listed(run, client, id, &order.order_ref).await?;

    operator.prompt(&format!("Order {id}: {prompt} Type what TWS showed.")).await;
    let watched = Instant::now();
    while watched.elapsed() < WATCH {
        tokio::time::sleep(Duration::from_secs(15)).await;
        seen.later.extend(listed(run, client, id, &order.order_ref).await?);
    }
    seen.later.extend(frames(updates, id, from));
    seen.later.sort();
    seen.later.dedup();
    evidence.push(format!("statuses and permanent ids seen after the first cancel: {:?}", seen.later));
    // A held order shows in no listing the check at the end reads.
    evidence.push(format!("cleanup cancel: {:?}", cancel(run, client, id).await?));
    Ok((seen, evidence))
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    let claims: Vec<String> = ROUNDS.iter().map(|(release, _)| format!("Hold {release}: TWS does not send the order it answered with ApiCancelled and permanent id 0")).collect();
    const SECOND: &str = "A second cancel 5 s later answers 10147, order not found";
    let unreached = |why: &str| claims.iter().map(String::as_str).chain([SECOND]).map(|claim| Finding::not_observed(claim, why)).collect();
    if !std::io::stdin().is_terminal() {
        return Ok(unreached("no terminal: a person has to act in TWS"));
    }
    let client = tws::connect(&run, CLIENT).await?;
    let updates = Updates::watch(&run, &client, "client").await?;
    let mut operator = Operator::spawn(&run);
    let mut rounds = Vec::new();
    let mut findings = Vec::new();
    for ((release, prompt), claim) in ROUNDS.iter().zip(&claims) {
        let (seen, evidence) = round(&run, &client, &updates, &mut operator, release, prompt).await?;
        let held = seen.held;
        findings.push(Finding::new(claim, not_sent(&seen), evidence));
        rounds.push(seen);
        if !held {
            run.line("step", "TWS did not hold the order: check the precaution settings; stopping");
            break;
        }
    }
    findings.extend(claims[rounds.len()..].iter().map(|claim| Finding::not_observed(claim, "not run: TWS did not hold the first order")));
    let answers = rounds.iter().map(|s| format!("{:?}", s.second_cancel)).collect();
    findings.push(Finding::new(SECOND, second_cancel(&rounds), answers));
    client.disconnect().await;
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(held: bool, first: &str, cancel_perm_id: i64, second: &str, later: &[(&str, i64)]) -> Seen {
        Seen {
            held,
            first_cancel: vec![first.into()],
            cancel_perm_id,
            second_cancel: vec![second.into()],
            later: later.iter().map(|(status, perm_id)| ((*status).into(), *perm_id)).collect(),
        }
    }

    #[test]
    fn verdict_that_tws_did_not_send_the_order() {
        let case = |held, first, perm_id, later: &[(&str, i64)]| not_sent(&seen(held, first, perm_id, "10147", later));
        assert_eq!(case(true, "ApiCancelled", 0, &[]), Verdict::Confirmed);
        assert_eq!(case(true, "ApiCancelled", 0, &[("ApiCancelled", 0), ("ApiPending", 0)]), Verdict::Confirmed);
        assert_eq!(case(true, "ApiCancelled", 0, &[("Submitted", 0)]), Verdict::Refuted);
        assert_eq!(case(true, "ApiCancelled", 0, &[("PreSubmitted", 7)]), Verdict::Refuted);
        assert_eq!(case(true, "ApiCancelled", 0, &[("Filled", 0)]), Verdict::Refuted);
        assert_eq!(case(true, "ApiCancelled", 0, &[("Cancelled", 7)]), Verdict::Refuted);
        assert_eq!(case(false, "ApiCancelled", 0, &[]), Verdict::NotObserved);
        assert_eq!(case(true, "Cancelled", 0, &[]), Verdict::NotObserved);
        assert_eq!(case(true, "ApiCancelled", 7, &[]), Verdict::NotObserved);
    }

    #[test]
    fn verdict_of_the_second_cancel() {
        let rounds = |answers: [&str; 3]| answers.map(|answer| seen(true, "ApiCancelled", 0, answer, &[]));
        assert_eq!(second_cancel(&rounds(["10147", "10147", "10147"])), Verdict::Confirmed);
        assert_eq!(second_cancel(&rounds(["10147", "10148", "10147"])), Verdict::Refuted);
        assert_eq!(second_cancel(&rounds(["10147", "10147", "10147"])[..2]), Verdict::NotObserved);
        assert_eq!(second_cancel(&[]), Verdict::NotObserved);
    }
}
