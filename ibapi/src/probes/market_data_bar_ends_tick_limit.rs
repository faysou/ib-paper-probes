use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use futures::StreamExt;
use ibapi::contracts::Contract;
use ibapi::market_data::historical::{Bar, BarSize, BarTimestamp, ToDuration, WhatToShow};
use ibapi::market_data::TradingHours;
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};
use time::macros::{format_description, time};
use time::{Date, OffsetDateTime, Weekday};

use super::Outcome;
use crate::instruments::{aapl, eurusd};
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 931;
const WAIT: Duration = Duration::from_secs(60);
const AFTER_CANCEL: Duration = Duration::from_secs(10);
/// TWS refuses a tick-by-tick request past its limit with this code.
const LIMIT_CODE: i32 = 10190;
/// The id of an error frame, as the library logs incoming frames.
const ERROR_FRAME: &str = "<- protobuf msg_id=4";

pub const PROBE: Probe = Probe {
    name: "market_data_bar_ends_tick_limit",
    question: "What does a request's end do to its last hourly and weekly bar, and what does a cancel of a refused tick-by-tick request draw?",
    steps: &[
        "for AAPL trades and EUR.USD midpoints, request hourly bars ending 17:30, 20:30 and 22:00 UTC of a finished Tuesday, and 30-minute bars ending 17:30",
        "request weekly bars ending 17:30 and 22:00 UTC of that Tuesday, and 22:00 UTC of its Friday",
        "subscribe to tick-by-tick midpoints of five FX pairs, then of a sixth, and cancel the refused sixth",
    ],
    expected: "the 17:00 hourly bar of a request ending 17:30 is the 17:00 30-minute bar; a weekly bar ending mid-Tuesday is dated that Tuesday and holds all of it; the cancel of the refused request draws 300 (no such id)",
    places: NOTHING,
    duration: "40 s",
    needs: Need::MarketOpen("FX"),
    options: &[(
        "--day <yyyy-mm-dd>",
        "the finished Tuesday to ask about (default: the latest one at least 14 days back)",
    )],
    clients: &[CLIENT],
};

fn default_day(today: Date) -> Date {
    let mut day = today - time::Duration::days(14);
    while day.weekday() != Weekday::Tuesday {
        day -= time::Duration::days(1);
    }
    day
}

fn parse_day(text: &str) -> Option<Date> {
    Date::parse(text, format_description!("[year]-[month]-[day]"))
        .ok()
        .filter(|day| day.weekday() == Weekday::Tuesday)
}

fn describe(bar: Option<&Bar>) -> String {
    let Some(bar) = bar else {
        return "no bar".into();
    };
    let date = match bar.date {
        BarTimestamp::DateTime(t) => t.to_offset(time::UtcOffset::UTC).to_string(),
        BarTimestamp::Date(d) => d.to_string(),
    };
    format!(
        "{date} O {} H {} L {} C {} V {:?} count {:?}",
        bar.open, bar.high, bar.low, bar.close, bar.volume, bar.count
    )
}

/// Whether two bars hold the same prices and volume.
fn same(a: &Bar, b: &Bar) -> bool {
    (a.open, a.high, a.low, a.close, a.volume) == (b.open, b.high, b.low, b.close, b.volume)
}

#[derive(Clone)]
struct Instrument {
    name: &'static str,
    contract: Contract,
    what: WhatToShow,
    hours: TradingHours,
}

async fn bars(
    client: &Client,
    of: &Instrument,
    size: BarSize,
    span: ibapi::market_data::historical::Duration,
    end: OffsetDateTime,
) -> Result<Vec<Bar>, Error> {
    let request = client
        .historical_data(&of.contract, size)
        .what_to_show(of.what)
        .trading_hours(of.hours)
        .duration(span)
        .ending(end)
        .fetch();
    match tokio::time::timeout(WAIT, request).await {
        Ok(data) => Ok(data?.bars),
        Err(_) => Err(Error::InvalidArgument(format!(
            "no bars in {} s",
            WAIT.as_secs()
        ))),
    }
}

/// The bar that starts at `start`.
fn starting_at(bars: &[Bar], start: OffsetDateTime) -> Option<&Bar> {
    bars.iter()
        .find(|bar| matches!(bar.date, BarTimestamp::DateTime(t) if t == start))
}

async fn hourly(run: &Run, client: &Client, of: &Instrument, day: Date) -> Result<Finding, Error> {
    let claim = format!(
        "{}: the 17:00 hourly bar of a request ending 17:30 UTC is the 17:00 30-minute bar, not the bar of a later end",
        of.name
    );
    let at = |t| day.with_time(t).assume_utc();
    let hour = at(time!(17:00));
    let mut full = Vec::new();
    let mut evidence = Vec::new();
    for end in [time!(17:30), time!(20:30), time!(22:00)] {
        let reply = bars(client, of, BarSize::Hour, 1.days(), at(end)).await?;
        let bar = starting_at(&reply, hour).cloned();
        let line = format!("1 hour, end {end}: {}", describe(bar.as_ref()));
        run.line("bars", format!("{} {line}", of.name));
        evidence.push(line);
        full.push(bar);
    }
    let reply = bars(client, of, BarSize::Min30, 1.days(), at(time!(17:30))).await?;
    let half = starting_at(&reply, hour);
    let line = format!("30 min, end 17:30: {}", describe(half));
    run.line("bars", format!("{} {line}", of.name));
    evidence.push(line);
    let verdict = match (&full[..], half) {
        ([Some(cut), Some(middle), Some(late)], Some(half)) => {
            let confirmed = same(cut, half) && !same(cut, late) && same(middle, late);
            Verdict::judge(confirmed, !confirmed)
        }
        _ => Verdict::NotObserved,
    };
    Ok(Finding::new(claim, verdict, evidence))
}

async fn weekly(run: &Run, client: &Client, of: &Instrument, day: Date) -> Result<Finding, Error> {
    let claim = format!(
        "{}: a weekly bar whose request ends mid-Tuesday is dated that Tuesday and holds all of it",
        of.name
    );
    let friday = day + time::Duration::days(3);
    let ends = [
        day.with_time(time!(17:30)),
        day.with_time(time!(22:00)),
        friday.with_time(time!(22:00)),
    ];
    let mut last = Vec::new();
    let mut evidence = Vec::new();
    for end in ends {
        let reply = bars(client, of, BarSize::Week, 1.months(), end.assume_utc()).await?;
        let line = format!(
            "1 week, end {} {}: last bar {}",
            end.date(),
            end.time(),
            describe(reply.last())
        );
        run.line("bars", format!("{} {line}", of.name));
        evidence.push(line);
        last.push(reply.last().cloned());
    }
    let verdict = match &last[..] {
        [Some(mid), Some(closed), _] => {
            let confirmed = mid.date == BarTimestamp::Date(day) && same(mid, closed);
            Verdict::judge(confirmed, !confirmed)
        }
        _ => Verdict::NotObserved,
    };
    Ok(Finding::new(claim, verdict, evidence))
}

/// The incoming frames in `lines`, counted by the library's description of each.
fn incoming(lines: &[(Instant, String)], from: Instant) -> BTreeMap<String, usize> {
    let mut frames = BTreeMap::new();
    for (at, line) in lines {
        if let Some(found) = line.find("<- ").filter(|_| *at >= from) {
            *frames.entry(line[found..].to_string()).or_insert(0) += 1;
        }
    }
    frames
}

async fn refused_cancel(run: &Run, client: &Client) -> Result<Vec<Finding>, Error> {
    const REFUSED: &str = "A sixth tick-by-tick instrument draws 10190";
    const NO_SUCH_ID: &str = "A cancel of the refused request draws 300 (no such id)";
    const PAIRS: [(&str, &str); 6] = [
        ("EUR", "USD"),
        ("GBP", "USD"),
        ("AUD", "USD"),
        ("USD", "JPY"),
        ("USD", "CAD"),
        ("NZD", "USD"),
    ];
    let mut streams = Vec::new();
    let mut evidence = Vec::new();
    for (base, quote) in &PAIRS[..5] {
        let contract = Contract::forex(*base, *quote).build();
        let mut stream = client.tick_by_tick(&contract).mid_point().await?;
        let first = tokio::time::timeout(Duration::from_secs(20), stream.next()).await;
        let line = match first {
            Ok(Some(Ok(SubscriptionItem::Data(_)))) => format!("{base}.{quote}: a tick"),
            other => {
                let why = format!("{base}.{quote} did not stream: {other:?}");
                return Ok([REFUSED, NO_SUCH_ID]
                    .map(|claim| Finding::not_observed(claim, why.clone()))
                    .into());
            }
        };
        run.line("ticks", &line);
        evidence.push(line);
        streams.push(stream);
    }
    let (base, quote) = PAIRS[5];
    let contract = Contract::forex(base, quote).build();
    let mut sixth = client.tick_by_tick(&contract).mid_point().await?;
    let first = tokio::time::timeout(Duration::from_secs(20), sixth.next()).await;
    let refusal = match &first {
        Ok(Some(Err(Error::Notice(notice)))) => Some(notice),
        Ok(Some(Ok(SubscriptionItem::Notice(notice)))) => Some(notice),
        _ => None,
    };
    let code = refusal.map(|notice| notice.code);
    let id = refusal.and_then(|notice| notice.request_id);
    let line = format!("{base}.{quote}, the sixth: {first:?}");
    run.line("ticks", &line);
    evidence.push(line);
    if code != Some(LIMIT_CODE) || id.is_none() {
        return Ok(vec![
            Finding::new(
                REFUSED,
                Verdict::judge(false, code.is_some() || first.is_ok()),
                evidence.clone(),
            ),
            Finding::not_observed(NO_SUCH_ID, "the sixth request was not refused"),
        ]);
    }

    let from = Instant::now();
    // Dropping the last handle writes the cancel and releases the request id, so a reply to it is
    // logged as having no recipient
    drop(sixth);
    tokio::time::sleep(AFTER_CANCEL).await;
    let lines = run.library_lines();
    let after = |needle: &str| -> Vec<String> {
        lines
            .iter()
            .filter(|(at, line)| *at >= from && line.contains(needle))
            .map(|(_, line)| line.clone())
            .collect()
    };
    // Message 98 (cancelTickByTick) plus the protobuf offset of 200, as four bytes
    let cancels = after("-> [0, 0, 1, 42, ");
    let unrouted = after("no recipient for");
    let frames = incoming(&lines, from);
    let errors = frames.get(ERROR_FRAME).copied().unwrap_or_default();
    let errors_before = lines
        .iter()
        .filter(|(at, line)| *at < from && line.ends_with(ERROR_FRAME))
        .count();
    let mut after_cancel = vec![
        format!("cancel frames written: {cancels:?}"),
        format!(
            "incoming frames in the {} s after: {frames:?}",
            AFTER_CANCEL.as_secs()
        ),
        format!("replies with no recipient: {unrouted:?}"),
        format!("error frames (msg_id 4) logged before the cancel: {errors_before}"),
    ];
    for line in &after_cancel {
        run.line("cancel", line);
    }
    after_cancel.insert(0, format!("refused with {LIMIT_CODE}"));
    drop(streams);
    let reply = format!("(id={}): [300]", id.unwrap_or_default());
    let answered = unrouted.iter().any(|line| line.contains(&reply));
    // The error frames before the cancel, the 10190 among them, show that the log catches them
    let seen = cancels.len() == 1 && errors_before > 0 && !frames.is_empty();
    Ok(vec![
        Finding::new(REFUSED, Verdict::Confirmed, evidence),
        Finding::new(
            NO_SUCH_ID,
            Verdict::judge(seen && answered && errors == 1, seen && !(answered && errors == 1)),
            after_cancel,
        ),
    ])
}

pub async fn run(run: Run, args: Args) -> Outcome {
    let day = match args.value("--day", String::new()) {
        text if text.is_empty() => default_day(OffsetDateTime::now_utc().date()),
        text => parse_day(&text)
            .ok_or_else(|| Error::InvalidArgument(format!("--day {text}: not a Tuesday")))?,
    };
    run.line("day", format!("asking about {day}"));
    run.capture_library_log(
        log::LevelFilter::Debug,
        &["-> [", "<- ", "no recipient for"],
    );
    let client = tws::connect(&run, CLIENT).await?;
    let instruments = [
        Instrument {
            name: "AAPL TRADES",
            contract: aapl(),
            what: WhatToShow::Trades,
            hours: TradingHours::Regular,
        },
        Instrument {
            name: "EUR.USD MIDPOINT",
            contract: eurusd(),
            what: WhatToShow::MidPoint,
            hours: TradingHours::Extended,
        },
    ];
    let mut findings = Vec::new();
    for of in &instruments {
        findings.push(hourly(&run, &client, of, day).await?);
        findings.push(weekly(&run, &client, of, day).await?);
    }
    findings.extend(refused_cancel(&run, &client).await?);
    client.disconnect().await;
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn default_day_is_a_tuesday_at_least_two_weeks_back() {
        // 2026-12-29 is a Tuesday.
        assert_eq!(default_day(date!(2026 - 12 - 29)), date!(2026 - 12 - 15));
        assert_eq!(default_day(date!(2026 - 12 - 28)), date!(2026 - 12 - 08));
    }

    #[test]
    fn only_a_tuesday_is_a_day() {
        assert_eq!(parse_day("2026-12-22"), Some(date!(2026 - 12 - 22)));
        assert_eq!(parse_day("2026-12-23"), None);
        assert_eq!(parse_day("20261222"), None);
    }
}
