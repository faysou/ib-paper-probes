use std::sync::Arc;
use std::time::{Duration, Instant};

use ibapi::accounts::PositionUpdate;
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use super::Outcome;
use crate::net::{NetWatch, Operator};
use crate::notices::Notices;
use crate::orders::next_before;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 901;

pub const PROBE: Probe = Probe {
    name: "positions_cancel_and_outage",
    question: "Does cancelPositions stop the reply it cancels, and how does a positions request end during an internet outage?",
    steps: &[
        "read positions once as the baseline",
        "request positions and cancel at once, then request again and count frames nobody reads",
        "with --outage: cut the network, request positions twice after the 1100, restore, request again",
    ],
    expected: "the cancelled request's frames still arrive and the next request reads its own reply; during an outage each request ends with 2151 and a request after the restore completes",
    places: NOTHING,
    duration: "25 s; with --outage about 3 minutes plus the cut",
    needs: Need::Nothing,
    options: &[("--outage", "run the outage part instead; needs a network cut")],
    clients: &[CLIENT],
};

/// What one positions request delivered.
struct Reply {
    positions: usize,
    ended: bool,
    outcome: String,
}

async fn read(run: &Run, client: &Client, label: &str, limit: Duration) -> Result<Reply, Error> {
    let sent = Instant::now();
    let mut reply = Reply { positions: 0, ended: false, outcome: format!("no end within {} s", limit.as_secs()) };
    let mut subscription = client.positions().await?;
    let deadline = sent + limit;
    while let Some(item) = next_before(&mut subscription, deadline).await {
        match item {
            Ok(SubscriptionItem::Data(PositionUpdate::Position(_))) => reply.positions += 1,
            Ok(SubscriptionItem::Data(PositionUpdate::End)) => {
                reply.ended = true;
                reply.outcome = format!("PositionEnd after {} ms", sent.elapsed().as_millis());
                break;
            }
            Ok(SubscriptionItem::Notice(n)) => run.line("positions", format!("{label}: notice {}", crate::notices::describe(&n))),
            Ok(SubscriptionItem::Gap(gap)) => run.line("positions", format!("{label}: gap {gap:?}")),
            Err(Error::Notice(n)) => {
                reply.outcome = format!("ended by error {} after {} ms", n.code, sent.elapsed().as_millis());
                break;
            }
            Err(e) => {
                reply.outcome = format!("ended by {e}");
                break;
            }
        }
    }
    run.line("positions", format!("{label}: {} positions, {}", reply.positions, reply.outcome));
    Ok(reply)
}

/// Times of positions frames that no subscription read, from the library's records.
fn unread(run: &Run, from: Instant) -> Vec<String> {
    run.library_lines()
        .into_iter()
        .filter(|(at, text)| *at >= from && text.contains("no shared subscription") && text.contains("Position"))
        .map(|(at, _)| run.clock(at))
        .collect()
}

pub async fn run(run: Run, args: Args) -> Outcome {
    let outage = args.has("--outage");
    if !outage {
        run.capture_library_log(log::LevelFilter::Trace, &["no shared subscription"]);
    }
    let (client, stream) = tws::connect_with_notices(&run, CLIENT).await?;
    let client = Arc::new(client);
    let notices = Notices::new();
    let findings = if outage {
        notices.record_with_link(&run, "client", stream, client.clone());
        during_outage(&run, &client, &notices).await?
    } else {
        notices.record(&run, "client", stream);
        after_cancel(&run, &client).await?
    };
    client.disconnect().await;
    Ok(findings)
}

async fn after_cancel(run: &Run, client: &Client) -> Outcome {
    let limit = Duration::from_secs(15);
    let baseline = read(run, client, "baseline", limit).await?;
    let from = Instant::now();
    let subscription = client.positions().await?;
    let requested = Instant::now();
    subscription.cancel().await;
    let written = requested.elapsed();
    drop(subscription);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let frames = unread(run, from);

    let from = Instant::now();
    client.positions().await?.cancel().await;
    let next = read(run, client, "right after a cancel", limit).await?;
    let done = Instant::now();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let late = unread(run, done);
    let between = unread(run, from).len() - late.len();

    Ok(vec![
        Finding::new(
            "cancelPositions written right after reqPositions does not stop the reply: its frames still arrive",
            Verdict::judge(!frames.is_empty(), baseline.ended && frames.is_empty()),
            vec![
                format!("baseline: {} positions, {}", baseline.positions, baseline.outcome),
                format!("cancel written {} us after the request; frames nobody read in the next 3 s: {}", written.as_micros(), frames.len()),
            ],
        ),
        Finding::new(
            "A request sent right after a cancelled one reads its own reply, complete",
            Verdict::judge(
                next.ended && next.positions == baseline.positions && late.is_empty(),
                (next.ended && next.positions != baseline.positions) || !late.is_empty(),
            ),
            vec![
                format!("new request: {} positions, {}", next.positions, next.outcome),
                format!("frames nobody read before it ended: {between}; after it ended: {}", late.len()),
            ],
        ),
    ])
}

async fn during_outage(run: &Run, client: &Client, notices: &Notices) -> Outcome {
    const FIRST: &str = "A positions request sent after the 1100 ends with 2151";
    const SECOND: &str = "A second request after that one also ends with its own 2151";
    const AFTER: &str = "After the restore a positions request on the same client completes";
    let unreached = |why: &str| Ok([FIRST, SECOND, AFTER].map(|claim| Finding::not_observed(claim, why)).into());

    let net = NetWatch::spawn(run);
    let mut operator = Operator::for_outage(run, &net);
    let baseline = read(run, client, "before the cut", Duration::from_secs(15)).await?;
    let Some(cut) = operator.cut("Cut the network now (Wi-Fi off or uplink unplugged).").await else {
        return unreached("the connectivity check saw no cut");
    };
    let Some(lost) = operator.wait_loss(notices, Some("client"), &[1100], cut, Duration::from_secs(300)).await else {
        operator.restore("No 1100 yet. Restore the network now.", cut).await;
        return unreached("no 1100 during the cut");
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let first = read(run, client, "first request after the 1100", Duration::from_secs(60)).await?;
    let second = read(run, client, "second request after the 1100", Duration::from_secs(60)).await?;
    let mut findings = vec![
        Finding::new(
            FIRST,
            Verdict::judge(first.outcome.contains("2151"), !first.outcome.contains("2151")),
            vec![format!("1100: {}", lost.describe(run)), format!("first request: {} positions, {}", first.positions, first.outcome)],
        ),
        Finding::new(
            SECOND,
            Verdict::judge(second.outcome.contains("2151"), first.outcome.contains("2151") && !second.outcome.contains("2151")),
            vec![format!("second request: {} positions, {}", second.positions, second.outcome)],
        ),
    ];
    operator.restore("Restore the network now.", cut).await;
    let restored = notices.wait_for(Some("client"), &[1101, 1102], lost.at, operator.notice_limit(Duration::from_secs(1800))).await;
    findings.push(match restored {
        Some(restore) => {
            let after = read(run, client, "after the restore", Duration::from_secs(30)).await?;
            Finding::new(
                AFTER,
                Verdict::judge(after.ended && after.positions == baseline.positions, !after.ended),
                vec![format!("restore: {}", restore.describe(run)), format!("request: {} positions (before the cut {}), {}", after.positions, baseline.positions, after.outcome)],
            )
        }
        None => Finding::not_observed(AFTER, "no 1101 or 1102 after the cut"),
    });
    Ok(findings)
}
