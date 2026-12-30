use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt;
use ibapi::contracts::Contract;
use ibapi::market_data::TickLast;
use ibapi::subscriptions::SubscriptionItem;
use tokio::time::Instant;

use super::Outcome;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 932;
/// How many fractional trades of each stream the run prints in full.
const SAMPLES: usize = 5;

pub const PROBE: Probe = Probe {
    name: "market_data_fractional_trades",
    question: "Do both tick-by-tick trade streams of a US stock carry fractional sizes, or only `AllLast`?",
    steps: &[
        "subscribe to the `Last` and `AllLast` tick-by-tick trades of one US stock on one connection",
        "count the trades whose size is not whole, by exchange and special conditions",
    ],
    expected: "`AllLast` carries fractional sizes; whether `Last` does is the question",
    places: NOTHING,
    duration: "2 minutes",
    needs: Need::MarketOpen("US stock market"),
    options: &[
        ("--symbol <s>", "the stock (default AAPL)"),
        ("--seconds <s>", "how long to listen (default 120)"),
    ],
    clients: &[CLIENT],
};

fn is_fractional(size: f64) -> bool {
    size.fract() != 0.0
}

#[derive(Default)]
struct Trades {
    count: usize,
    size: f64,
    fractional: usize,
    /// The size a stream of whole shares leaves out when it drops every fractional trade.
    fractional_size: f64,
    sources: BTreeMap<(String, String), usize>,
    samples: Vec<String>,
}

impl Trades {
    fn add(&mut self, tick: &TickLast) {
        self.count += 1;
        self.size += tick.size;
        if !is_fractional(tick.size) {
            return;
        }
        self.fractional += 1;
        self.fractional_size += tick.size;
        let source = (tick.exchange.clone(), tick.special_conditions.clone());
        *self.sources.entry(source).or_default() += 1;
        if self.samples.len() < SAMPLES {
            self.samples.push(format!(
                "{} price {} size {} exchange {:?} conditions {:?} unreported {}",
                tick.time, tick.price, tick.size, tick.exchange, tick.special_conditions, tick.attributes.unreported
            ));
        }
    }

    fn lines(&self, name: &str) -> Vec<String> {
        let mut lines = vec![format!(
            "{name}: {} trades, size {:.4}; {} fractional, size {:.4}",
            self.count, self.size, self.fractional, self.fractional_size
        )];
        lines.extend(self.sources.iter().map(|((exchange, conditions), count)| {
            format!("{name}: {count} fractional on {exchange:?} with conditions {conditions:?}")
        }));
        lines.extend(self.samples.iter().map(|sample| format!("{name}: {sample}")));
        lines
    }
}

pub async fn run(run: Run, args: Args) -> Outcome {
    const ALL_LAST: &str = "The `AllLast` stream carries trades with a fractional size";
    const LAST: &str = "The `Last` stream carries trades with a fractional size too";
    let symbol: String = args.value("--symbol", "AAPL".to_string());
    let seconds: u64 = args.value("--seconds", 120);
    let client = tws::connect(&run, CLIENT).await?;
    let contract = Contract::stock(symbol.as_str()).build();
    let mut last = client.tick_by_tick(&contract).last().await?;
    let mut all_last = client.tick_by_tick(&contract).all_last().await?;
    let (mut from_last, mut from_all_last) = (Trades::default(), Trades::default());
    let mut ended = None;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while ended.is_none() {
        let (name, item, trades) = tokio::select! {
            () = tokio::time::sleep_until(deadline) => break,
            item = last.next() => ("Last", item, &mut from_last),
            item = all_last.next() => ("AllLast", item, &mut from_all_last),
        };
        match item {
            Some(Ok(SubscriptionItem::Data(tick))) => trades.add(&tick),
            Some(Ok(SubscriptionItem::Notice(notice))) => run.line(name, format!("{notice:?}")),
            other => ended = Some(format!("{name} ended: {other:?}")),
        }
    }
    drop((last, all_last));
    client.disconnect().await;

    let evidence = |name: &str, trades: &Trades| {
        let mut lines = trades.lines(name);
        lines.extend(ended.clone());
        for line in &lines {
            run.line("trades", line);
        }
        lines
    };
    let all_last_lines = evidence("AllLast", &from_all_last);
    let last_lines = evidence("Last", &from_last);
    // Without a fractional `AllLast` trade there was none to look for in `Last`.
    let comparable = from_all_last.fractional > 0 && from_last.count > 0;
    Ok(vec![
        Finding::new(
            ALL_LAST,
            Verdict::judge(from_all_last.fractional > 0, false),
            all_last_lines,
        ),
        Finding::new(
            LAST,
            Verdict::judge(from_last.fractional > 0, comparable),
            last_lines,
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sizes_that_are_not_whole_count_as_fractional() {
        let mut trades = Trades::default();
        for size in [1.0, 0.25, 100.0, 12.5] {
            trades.add(&TickLast { size, exchange: "FINRA".into(), ..TickLast::default() });
        }
        assert_eq!((trades.count, trades.size), (4, 113.75));
        assert_eq!((trades.fractional, trades.fractional_size), (2, 12.75));
        assert_eq!(trades.sources, BTreeMap::from([(("FINRA".to_string(), String::new()), 2)]));
        assert_eq!(trades.samples.len(), 2);
    }
}
