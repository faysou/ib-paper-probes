use std::{
    collections::BTreeMap,
    fs,
    fs::File,
    io::{BufWriter, Write as _},
    time::{Duration, Instant},
};

use jiff::Timestamp;
use nautilus_common::{
    actor::DataActor as _,
    messages::data::{DataResponse, DataResponseEnvelope},
};
use nautilus_core::{UUID4, UnixNanos};
use nautilus_interactive_brokers::common::consts::IB;
use nautilus_model::{
    accounts::Account as _, data::BarType, events::account::state::BALANCES_ACCRUED_INFO_KEY,
    identifiers::Venue,
};
use nautilus_trading::strategy::Strategy as _;
use rust_decimal::Decimal;

use crate::{
    EVIDENCE, MINUTE_BARS,
    actor::Observer,
    checks::{
        mark_at, seconds,
        ticks::{cash_hmds_ready, phase_value},
    },
    record::{amounts_text, line},
    session::{client, instrument},
};

#[derive(Debug, Default)]
pub(crate) struct OutageTicks {
    pub(crate) bounds: Option<(Timestamp, Timestamp)>,
    pub(crate) last_before: Option<&'static str>,
    pub(crate) requests: Vec<(UUID4, &'static str)>,
    pub(crate) during_sent: bool,
    pub(crate) after_sent: bool,
    pub(crate) reference_sent: bool,
    pub(crate) after_reply: Option<Instant>,
    pub(crate) account_seen: bool,
    pub(crate) account_wire: Option<Timestamp>,
}

impl Observer {
    // Downloads the closed minute bars around the outage, to compare with the published ones
    pub(crate) fn request_bar_history(&mut self, marks: &str) -> anyhow::Result<()> {
        // A dry run has no outage and still rehearses the request
        let outage = mark_at(marks, "CUT")
            .or_else(|| mark_at(marks, "PORT_DOWN"))
            .unwrap_or_else(Timestamp::now);
        let start = Timestamp::from_second(outage.as_second() - 300)?;
        // The bar closing on a minute is published up to ten seconds later
        let end = Timestamp::from_second((Timestamp::now().as_second() - 15) / 60 * 60)?;
        let id = self.request_bars(
            BarType::from(MINUTE_BARS),
            Some(start),
            Some(end),
            None,
            client(),
            None,
        )?;
        self.bar_history = Some(id);
        line(&format!(
            "HISTORY BARS request id={id} start={start} end={end}"
        ));
        Ok(())
    }

    // Reads the balances and the equity at one instant, so their difference is the holdings
    pub(crate) fn sample_equity(&self) {
        let venue = Venue::from(IB);
        let (balances, accrued, positions) = {
            let cache = self.cache();
            let Some(account) = cache.account_for_venue(&venue) else {
                return;
            };
            let totals = account.balances_total();
            let balances = amounts_text(
                totals
                    .iter()
                    .map(|(currency, total)| (currency.code.as_str(), total.as_decimal())),
            );
            let info = account.last_event().and_then(|event| event.info);
            let accrued = info
                .as_ref()
                .and_then(|info| info.get(BALANCES_ACCRUED_INFO_KEY))
                .and_then(|accrued| accrued.as_object());
            let accrued = amounts_text(accrued.into_iter().flatten().filter_map(
                |(currency, amount)| Some((currency.as_str(), amount.as_str()?.parse().ok()?)),
            ));
            let mut net = BTreeMap::<String, (Decimal, String)>::new();
            for position in cache.positions_open(None, None, None, None, None) {
                net.entry(position.instrument_id.to_string())
                    .or_insert_with(|| (Decimal::ZERO, position.settlement_currency.to_string()))
                    .0 += position.signed_qty;
            }
            let positions = net
                .iter()
                .map(|(instrument, (quantity, currency))| {
                    format!("{instrument}:{}:{currency}", quantity.normalize())
                })
                .collect::<Vec<_>>()
                .join(",");
            (balances, accrued, positions)
        };
        let portfolio = self.portfolio();
        let equity = portfolio.equity(&venue, None);
        let equity = amounts_text(
            equity
                .iter()
                .map(|(currency, value)| (currency.code.as_str(), value.as_decimal())),
        );
        let mut unpriced: Vec<String> = portfolio
            .missing_price_instruments(&venue)
            .iter()
            .map(ToString::to_string)
            .collect();
        unpriced.sort();
        line(&format!(
            "EQUITY balances={balances} accrued={accrued} equity={equity} positions={positions} unpriced={}",
            unpriced.join(",")
        ));
    }

    pub(crate) fn advance_outage_ticks(&mut self, marks: &str) {
        let skipped = phase_value(marks, "HISTORY_NOT_OBSERVED ").is_some();
        if !skipped
            && mark_at(marks, "CUT").is_none()
            && let Err(e) = self.try_precut_ticks(marks)
        {
            line(&format!("OUTAGE TICKS pre-cut request unavailable: {e:#}"));
        }

        let Some(cut) = mark_at(marks, "CUT") else {
            return;
        };
        let restored = mark_at(marks, "RESTORE");
        if !skipped
            && !self.outage_ticks.during_sent
            && restored.is_none()
            && (self.link_lost.is_some() || seconds(cut, Timestamp::now()) >= 10.0)
            && (!self
                .outage_ticks
                .requests
                .iter()
                .any(|(_, label)| label.starts_with("before"))
                || seconds(cut, Timestamp::now()) >= 45.0)
        {
            self.outage_ticks.during_sent = true;
            self.dispatch_optional_ticks("during");
        }

        if let Some(restored) = restored {
            let (quote_resumed, account_resumed) = {
                let evidence = EVIDENCE.lock().unwrap();
                let delivered = |stream: &str| {
                    evidence
                        .as_ref()
                        .and_then(|e| e.deliveries.get(stream))
                        .is_some_and(|(_, last)| *last >= restored)
                };
                (delivered("quotes"), delivered("account"))
            };
            if account_resumed
                && self
                    .outage_ticks
                    .account_wire
                    .is_some_and(|time| time >= restored)
                && !self.outage_ticks.account_seen
            {
                self.outage_ticks.account_seen = true;
                line("OUTAGE ACCOUNT post-restore");
            }
            if !skipped
                && !self.outage_ticks.after_sent
                && (self.link_restored.is_some() || quote_resumed)
            {
                self.outage_ticks.after_sent = true;
                self.dispatch_optional_ticks("after");
            }
            if !skipped
                && !self.outage_ticks.reference_sent
                && self
                    .outage_ticks
                    .after_reply
                    .is_some_and(|at| at.elapsed() >= Duration::from_secs(20))
            {
                self.outage_ticks.reference_sent = true;
                self.dispatch_optional_ticks("reference");
            }
        }
    }

    pub(crate) fn dispatch_optional_ticks(&mut self, label: &'static str) {
        if let Err(e) = self.request_outage_ticks(label) {
            line(&format!("OUTAGE TICKS {label} request unavailable: {e:#}"));
        }
    }

    pub(crate) fn try_precut_ticks(&mut self, marks: &str) -> anyhow::Result<()> {
        let Some(label) = phase_value(marks, "HISTORY_START ").and_then(|label| {
            ["before-1", "before-2", "before-3"]
                .into_iter()
                .find(|known| *known == label)
        }) else {
            return Ok(());
        };
        if self.outage_ticks.last_before == Some(label)
            || mark_at(marks, &format!("HISTORY_END {label}")).is_some()
            || self
                .outage_ticks
                .requests
                .iter()
                .any(|(_, label)| label.starts_with("before"))
        {
            return Ok(());
        }

        let now = Timestamp::now();
        if !cash_hmds_ready(&fs::read_to_string(self.dir.join("node.log"))?, now) {
            return Ok(());
        }

        self.outage_ticks.last_before = Some(label);
        let end = Timestamp::from_second(now.as_second() - 180)?;
        self.outage_ticks.bounds = Some((end - jiff::SignedDuration::from_mins(8), end));
        self.request_outage_ticks(label)
    }

    pub(crate) fn request_outage_ticks(&mut self, label: &'static str) -> anyhow::Result<()> {
        let Some((start, end)) = self.outage_ticks.bounds else {
            return Ok(());
        };
        line(&format!("OUTAGE TICKS dispatch {label}"));
        let id = self.request_quotes(instrument(), Some(start), Some(end), None, client(), None)?;
        self.outage_ticks.requests.push((id, label));
        line(&format!(
            "OUTAGE TICKS request {label} id={id} start={start} end={end}"
        ));
        Ok(())
    }

    pub(crate) fn record_outage_ticks(
        &mut self,
        response: &DataResponseEnvelope,
    ) -> anyhow::Result<()> {
        let Some(index) = self
            .outage_ticks
            .requests
            .iter()
            .position(|(id, _)| id == response.correlation_id())
        else {
            return Ok(());
        };
        let (id, label) = self.outage_ticks.requests.remove(index);
        let (start, end) = self.outage_ticks.bounds.unwrap();
        let reason = response.failure_reason();
        let data = match response.response() {
            Some(DataResponse::Quotes(rows)) => &rows.data[..],
            None if reason.is_some() => &[],
            _ => anyhow::bail!("unexpected payload for outage tick request {label}"),
        };
        let mut output =
            BufWriter::new(File::create(self.dir.join(format!("ticks-{label}.rows")))?);
        for tick in data {
            let mut tick = *tick;
            tick.ts_init = tick.ts_event;
            writeln!(output, "{}	Quote({tick:?})", tick.ts_event)?;
        }
        output.flush()?;

        let lower = UnixNanos::from(start);
        let upper = UnixNanos::from(end);
        let ordered = data
            .windows(2)
            .all(|pair| pair[0].ts_event <= pair[1].ts_event);
        let bounded = data
            .iter()
            .all(|tick| (lower..=upper).contains(&tick.ts_event));
        let status = if reason.is_some() {
            "failed"
        } else {
            "complete"
        };
        line(&format!(
            "OUTAGE TICKS response {label} id={id} status={status} rows={} ordered={ordered} bounded={bounded} first={:?} last={:?} error={reason:?}",
            data.len(),
            data.first().map(|tick| tick.ts_event),
            data.last().map(|tick| tick.ts_event)
        ));
        if label == "after" {
            self.outage_ticks.after_reply = Some(Instant::now());
        }
        Ok(())
    }
}
