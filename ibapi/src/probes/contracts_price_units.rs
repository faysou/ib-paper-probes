use std::time::Duration;

use ibapi::orders::Action;
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::{details_with_rule, increment_at, positions, quantity_of, recent_lows, smart_stock};
use crate::orders::{self, is_working, limit, market};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 913;
const SYMBOLS: [&str; 4] = ["VOD", "SHEL", "DGE", "AZN"];

pub const PROBE: Probe = Probe {
    name: "contracts_price_units",
    question: "For a stock quoted in pence (price magnifier 100), which unit are the market rule price increments in?",
    steps: &[
        "read contract details and market rule of four LSE stocks",
        "pick limit prices on the grid of one reading only: rows as pence, or rows as pounds",
        "send each as BUY 1 and see which TWS refuses with 110",
    ],
    expected: "pounds: the band comes from price / magnifier and the tick is the increment times the magnifier",
    places: "SMART-routed BUY 1 limits 3 to 10 percent below the market on VOD, SHEL, DGE, AZN; all cancelled, any fill sold back",
    duration: "1 minute",
    needs: Need::MarketOpen("LSE"),
    options: &[],
    clients: &[CLIENT],
};

fn on_grid(price: f64, increment: f64) -> bool {
    let steps = price / increment;
    (steps - steps.round()).abs() < 1e-4
}

/// Whether `price` is on the grid with the rows taken as given, and with the rows taken in the
/// contract currency.
fn readings(rows: &[(f64, f64)], magnifier: f64, price: f64) -> Option<(bool, bool)> {
    let as_given = increment_at(rows, price)?;
    let in_currency = increment_at(rows, price / magnifier)? * magnifier;
    Some((on_grid(price, as_given), on_grid(price, in_currency)))
}

fn decimals(price: f64) -> usize {
    format!("{price:.6}").trim_end_matches('0').split('.').nth(1).map_or(0, str::len)
}

/// In `[low, high]`, the shortest price on one reading's grid only, for each reading.
fn discriminating(rows: &[(f64, f64)], magnifier: f64, low: f64, high: f64) -> Vec<(f64, bool)> {
    let finest = [low, high]
        .iter()
        .flat_map(|p| [increment_at(rows, *p), increment_at(rows, p / magnifier).map(|i| i * magnifier)])
        .flatten()
        .fold(f64::MAX, f64::min);
    let step = (finest / 2.0).max(1e-4);
    let mut best: [Option<f64>; 2] = [None, None];
    let mut k = (low / step).ceil();
    while k * step <= high {
        let price = (k * step * 1e6).round() / 1e6;
        if let Some((given, currency)) = readings(rows, magnifier, price) {
            if given != currency {
                let slot = &mut best[usize::from(currency)];
                if slot.is_none_or(|p| decimals(price) < decimals(p)) {
                    *slot = Some(price);
                }
            }
        }
        k += 1.0;
    }
    best.into_iter().enumerate().filter_map(|(i, price)| price.map(|p| (p, i == 1))).collect()
}

struct Answer {
    accepted: bool,
    /// Whether TWS answered as the currency reading says.
    agrees: bool,
    line: String,
}

async fn probe_symbol(run: &Run, client: &Client, symbol: &str) -> Result<Vec<Answer>, Error> {
    let (details, rows) = details_with_rule(client, &smart_stock(symbol, "LSE", "GBP")).await?;
    let magnifier = f64::from(details.price_magnifier.max(1));
    let (lows, close) = recent_lows(client, &details.contract).await?;
    let reference = lows.iter().rev().take(12).copied().fold(close, f64::min);
    run.line("rule", format!("{symbol}: price magnifier {}, rule rows {rows:?}, reference {reference}", details.price_magnifier));
    let before = quantity_of(&positions(run, client, "before").await, details.contract.contract_id);
    let mut answers = Vec::new();
    for (price, currency_grid) in discriminating(&rows, magnifier, reference * 0.93, reference * 0.97) {
        let id = client.next_order_id();
        let replies = orders::place(run, client, id, &details.contract, &limit(Action::Buy, 1.0, price), Duration::from_millis(2500)).await?;
        let accepted = orders::statuses(&replies).iter().any(|s| is_working(s) || s == "Filled");
        let refused = replies.iter().any(|r| r.code == Some(110));
        if accepted {
            orders::cancel(run, client, id, Duration::from_millis(2500)).await?;
        }
        let line = format!(
            "{symbol} {price}: on the grid as {}, TWS {}",
            if currency_grid { "pounds only" } else { "pence only" },
            if accepted { "accepted it" } else if refused { "refused it with 110" } else { "answered neither" }
        );
        run.line("price", &line);
        if accepted || refused {
            answers.push(Answer {
                accepted, agrees: accepted == currency_grid, line });
        }
    }
    let bought = quantity_of(&positions(run, client, "after").await, details.contract.contract_id) - before;
    if bought > 0.0 {
        run.line("flatten", format!("{symbol}: a limit filled, selling {bought} back"));
        let id = client.next_order_id();
        orders::place(run, client, id, &details.contract, &market(Action::Sell, bought), Duration::from_secs(15)).await?;
    }
    Ok(answers)
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    let client = tws::connect(&run, CLIENT).await?;
    let mut answers = Vec::new();
    let mut failures = Vec::new();
    for symbol in SYMBOLS {
        match probe_symbol(&run, &client, symbol).await {
            Ok(found) => answers.extend(found),
            Err(e) => failures.push(format!("{symbol}: {e}")),
        }
    }
    client.disconnect().await;
    // Confirmed needs both: a price of the pound grid accepted and one of the pence grid refused.
    let both = answers.iter().any(|a| a.accepted) && answers.iter().any(|a| !a.accepted);
    let agree = both && answers.iter().all(|a| a.agrees);
    let disagree = answers.iter().any(|a| !a.agrees);
    let mut evidence: Vec<String> = answers.into_iter().map(|a| a.line).collect();
    evidence.extend(failures);
    Ok(vec![Finding::new(
        "Market rule increments of an LSE stock are in pounds: TWS accepts the price on that grid and refuses the one on the pence grid",
        Verdict::judge(agree, disagree),
        evidence,
    )])
}
