use std::time::{Duration, Instant};

use ibapi::orders::{ExecutionFilter, Executions};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use time::OffsetDateTime;

use super::Outcome;
use crate::orders::next_before;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 898;
const LIMIT: Duration = Duration::from_secs(30);

pub const PROBE: Probe = Probe {
    name: "orders_executions_days",
    question: "Does TWS answer an executions request for every number of days, and the request after one it leaves unanswered?",
    steps: &["request the executions of the last 0 to 7 days, one request at a time", "after a request without an end, request the current day on the same connection", "request 2 days with a start time, then two such requests at once"],
    expected: "an end marker for each request within a few seconds",
    places: NOTHING,
    duration: "10 seconds, or up to 5 minutes when TWS does not answer",
    needs: Need::Nothing,
    options: &[],
    clients: &[CLIENT],
};

/// What one request drew: its executions and how long its end took, or `None` without an end.
struct Reply {
    rows: usize,
    end: Option<Duration>,
}

async fn read(run: &Run, client: &Client, last_n_days: i32, time: Option<OffsetDateTime>) -> Result<Reply, Error> {
    let started = Instant::now();
    let mut stream = client.executions(ExecutionFilter { last_n_days, time, ..Default::default() }).await?;
    let mut rows = 0;
    while let Some(item) = next_before(&mut stream, started + LIMIT).await {
        match item {
            Ok(SubscriptionItem::Data(Executions::ExecutionData(_))) => rows += 1,
            Ok(SubscriptionItem::Data(_)) => {}
            Ok(SubscriptionItem::Notice(n)) => run.line("days", format!("{last_n_days}: notice {}", crate::notices::describe(&n))),
            Ok(SubscriptionItem::Gap(gap)) => run.line("days", format!("{last_n_days}: gap {gap:?}")),
            Err(e) => return Err(e),
        }
    }
    let end = Some(started.elapsed()).filter(|elapsed| *elapsed < LIMIT);
    run.line("days", format!("last_n_days {last_n_days}: {rows} executions, end after {end:?}"));
    Ok(Reply { rows, end })
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    const ANSWERS: &str = "TWS ends the reply to an executions request for 0 to 7 days";
    const AFTER: &str = "TWS answers the request that follows an unanswered one on the same connection";
    const TIMED: &str = "TWS ends the reply to a request with a start time, also for two at once";
    let client = tws::connect(&run, CLIENT).await?;
    let mut evidence = Vec::new();
    let mut unanswered = 0;
    let mut after = Vec::new();
    for days in 0..=7 {
        match read(&run, &client, days, None).await {
            Ok(Reply { rows, end: Some(end) }) => evidence.push(format!("last_n_days {days}: {rows} executions, end after {end:?}")),
            Ok(Reply { rows, end: None }) => {
                unanswered += 1;
                evidence.push(format!("last_n_days {days}: {rows} executions, no end within {LIMIT:?}"));
                after.push(match read(&run, &client, 0, None).await {
                    Ok(Reply { rows, end }) => (end.is_some(), format!("after last_n_days {days}: {rows} executions, end after {end:?}")),
                    Err(e) => (false, format!("after last_n_days {days}: {e}")),
                });
            }
            Err(e) => {
                unanswered += 1;
                evidence.push(format!("last_n_days {days}: {e}"));
            }
        }
    }
    let start = Some(OffsetDateTime::now_utc() - time::Duration::days(1));
    let alone = read(&run, &client, 2, start).await;
    let (first, second) = tokio::join!(read(&run, &client, 2, start), read(&run, &client, 2, start));
    let timed: Vec<_> = [("alone", alone), ("first of two at once", first), ("second of two at once", second)]
        .into_iter()
        .map(|(label, reply)| match reply {
            Ok(Reply { rows, end }) => (end.is_some(), format!("{label}: {rows} executions, end after {end:?}")),
            Err(e) => (false, format!("{label}: {e}")),
        })
        .collect();
    client.disconnect().await;
    let mut findings = vec![Finding::new(ANSWERS, Verdict::judge(unanswered == 0, unanswered > 0), evidence)];
    findings.push(if after.is_empty() {
        Finding::not_observed(AFTER, "every request drew an end")
    } else {
        let refused = after.iter().any(|(answered, _)| !answered);
        Finding::new(AFTER, Verdict::judge(!refused, refused), after.into_iter().map(|(_, line)| line).collect())
    });
    let refused = timed.iter().any(|(answered, _)| !answered);
    findings.push(Finding::new(TIMED, Verdict::judge(!refused, refused), timed.into_iter().map(|(_, line)| line).collect()));
    Ok(findings)
}
