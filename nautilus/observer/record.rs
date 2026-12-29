use std::{collections::BTreeMap, io::Write as _};

use jiff::Timestamp;
use nautilus_common::messages::data::{DataResponse, DataResponseEnvelope};
use nautilus_model::{
    events::{
        AccountState,
        account::state::{BALANCES_ARE_CASH_INFO_KEY, BALANCES_SNAPSHOT_COMPLETE_INFO_KEY},
    },
    identifiers::ClientOrderId,
};
use rust_decimal::Decimal;

use crate::{ACCOUNT, EVIDENCE, OUTPUT, STREAMS};

#[derive(Debug, Default)]
pub(crate) struct Evidence {
    pub(crate) counts: BTreeMap<&'static str, usize>,
    pub(crate) deliveries: BTreeMap<&'static str, (Timestamp, Timestamp)>,
    pub(crate) orders: BTreeMap<ClientOrderId, OrderRecord>,
    pub(crate) last_quote_log: Option<Timestamp>,
    pub(crate) ready: bool,
}

#[derive(Debug)]
pub(crate) struct OrderRecord {
    pub(crate) tag: &'static str,
    pub(crate) events: Vec<&'static str>,
}

pub(crate) fn amounts_text<'a>(amounts: impl IntoIterator<Item = (&'a str, Decimal)>) -> String {
    let sorted: BTreeMap<_, _> = amounts.into_iter().collect();
    sorted
        .iter()
        .map(|(currency, amount)| format!("{currency}:{amount}"))
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn account_cash_line(state: &AccountState) -> String {
    let flag = |key| state.info.as_ref().and_then(|info| info.get_bool(key)) == Some(true);
    format!(
        "ACCOUNT cash complete={} reports_cash={} balances={}",
        flag(BALANCES_SNAPSHOT_COMPLETE_INFO_KEY),
        flag(BALANCES_ARE_CASH_INFO_KEY),
        amounts_text(
            state
                .balances
                .iter()
                .map(|balance| (balance.currency.code.as_str(), balance.total.as_decimal()))
        ),
    )
}

pub(crate) fn mask(text: &str) -> String {
    ACCOUNT.get().map_or_else(
        || text.to_string(),
        |account| text.replace(account, "DU***"),
    )
}

pub(crate) fn line(text: &str) {
    if let Some(output) = OUTPUT.get() {
        let mut output = output.lock().unwrap();
        writeln!(output, "{} {}", Timestamp::now(), mask(text)).expect("write observer evidence");
    }
}

pub(crate) fn verdict(question: &str, status: &str, evidence: &str) {
    println!("VERDICT\t{question}\t{status}\t{evidence}");
}

pub(crate) fn record_bar_history(response: &DataResponseEnvelope) -> anyhow::Result<()> {
    if let Some(reason) = response.failure_reason() {
        line(&format!("HISTORY BARS failed {reason}"));
        return Ok(());
    }
    let Some(DataResponse::Bars(rows)) = response.response() else {
        anyhow::bail!("unexpected payload for the minute bar history request");
    };
    for bar in &rows.data[..] {
        line(&format!(
            "HISTORY BAR bars_1m {} o={} h={} l={} c={} v={}",
            bar.ts_event.as_u64() / 1_000_000_000,
            bar.open,
            bar.high,
            bar.low,
            bar.close,
            bar.volume,
        ));
    }
    line(&format!("HISTORY BARS complete rows={}", rows.data.len()));
    Ok(())
}

pub(crate) fn count(stream: &'static str) {
    let mut state = EVIDENCE.lock().unwrap();
    let evidence = state.get_or_insert_with(Evidence::default);
    let time = Timestamp::now();
    evidence.deliveries.entry(stream).or_insert((time, time)).1 = time;
    let count = evidence.counts.entry(stream).or_default();
    *count += 1;
    if *count == 1 {
        line(&format!("FIRST {stream}"));
    }
    record_ready(evidence);
}

pub(crate) fn record_ready(evidence: &mut Evidence) {
    if !evidence.ready
        && STREAMS
            .iter()
            .filter(|&&name| name != "book_l2")
            .all(|name| evidence.counts.contains_key(name))
        && evidence
            .orders
            .values()
            .any(|order| order.tag == "resting" && order.events.contains(&"Accepted"))
    {
        evidence.ready = true;
        line("READY resting order accepted and streams active");
    }
}
