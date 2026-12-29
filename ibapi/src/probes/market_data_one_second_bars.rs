use std::time::{Duration, Instant};

use ibapi::market_data::historical::{BarSize, BarTimestamp, WhatToShow};
use ibapi::market_data::TradingHours;
use time::OffsetDateTime;

use super::market_data_historical_ticks::last_weekday_afternoon;
use super::Outcome;
use crate::instruments::eurusd;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 916;
/// The longest duration TWS accepts for one-second bars.
const REQUEST_SECONDS: i64 = 2000;

pub const PROBE: Probe = Probe {
    name: "market_data_one_second_bars",
    question: "Does a long range of one-second bars come back whole when it takes several requests?",
    steps: &["request EUR.USD one-second midpoints between two instants of the last weekday", "check order, duplicates, range, and gaps at the request boundaries"],
    expected: "bars in order without duplicates, inside the range, with no gap where one request ends and the next starts",
    places: NOTHING,
    duration: "30 s for the default 6000 s range",
    needs: Need::Nothing,
    options: &[("--seconds <s>", "length of the range (default 6000)")],
    clients: &[CLIENT],
};

pub async fn run(run: Run, args: Args) -> Outcome {
    const CLEAN: &str = "A range longer than one request's 2000 s comes back in order, without duplicates, inside the range";
    const SEAMS: &str = "There is no gap of more than 5 s where two requests meet";
    let seconds: i64 = args.value("--seconds", 6000);
    let end = last_weekday_afternoon(OffsetDateTime::now_utc());
    let start = end - time::Duration::seconds(seconds);
    let client = tws::connect(&run, CLIENT).await?;
    let sent = Instant::now();
    let eur = eurusd();
    let request = client.historical_data(&eur, BarSize::Sec).what_to_show(WhatToShow::MidPoint).trading_hours(TradingHours::Extended).between(start, end);
    let data = tokio::time::timeout(Duration::from_secs(600), request.fetch()).await;
    client.disconnect().await;
    let data = match data {
        Ok(data) => data?,
        Err(_) => return Ok([CLEAN, SEAMS].map(|claim| Finding::not_observed(claim, "no answer in 10 minutes")).into()),
    };
    let times: Vec<OffsetDateTime> = data.bars.iter().filter_map(|b| match b.date { BarTimestamp::DateTime(t) => Some(t), BarTimestamp::Date(_) => None }).collect();
    let repeated = times.windows(2).filter(|w| w[1] <= w[0]).count();
    let outside = times.iter().filter(|t| **t < start || **t >= end).count();
    // Requests run back from the end in steps of at most 2000 s.
    let seams: Vec<OffsetDateTime> = (1..=(seconds - 1) / REQUEST_SECONDS).map(|n| end - time::Duration::seconds(n * REQUEST_SECONDS)).collect();
    let gaps: Vec<String> = times
        .windows(2)
        .filter(|w| w[1] - w[0] > time::Duration::seconds(5) && seams.iter().any(|s| w[0] < *s && *s <= w[1]))
        .map(|w| format!("{} s after {}", (w[1] - w[0]).whole_seconds(), w[0]))
        .collect();
    let summary = format!("{} bars for [{start}, {end}) in {:.1} s; first {:?}, last {:?}", times.len(), sent.elapsed().as_secs_f64(), times.first(), times.last());
    run.line("bars", &summary);
    let spans = times.first().is_some_and(|t| *t - start < time::Duration::seconds(60)) && times.last().is_some_and(|t| end - *t < time::Duration::seconds(60));
    Ok(vec![
        Finding::new(CLEAN, Verdict::judge(spans && repeated == 0 && outside == 0, repeated > 0 || outside > 0), vec![summary, format!("out of order or repeated {repeated}, outside the range {outside}")]),
        Finding::new(SEAMS, Verdict::judge(spans && !seams.is_empty() && gaps.is_empty(), !gaps.is_empty()), vec![format!("{} request boundaries, gaps at them: {gaps:?}", seams.len())]),
    ])
}
