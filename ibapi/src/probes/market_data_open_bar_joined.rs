use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt;
use ibapi::market_data::historical::{Bar, BarSize, BarTimestamp, HistoricalDataFrame, ToDuration, WhatToShow};
use ibapi::market_data::TradingHours;
use ibapi::subscriptions::SubscriptionItem;
use ibapi::Client;
use time::OffsetDateTime;

use super::Outcome;
use crate::instruments::eurusd;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 929;
/// The seconds of each minute at which a request joins the open bar.
const JOIN_SECONDS: [i64; 3] = [8, 23, 38];

pub const PROBE: Probe = Probe {
    name: "market_data_open_bar_joined",
    question: "Does a keep-up-to-date request sent while a bar is open miss what the bar did before the request?",
    steps: &[
        "keep one request for EUR.USD one-minute midpoints open for the whole run",
        "in each minute, open three more, 8, 23, and 38 s after its start, until the bar has closed",
        "a minute after the last bar, download the bars and compare the last update of each",
    ],
    expected: "yes when the first batch leaves the open bar out, as 8 s after its start: open, high, or low can differ from the download, and the close is right. A bar open from its start equals the download",
    places: NOTHING,
    duration: "2 minutes more than the bars to join",
    needs: Need::MarketOpen("FX"),
    options: &[("--minutes <n>", "bars to join (default 8)")],
    clients: &[CLIENT],
};

type Values = (f64, f64, f64, f64);

/// What one request sent for each bar: its value in the first batch, and its last update.
#[derive(Default)]
struct Seen {
    batch: BTreeMap<i64, Values>,
    last: BTreeMap<i64, Values>,
}

fn values(bar: &Bar) -> Values {
    (bar.open, bar.high, bar.low, bar.close)
}

fn start_of(bar: &Bar) -> i64 {
    match bar.date {
        BarTimestamp::DateTime(t) => t.unix_timestamp(),
        BarTimestamp::Date(_) => 0,
    }
}

async fn watch(client: &Client, from: OffsetDateTime, until: OffsetDateTime) -> Result<Seen, ibapi::Error> {
    sleep_until(from).await;
    let eur = eurusd();
    let mut stream = client
        .historical_data(&eur, BarSize::Min)
        .what_to_show(WhatToShow::MidPoint)
        .trading_hours(TradingHours::Extended)
        .duration(600.seconds())
        .subscribe_with_updates()
        .await?;
    let mut seen = Seen::default();
    while let Ok(Some(item)) = tokio::time::timeout(until_instant(until), stream.next()).await {
        match item? {
            SubscriptionItem::Data(HistoricalDataFrame::Bars(bars)) => seen.batch.extend(bars.iter().map(|b| (start_of(b), values(b)))),
            SubscriptionItem::Data(HistoricalDataFrame::Update(bar)) => {
                seen.last.insert(start_of(&bar), values(&bar));
            }
            _ => {}
        }
    }
    Ok(seen)
}

fn until_instant(at: OffsetDateTime) -> Duration {
    (at - OffsetDateTime::now_utc()).try_into().unwrap_or_default()
}

async fn sleep_until(at: OffsetDateTime) {
    tokio::time::sleep(until_instant(at)).await;
}

pub async fn run(run: Run, args: Args) -> Outcome {
    const LEFT_OUT: &str = "A bar the first batch leaves out ends without its start: its open, high, or low can differ from the download";
    const KEPT: &str = "The updates of an open bar in the first batch keep the high and low the batch gave";
    const CLOSE: &str = "The last update of every joined bar has the close of the download";
    const WHOLE: &str = "The last update of a bar that the request saw from its start equals the download";
    let minutes: i64 = args.value("--minutes", 8);
    let client = tws::connect(&run, CLIENT).await?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let first = now - now % 60 + 60;
    let at = |second: i64| OffsetDateTime::from_unix_timestamp(second).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    let end = first + minutes * 60;
    let joins: Vec<(i64, i64)> = (0..minutes).flat_map(|m| JOIN_SECONDS.map(|s| (first + m * 60, s))).collect();
    let joined = futures::future::join_all(joins.iter().map(|(bar, s)| watch(&client, at(bar + s), at(bar + 64))));
    let (whole, joined) = tokio::join!(watch(&client, at(now), at(end + 4)), joined);
    let whole = whole?;
    sleep_until(at(end + 60)).await;
    let eur = eurusd();
    let download = client.historical_data(&eur, BarSize::Min).what_to_show(WhatToShow::MidPoint).trading_hours(TradingHours::Extended).between(at(first), at(end)).fetch().await;
    client.disconnect().await;
    let download: BTreeMap<i64, Values> = download?.bars.iter().map(|b| (start_of(b), values(b))).collect();

    let mut left_out = Tally::default();
    let mut in_batch = Tally::default();
    let mut kept = Tally::default();
    let mut close = Tally::default();
    for ((bar, second), seen) in joins.iter().zip(joined) {
        let seen = seen?;
        let (Some(last), Some(want)) = (seen.last.get(bar), download.get(bar)) else {
            run.line("joined", format!("{} at {second} s: no update or no download", at(*bar)));
            continue;
        };
        let batch = seen.batch.get(bar);
        let text = format!("{} joined at {second} s: batch {batch:?}, last update {last:?}, download {want:?}", at(*bar));
        run.line(if last == want { "equal" } else { "differs" }, &text);
        close.count(last.3 == want.3, &text);
        if let Some(batch) = batch {
            in_batch.count(last == want, &text);
            kept.count(batch.1 <= last.1 && batch.2 >= last.2, &text);
        } else {
            left_out.count(last == want, &text);
        }
    }
    let mut whole_tally = Tally::default();
    for (bar, want) in &download {
        let last = whole.last.get(bar);
        whole_tally.count(last == Some(want), &format!("{}: last update {last:?}, download {want:?}", at(*bar)));
    }
    let mut left_out_evidence = left_out.evidence("equal the download");
    left_out_evidence.push(format!("for comparison, bars in the first batch: {}", in_batch.evidence("equal the download").join("; ")));
    Ok(vec![
        // Quiet first seconds leave nothing to miss, so equal bars refute only when there are many.
        Finding::new(LEFT_OUT, Verdict::judge(!left_out.against.is_empty(), left_out.holds >= 5), left_out_evidence),
        kept.finding(KEPT),
        close.finding(CLOSE),
        whole_tally.finding(WHOLE),
    ])
}

/// How many observations agree with a claim, and the ones that do not.
#[derive(Default)]
struct Tally {
    holds: usize,
    against: Vec<String>,
}

impl Tally {
    fn count(&mut self, holds: bool, text: &str) {
        if holds {
            self.holds += 1;
        } else {
            self.against.push(text.into());
        }
    }

    fn evidence(&self, what: &str) -> Vec<String> {
        let summary = format!("{} {what}, {} do not", self.holds, self.against.len());
        std::iter::once(summary).chain(self.against.iter().cloned()).collect()
    }

    fn finding(&self, claim: &str) -> Finding {
        Finding::new(claim, Verdict::judge(self.holds > 0 && self.against.is_empty(), !self.against.is_empty()), self.evidence("hold"))
    }
}
