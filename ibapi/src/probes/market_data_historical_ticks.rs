use std::time::Duration;

use ibapi::contracts::Contract;
use ibapi::market_data::IgnoreSize;
use ibapi::Error;
use time::{OffsetDateTime, Weekday};

use super::Outcome;
use crate::instruments::{aapl, eurusd};
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 914;
const BLOCKING: i32 = 915;
const WAIT: Duration = Duration::from_secs(60);

pub const PROBE: Probe = Probe {
    name: "market_data_historical_ticks",
    question: "What do historical tick requests return: counts, boundaries, and pages of a time range?",
    steps: &[
        "request 100 ticks ending at 14:00 UTC of the last weekday: AAPL trades, EUR.USD bid/ask and midpoint",
        "page through two minutes of EUR.USD midpoints with between(start, end)",
        "repeat the range on the blocking client",
    ],
    expected: "a reply can hold more ticks than asked (whole seconds), all before the end; between pages the whole range in order; both clients agree",
    places: NOTHING,
    duration: "20 s",
    needs: Need::Nothing,
    options: &[],
    clients: &[CLIENT, BLOCKING],
};

/// 14:00 UTC of the latest weekday that is already past it.
pub(crate) fn last_weekday_afternoon(now: OffsetDateTime) -> OffsetDateTime {
    let mut at = now.replace_time(time::Time::MIDNIGHT) + time::Duration::hours(14);
    while at > now - time::Duration::minutes(10) || matches!(at.weekday(), Weekday::Saturday | Weekday::Sunday) {
        at -= time::Duration::days(1);
    }
    at
}

struct Page {
    name: &'static str,
    ticks: Vec<OffsetDateTime>,
}

fn timeout<T>(result: Result<Result<T, Error>, tokio::time::error::Elapsed>) -> Result<T, Error> {
    result.unwrap_or_else(|_| Err(Error::InvalidArgument(format!("no answer in {} s", WAIT.as_secs()))))
}

async fn between_blocking(run: &Run, contract: Contract, start: OffsetDateTime, end: OffsetDateTime) -> Result<Vec<OffsetDateTime>, Error> {
    let run = run.clone();
    tokio::task::spawn_blocking(move || {
        let client = tws::connect_blocking(&run, BLOCKING)?;
        let reply = client.historical_ticks(&contract).between(start, end).mid_point().map_err(|e| e.error)?;
        Ok(reply.ticks.iter().map(|t| t.time).collect())
    })
    .await
    .unwrap_or_else(|e| Err(Error::InvalidArgument(e.to_string())))
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    const COUNT: &str = "A tick request can return more ticks than asked for";
    const BEFORE: &str = "Every tick of a request with an end time is before that time";
    const RANGE: &str = "between(start, end) returns ticks in time order, all inside the range";
    const BOTH: &str = "The blocking client returns the same number of ticks for the same range";
    let end = last_weekday_afternoon(OffsetDateTime::now_utc());
    let start = end - time::Duration::minutes(2);
    let client = tws::connect(&run, CLIENT).await?;
    let trades = timeout(tokio::time::timeout(WAIT, client.historical_ticks(&aapl()).ending(end).count(100).last()).await);
    let quotes = timeout(tokio::time::timeout(WAIT, client.historical_ticks(&eurusd()).ending(end).count(100).bid_ask(IgnoreSize::No)).await);
    let mids = timeout(tokio::time::timeout(WAIT, client.historical_ticks(&eurusd()).ending(end).count(100).mid_point()).await);
    let mut pages = Vec::new();
    let mut failed = Vec::new();
    match trades {
        Ok(ticks) => pages.push(Page { name: "AAPL trades", ticks: ticks.iter().map(|t| t.time).collect() }),
        Err(e) => failed.push(format!("AAPL trades: {e}")),
    }
    match quotes {
        Ok(ticks) => pages.push(Page { name: "EUR.USD bid/ask", ticks: ticks.iter().map(|t| t.time).collect() }),
        Err(e) => failed.push(format!("EUR.USD bid/ask: {e}")),
    }
    match mids {
        Ok(ticks) => pages.push(Page { name: "EUR.USD midpoint", ticks: ticks.iter().map(|t| t.time).collect() }),
        Err(e) => failed.push(format!("EUR.USD midpoint: {e}")),
    }

    let mut evidence: Vec<String> = pages.iter().map(|p| format!("{}: {} ticks for 100 asked, ending {end}, last at {:?}", p.name, p.ticks.len(), p.ticks.last())).collect();
    evidence.extend(failed);
    let more = pages.iter().any(|p| p.ticks.len() > 100);
    let early = !pages.is_empty() && pages.iter().all(|p| !p.ticks.is_empty() && p.ticks.iter().all(|t| *t < end));
    let late = pages.iter().any(|p| p.ticks.iter().any(|t| *t >= end));
    let mut findings = vec![
        Finding::new(COUNT, Verdict::judge(more, false), evidence.clone()),
        Finding::new(BEFORE, Verdict::judge(early, late), evidence),
    ];

    let ranged = timeout(tokio::time::timeout(WAIT, async { client.historical_ticks(&eurusd()).between(start, end).mid_point().await.map_err(|e| e.error) }).await);
    client.disconnect().await;
    match ranged {
        Ok(reply) => {
            let times: Vec<OffsetDateTime> = reply.ticks.iter().map(|t| t.time).collect();
            let ordered = times.windows(2).all(|w| w[0] <= w[1]);
            let inside = times.iter().all(|t| *t >= start && *t < end);
            findings.push(Finding::new(
                RANGE,
                Verdict::judge(!times.is_empty() && ordered && inside, !ordered || !inside),
                vec![format!("[{start}, {end}): {} ticks, stop {:?}, first {:?}, last {:?}", times.len(), reply.stop, times.first(), times.last())],
            ));
            findings.push(match between_blocking(&run, eurusd(), start, end).await {
                Ok(again) => Finding::new(BOTH, Verdict::judge(again.len() == times.len(), again.len() != times.len()), vec![format!("async {}, blocking {}", times.len(), again.len())]),
                Err(e) => Finding::not_observed(BOTH, e.to_string()),
            });
        }
        Err(e) => findings.extend([RANGE, BOTH].map(|claim| Finding::not_observed(claim, e.to_string()))),
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    #[test]
    fn latest_past_weekday_afternoon() {
        // 2026-11-16 is a Monday.
        assert_eq!(last_weekday_afternoon(datetime!(2026-11-16 09:00 UTC)), datetime!(2026-11-13 14:00 UTC));
        assert_eq!(last_weekday_afternoon(datetime!(2026-11-16 14:05 UTC)), datetime!(2026-11-13 14:00 UTC));
        assert_eq!(last_weekday_afternoon(datetime!(2026-11-16 14:30 UTC)), datetime!(2026-11-16 14:00 UTC));
    }
}
