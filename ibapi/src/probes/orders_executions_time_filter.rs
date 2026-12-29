use std::time::{Duration, Instant};

use ibapi::orders::{ExecutionFilter, Executions};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};
use time::macros::format_description;
use time::{OffsetDateTime, PrimitiveDateTime, UtcOffset};

use super::Outcome;
use crate::orders::next_before;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 909;

pub const PROBE: Probe = Probe {
    name: "orders_executions_time_filter",
    question: "What does ExecutionFilter::time cut off, and does it reach past the days the filter covers?",
    steps: &["read the last 7 days of executions", "request with time cutoffs, with last_n_days 7 and 0", "check every returned row against the cutoff"],
    expected: "no row older than the cutoff; with last_n_days 0 a cutoff on an earlier day returns today's rows only",
    places: NOTHING,
    duration: "1 minute",
    needs: Need::Nothing,
    options: &[],
    clients: &[CLIENT],
};

/// The instant an execution time names; `None` for a zone this probe does not know.
fn parse_time(text: &str) -> Option<OffsetDateTime> {
    let utc = text.trim_end_matches('Z');
    if let Ok(at) = PrimitiveDateTime::parse(utc, format_description!("[year][month][day]-[hour]:[minute]:[second]")) {
        return Some(at.assume_utc());
    }
    let (clock, zone) = text.rsplit_once(' ')?;
    let at = PrimitiveDateTime::parse(clock, format_description!("[year][month][day] [hour]:[minute]:[second]")).ok()?;
    // Standard time; a row from daylight saving time reads one hour late.
    let hours = match zone {
        "US/Central" => -6,
        "US/Eastern" => -5,
        "GB-Eire" | "Europe/London" | "UTC" | "GMT" => 0,
        "Europe/Berlin" | "Europe/Paris" | "CET" | "MET" => 1,
        "Japan" | "Asia/Tokyo" => 9,
        "Hongkong" | "Asia/Hong_Kong" => 8,
        _ => return None,
    };
    Some(at.assume_offset(UtcOffset::from_hms(hours, 0, 0).ok()?).to_offset(UtcOffset::UTC))
}

struct Rows {
    times: Vec<OffsetDateTime>,
    unread: usize,
}

async fn read(run: &Run, client: &Client, label: &str, last_n_days: i32, time: Option<OffsetDateTime>) -> Result<Rows, Error> {
    let mut stream = client.executions(ExecutionFilter { last_n_days, time, ..Default::default() }).await?;
    let mut rows = Rows { times: Vec::new(), unread: 0 };
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Some(item) = next_before(&mut stream, deadline).await {
        match item {
            Ok(SubscriptionItem::Data(Executions::ExecutionData(d))) => match parse_time(&d.execution.time) {
                Some(at) => rows.times.push(at),
                None => rows.unread += 1,
            },
            Ok(SubscriptionItem::Data(_)) => {}
            Ok(SubscriptionItem::Notice(n)) => run.line("filter", format!("{label}: notice {}", crate::notices::describe(&n))),
            Ok(SubscriptionItem::Gap(gap)) => run.line("filter", format!("{label}: gap {gap:?}")),
            Err(e) => return Err(e),
        }
    }
    rows.times.sort();
    run.line("filter", format!("{label}: {} rows, {} with an unknown zone, earliest {:?}, latest {:?}", rows.times.len(), rows.unread, rows.times.first(), rows.times.last()));
    Ok(rows)
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    const CUTS: &str = "No returned execution is older than the time cutoff";
    const REACH: &str = "With last_n_days 0, a cutoff on an earlier day does not reach that day";
    let client = tws::connect(&run, CLIENT).await?;
    let week = read(&run, &client, "last 7 days", 7, None).await?;
    let today = read(&run, &client, "default filter", 0, None).await?;
    if week.times.is_empty() || week.unread > 0 {
        client.disconnect().await;
        let why = format!("{} readable and {} unreadable executions in 7 days", week.times.len(), week.unread);
        return Ok(vec![Finding::not_observed(CUTS, why.clone()), Finding::not_observed(REACH, why)]);
    }
    let middle = week.times[week.times.len() / 2];
    let now = OffsetDateTime::now_utc();
    let cutoffs = [middle, middle + time::Duration::seconds(1), now - time::Duration::days(2), week.times[week.times.len() - 1] - time::Duration::seconds(1)];
    let mut evidence = Vec::new();
    let (mut older, mut filtered) = (0, false);
    for cutoff in cutoffs {
        let rows = read(&run, &client, &format!("time {cutoff}, last_n_days 7"), 7, Some(cutoff)).await?;
        let early = rows.times.iter().filter(|t| **t < cutoff).count();
        older += early;
        filtered |= rows.times.len() < week.times.len();
        evidence.push(format!("time {cutoff}: {} rows of {}, {early} older than it", rows.times.len(), week.times.len()));
    }
    let mut findings = vec![Finding::new(CUTS, Verdict::judge(older == 0 && filtered, older > 0), evidence)];

    let midnight = now.replace_time(time::Time::MIDNIGHT);
    let earlier = week.times.iter().copied().filter(|t| *t < midnight).min();
    findings.push(match earlier {
        Some(first) => {
            let rows = read(&run, &client, &format!("time {first}, last_n_days 0"), 0, Some(first)).await?;
            Finding::new(
                REACH,
                Verdict::judge(rows.times.len() <= today.times.len(), rows.times.len() > today.times.len()),
                vec![format!("time {first}: {} rows; the default filter gives {}, 7 days give {}", rows.times.len(), today.times.len(), week.times.len())],
            )
        }
        None => Finding::not_observed(REACH, "no execution from an earlier day in the last 7 days"),
    });
    client.disconnect().await;
    Ok(findings)
}
