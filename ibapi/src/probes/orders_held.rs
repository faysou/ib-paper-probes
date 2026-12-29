use std::sync::Arc;
use std::time::{Duration, Instant};

use ibapi::{Client, Error};

use super::Outcome;
use crate::link;
use crate::net::{self, NetWatch, Operator};
use crate::notices::Notices;
use crate::orders::{self, far_limit, is_working, Listing};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const PLACER: i32 = 902;
const OTHER: i32 = 903;
const REPLY_WAIT: Duration = Duration::from_secs(5);
const DISCARD: [&str; 3] = ["Cancelled", "202", "161"];
const EARLY_TRIES: usize = 5;

pub const PROBE: Probe = Probe {
    name: "orders_held",
    question: "What does TWS do with a held order (transmit false): listings, cancel, reconnect, other clients, release?",
    steps: &[
        "place a held order and read the open, all-open and completed lists",
        "cancel it twice",
        "place another, reconnect with the same client id, cancel it",
        "cancel a held order from a second client id",
        "send an unrelated transmitting order, then resend the held id with transmit true",
        "place five more, requesting the open orders right behind each placement",
        "with --restart or --outage: the same across a TWS restart, or during a network cut",
    ],
    expected: "on server 228: no frames and no list row 3 s after the placement; cancel answers Cancelled, 202, 161, a second cancel 10148; only resending its own id releases it; an open-orders request within 100 ms of the placement can draw a status-only ApiPending with permanent id 0",
    places: "AAPL BUY 1 LMT 1.00, held or resting; all cancelled",
    duration: "1 minute; with --restart or --outage a few minutes",
    needs: Need::Nothing,
    options: &[
        ("--restart", "also check a held and a resting order across a TWS restart (restart TWS at the prompt)"),
        ("--restart-wait <s>", "unattended: seconds to wait for the restart (default 900)"),
        ("--outage", "only cancel held orders while TWS has lost its link to IB; needs a network cut"),
    ],
    clients: &[PLACER, OTHER],
};

struct Listed {
    found: bool,
    complete: bool,
    lines: Vec<String>,
}

/// Looks for a held order of this client in the open, all-open and completed lists.
async fn listed_anywhere(run: &Run, client: &Client, held: &Placed) -> Listed {
    let mut listed = Listed { found: false, complete: true, lines: Vec::new() };
    let order_id = held.id;
    for listing in [Listing::Open, Listing::AllOpen, Listing::Completed] {
        let row = orders::list(run, client, listing, Duration::from_secs(15)).await.map(|rows| {
            rows.into_iter().find(|r| match listing {
                Listing::Completed => r.order_ref == held.order_ref,
                _ => r.order_id == order_id && r.client_id == client.client_id(),
            })
        });
        match row {
            Ok(row) => {
                listed.found |= row.is_some();
                listed.lines.push(format!("{listing:?}: order {order_id} {}", row.map_or("absent".into(), |r| format!("listed {}", r.status))));
            }
            Err(e) => {
                listed.complete = false;
                listed.lines.push(e);
            }
        }
    }
    listed
}

/// Cancels and returns what the order update stream carried for the order, with evidence lines.
async fn cancel(run: &Run, client: &Client, updates: &Updates, order_id: i32) -> Result<(Vec<String>, Vec<String>), Error> {
    let from = Instant::now();
    let replies = orders::cancel(run, client, order_id, REPLY_WAIT).await?;
    let drawn = updates.sequence(order_id, from);
    let mut evidence = orders::lines(run, &replies);
    evidence.push(format!("cancel of order {order_id}, on the order update stream: {drawn:?}"));
    Ok((drawn, evidence))
}

struct Placed {
    id: i32,
    order_ref: String,
    /// The statuses it drew in 3 s.
    statuses: Vec<String>,
}

async fn place_held(run: &Run, client: &Client) -> Result<Placed, Error> {
    let (contract, mut order) = far_limit(false);
    order.order_ref = orders::unique_ref();
    let id = client.next_order_id();
    let replies = orders::place(run, client, id, &contract, &order, Duration::from_secs(3)).await?;
    Ok(Placed { id, order_ref: order.order_ref, statuses: orders::statuses(&replies) })
}

pub async fn run(run: Run, args: Args) -> Outcome {
    if args.has("--outage") {
        return during_outage(&run).await;
    }
    let client = tws::connect(&run, PLACER).await?;
    let updates = Updates::watch(&run, &client, "placer").await?;
    let mut findings = Vec::new();

    let held = place_held(&run, &client).await?;
    let listed = listed_anywhere(&run, &client, &held).await;
    let (h1, frames) = (held.id, held.statuses);
    let mut evidence = vec![format!("order {h1} placed held: statuses in 3 s {frames:?}")];
    evidence.extend(listed.lines);
    findings.push(Finding::new(
        "A held order gets no status frame and is absent from the open, all-open and completed lists 3 s after its placement",
        Verdict::judge(frames.is_empty() && listed.complete && !listed.found, listed.found || !frames.is_empty()),
        evidence,
    ));

    let (first, mut evidence) = cancel(&run, &client, &updates, h1).await?;
    evidence.insert(0, format!("cancel of held order {h1}: {first:?}"));
    findings.push(Finding::new(
        "Cancelling a held order answers Cancelled, 202 and 161, in that order",
        Verdict::judge(first == DISCARD, !first.is_empty() && first != DISCARD),
        evidence,
    ));
    let (second, evidence) = cancel(&run, &client, &updates, h1).await?;
    findings.push(Finding::new(
        "A second cancel of the discarded order answers 10148",
        Verdict::judge(second.first().is_some_and(|c| c == "10148"), second.first().is_some_and(|c| c != "10148")),
        evidence,
    ));

    let held = place_held(&run, &client).await?;
    let h2 = held.id;
    run.line("step", format!("disconnect with held order {h2}, reconnect in 3 s"));
    client.disconnect().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let client = tws::connect(&run, PLACER).await?;
    let updates = Updates::watch(&run, &client, "placer after the reconnect").await?;
    let listed = listed_anywhere(&run, &client, &held).await;
    let (after, mut evidence) = cancel(&run, &client, &updates, h2).await?;
    evidence.extend(listed.lines);
    findings.push(Finding::new(
        "A held order survives a reconnect with the same client id: still unlisted, and its cancel discards it (202)",
        Verdict::judge(after.iter().any(|c| c == "202") && !listed.found, after.iter().any(|c| c == "10147")),
        evidence,
    ));

    let h3 = place_held(&run, &client).await?.id;
    let other = tws::connect(&run, OTHER).await?;
    let other_updates = Updates::watch(&run, &other, "other").await?;
    let (foreign, mut evidence) = cancel(&run, &other, &other_updates, h3).await?;
    let (own, _) = cancel(&run, &client, &updates, h3).await?;
    evidence.push(format!("then the placing client cancels it: {own:?}"));
    other.disconnect().await;
    findings.push(Finding::new(
        "Another client id's cancel of a held order answers 10147, and the owner's later cancel still discards it",
        Verdict::judge(foreign.iter().any(|c| c == "10147") && own.iter().any(|c| c == "202"), foreign.iter().any(|c| c == "202")),
        evidence,
    ));

    let held = place_held(&run, &client).await?;
    let h4 = held.id;
    let (contract, live) = far_limit(true);
    let t = client.next_order_id();
    let live_statuses = orders::statuses(&orders::place(&run, &client, t, &contract, &live, REPLY_WAIT).await?);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let listed = listed_anywhere(&run, &client, &held).await;
    let mut evidence = vec![format!("unrelated order {t} with transmit true: {live_statuses:?}")];
    evidence.extend(listed.lines);
    findings.push(Finding::new(
        "A later unrelated order with transmit true does not release a held order",
        Verdict::judge(listed.complete && !listed.found && !live_statuses.is_empty(), listed.found),
        evidence,
    ));
    let released = orders::place(&run, &client, h4, &contract, &live, REPLY_WAIT).await?;
    let statuses = orders::statuses(&released);
    let working = statuses.iter().any(|s| is_working(s));
    findings.push(Finding::new(
        "Resending a held order's own id with transmit true releases it",
        Verdict::judge(working, !released.is_empty() && !working),
        orders::lines(&run, &released),
    ));
    for id in [t, h4] {
        cancel(&run, &client, &updates, id).await?;
    }

    let (rows, evidence) = listed_early(&run, &client).await?;
    findings.push(Finding::new(
        "An open-orders request within 100 ms of a held placement can draw a status-only ApiPending with permanent id 0",
        early_listing(&rows),
        evidence,
    ));

    if args.has("--restart") {
        findings.extend(across_restart(&run, client, updates, Duration::from_secs(args.value("--restart-wait", 900))).await?);
    } else {
        client.disconnect().await;
    }
    Ok(findings)
}

/// The status and permanent id rows that open-orders requests right behind held placements carry
/// for them, with evidence lines.
async fn listed_early(run: &Run, client: &Client) -> Result<(Vec<(String, i64)>, Vec<String>), Error> {
    let mut rows = Vec::new();
    let mut evidence = Vec::new();
    for _ in 0..EARLY_TRIES {
        let (contract, order) = far_limit(false);
        let id = client.next_order_id();
        // `join!` polls the placement first, so its frame is sent ahead of the listing request
        let (placed, states) = tokio::join!(
            orders::place(run, client, id, &contract, &order, Duration::from_secs(1)),
            orders::open_states(client, id)
        );
        placed?;
        let states = states?;
        evidence.push(format!("order {id}: {states:?}"));
        rows.extend(states);
        orders::cancel(run, client, id, Duration::from_secs(1)).await?;
    }
    Ok((rows, evidence))
}

/// TWS does not draw the row on every try, so a run without one settles nothing.
fn early_listing(rows: &[(String, i64)]) -> Verdict {
    let pending = |(status, perm_id): &(String, i64)| status == "ApiPending" && *perm_id == 0;
    Verdict::judge(!rows.is_empty() && rows.iter().all(pending), !rows.iter().all(pending))
}

/// A held and a resting order placed before a TWS restart.
async fn across_restart(run: &Run, client: Client, updates: Updates, wait: Duration) -> Outcome {
    const HELD: &str = "A held order is discarded by a TWS restart: its cancel afterwards answers 10147";
    const RESTING: &str = "A resting order survives a TWS restart with the same order id and perm id";
    let held = place_held(run, &client).await?.id;
    let (contract, order) = far_limit(true);
    let resting = client.next_order_id();
    orders::place(run, &client, resting, &contract, &order, REPLY_WAIT).await?;
    let before = orders::find(run, &client, Listing::Open, resting).await.ok().flatten().map(|r| r.perm_id);
    link::log(run, "placer", &client);
    let dropped = if net::unattended() {
        run.line("operator", format!("READY: waiting up to {} s for the TWS restart to drop the socket", wait.as_secs()));
        link::wait_until(&client, Instant::now(), wait, |s| s.session >= 1).await
    } else {
        let mut operator = Operator::spawn(run);
        Some(operator.prompt(&format!("Held order {held} and resting order {resting} are placed. Restart TWS now, sign in to the paper account, and wait until it is up.")).await)
    };
    if dropped.is_none() {
        for id in [held, resting] {
            cancel(run, &client, &updates, id).await?;
        }
        client.disconnect().await;
        return Ok(vec![Finding::not_observed(HELD, "no TWS restart seen"), Finding::not_observed(RESTING, "no TWS restart seen")]);
    }
    client.disconnect().await;
    drop(client);
    let client = Arc::new(tws::connect_retrying(run, PLACER, Duration::from_secs(600)).await?);
    link::watch(run, "placer after the restart", client.clone());
    let updates = Updates::watch(run, &client, "placer after the restart").await?;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let row = orders::find(run, &client, Listing::AllOpen, resting).await.ok().flatten();
    let (after, mut evidence) = cancel(run, &client, &updates, held).await?;
    evidence.insert(0, format!("cancel of held order {held} after the restart: {after:?}"));
    let findings = vec![
        Finding::new(HELD, Verdict::judge(after.iter().any(|c| c == "10147"), after.iter().any(|c| c == "202")), evidence),
        Finding::new(
            RESTING,
            Verdict::judge(row.as_ref().is_some_and(|r| Some(r.perm_id) == before), before.is_some() && row.as_ref().is_none_or(|r| Some(r.perm_id) != before)),
            vec![format!("perm id before {before:?}, after {:?}", row.as_ref().map(|r| r.perm_id))],
        ),
    ];
    cancel(run, &client, &updates, resting).await?;
    client.disconnect().await;
    Ok(findings)
}

/// Held orders cancelled while TWS's link to IB is lost.
async fn during_outage(run: &Run) -> Outcome {
    const BEFORE: &str = "Cancelling a held order placed before the cut answers Cancelled, 202, 161 while TWS's link is lost";
    const DURING: &str = "A held order placed while the link is lost draws no status and no 1104, and its cancel answers Cancelled, 202, 161";
    const AFTER: &str = "After the restore neither order is listed";
    let notices = Notices::new();
    let (client, stream) = tws::connect_with_notices(run, PLACER).await?;
    let client = Arc::new(client);
    notices.record_with_link(run, "placer", stream, client.clone());
    let updates = Updates::watch(run, &client, "placer").await?;
    let net = NetWatch::spawn(run);
    let mut operator = Operator::for_outage(run, &net);
    let first_held = place_held(run, &client).await?;
    let first_id = first_held.id;

    let cut = operator.cut("Cut the network now (Wi-Fi off or uplink unplugged).").await;
    let lost = match cut {
        Some(cut) => operator.wait_loss(&notices, Some("placer"), &[1100], cut, Duration::from_secs(300)).await,
        None => None,
    };
    let (Some(cut), Some(lost)) = (cut, lost) else {
        if let Some(cut) = cut {
            operator.restore("No 1100 yet. Restore the network now.", cut).await;
        }
        cancel(run, &client, &updates, first_id).await?;
        client.disconnect().await;
        let why = if cut.is_none() { "the connectivity check saw no cut" } else { "no 1100 during the cut" };
        return Ok([BEFORE, DURING, AFTER].map(|claim| Finding::not_observed(claim, why)).into());
    };
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (first, mut evidence) = cancel(run, &client, &updates, first_id).await?;
    evidence.insert(0, format!("1100: {}", lost.describe(run)));
    let mut findings = vec![Finding::new(BEFORE, Verdict::judge(first == DISCARD, first != DISCARD), evidence)];
    let second_held = place_held(run, &client).await?;
    let (second_id, frames) = (second_held.id, second_held.statuses.clone());
    let (second, mut evidence) = cancel(run, &client, &updates, second_id).await?;
    let pending = notices.find(Some("placer"), &[1104], lost.at);
    evidence.insert(0, format!("statuses {frames:?}, 1104 notices {}", pending.len()));
    findings.push(Finding::new(DURING, Verdict::judge(second == DISCARD && frames.is_empty() && pending.is_empty(), second != DISCARD), evidence));

    let restore = operator.restore("Restore the network now.", cut).await.unwrap_or_else(Instant::now);
    let restored = notices.wait_for(Some("placer"), &[1101, 1102], restore, operator.notice_limit(Duration::from_secs(900))).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut evidence = vec![format!("restore: {}", restored.as_ref().map_or("none".into(), |r| r.describe(run)))];
    let mut found = false;
    for held in [&first_held, &second_held] {
        let listed = listed_anywhere(run, &client, held).await;
        found |= listed.found;
        evidence.extend(listed.lines);
    }
    findings.push(Finding::new(AFTER, Verdict::judge(restored.is_some() && !found, found), evidence));
    client.disconnect().await;
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_of_an_early_listing() {
        let case = |rows: &[(&str, i64)]| {
            early_listing(
                &rows
                    .iter()
                    .map(|(status, perm_id)| ((*status).into(), *perm_id))
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(case(&[]), Verdict::NotObserved);
        assert_eq!(case(&[("ApiPending", 0)]), Verdict::Confirmed);
        assert_eq!(case(&[("ApiPending", 0), ("ApiPending", 7)]), Verdict::Refuted);
        assert_eq!(case(&[("PreSubmitted", 0)]), Verdict::Refuted);
    }
}
