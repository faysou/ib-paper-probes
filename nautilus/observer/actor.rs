use std::{fs, num::NonZeroUsize, path::PathBuf, sync::mpsc, time::Instant};

use jiff::Timestamp;
use nautilus_common::{
    actor::DataActor,
    messages::data::DataResponseEnvelope,
    msgbus::{TypedHandler, subscribe_account_state},
    timer::TimeEvent,
};
use nautilus_core::{DurationNanos, UUID4};
use nautilus_interactive_brokers::common::consts::IB;
use nautilus_model::{
    data::{Bar, BarType, OrderBookDeltas, QuoteTick},
    enums::{BookAction, BookType},
    events::{AccountState, OrderEventAny},
    identifiers::{ClientOrderId, Venue},
    orders::Order as _,
};
use nautilus_trading::{
    nautilus_strategy,
    strategy::{Strategy as _, StrategyCore},
};

use crate::{
    DEPTH_REFILL_WINDOW, EQUITY_INTERVAL, EVIDENCE, MINUTE_BARS, TIMER,
    checks::{mark_at, seconds},
    during_cut::OutageTicks,
    fill::CutFill,
    record::{Evidence, account_cash_line, count, line, record_bar_history, record_ready},
    session::{ClientIds, Mode, Snapshot, client, instrument},
};

#[derive(Debug)]
pub(crate) struct Observer {
    pub(crate) core: StrategyCore,
    pub(crate) mode: Mode,
    pub(crate) ids: ClientIds,
    pub(crate) dir: PathBuf,
    pub(crate) started: Instant,
    pub(crate) last_bid: Option<f64>,
    pub(crate) resting: Option<ClientOrderId>,
    pub(crate) second: Option<ClientOrderId>,
    pub(crate) third: Option<ClientOrderId>,
    pub(crate) submit_after_loss: bool,
    pub(crate) cut_seen: bool,
    pub(crate) node_offset: u64,
    pub(crate) link_lost: Option<Timestamp>,
    pub(crate) link_restored: Option<Timestamp>,
    pub(crate) depth_reset: Option<(u64, Option<Instant>)>,
    pub(crate) snapshot: Option<mpsc::Receiver<anyhow::Result<Snapshot>>>,
    pub(crate) recovery_started: Option<Instant>,
    pub(crate) snapshot_retry: Option<Instant>,
    pub(crate) snapshot_done: bool,
    pub(crate) snapshot_mismatches: usize,
    pub(crate) snapshot_last_mismatch: Option<Instant>,
    pub(crate) bar_history: Option<UUID4>,
    pub(crate) cut_fill: Option<CutFill>,
    pub(crate) fill_quote: Option<(f64, f64, Instant)>,
    pub(crate) outage_ticks: OutageTicks,
    pub(crate) equity_sampled: Option<Instant>,
}

nautilus_strategy!(Observer, {
    fn on_order_event(&mut self, event: OrderEventAny) {
        let kind = match &event {
            OrderEventAny::Initialized(_) => "Initialized",
            OrderEventAny::Submitted(_) => "Submitted",
            OrderEventAny::Accepted(_) => "Accepted",
            OrderEventAny::Rejected(_) => "Rejected",
            OrderEventAny::Denied(_) => "Denied",
            OrderEventAny::PendingCancel(_) => "PendingCancel",
            OrderEventAny::Canceled(_) => "Canceled",
            OrderEventAny::Filled(_) => "Filled",
            OrderEventAny::Expired(_) => "Expired",
            OrderEventAny::CancelRejected(_) => "CancelRejected",
            OrderEventAny::CancelDenied(_) => "CancelDenied",
            OrderEventAny::PendingUpdate(_) => "PendingUpdate",
            OrderEventAny::Updated(_) => "Updated",
            OrderEventAny::ModifyRejected(_) => "ModifyRejected",
            OrderEventAny::ModifyDenied(_) => "ModifyDenied",
            _ => "Other",
        };
        let mut state = EVIDENCE.lock().unwrap();
        let evidence = state.get_or_insert_with(Evidence::default);
        if let Some(order) = evidence.orders.get_mut(&event.client_order_id()) {
            order.events.push(kind);
            line(&format!("ORDER {} {kind} {event:?}", order.tag));
            if let OrderEventAny::Filled(fill) = &event {
                line(&format!(
                    "FILL adapter tag={} execution={} fee={:?} quantity={} side={}",
                    order.tag, fill.trade_id, fill.commission, fill.last_qty, fill.order_side
                ));
                if matches!(order.tag, "cut-fill-entry" | "cut-fill-exit") {
                    let kind = if order.tag == "cut-fill-entry" {
                        "PROBE"
                    } else {
                        "OFFSET"
                    };
                    let source = if fill.reconciliation {
                        "recovery"
                    } else {
                        "live"
                    };
                    let fee = fill
                        .commission
                        .map_or_else(|| "-".to_string(), |fee| fee.to_string());
                    line(&format!(
                        "FILL {kind} execution={} executed={} source={source} price={} fee={fee} quantity={} ref={}",
                        fill.trade_id,
                        fill.ts_event.to_rfc3339(),
                        fill.last_px,
                        fill.last_qty,
                        fill.client_order_id,
                    ));
                }
            }
        }
        record_ready(evidence);
    }
});

impl DataActor for Observer {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.started = Instant::now();
        let observe_account = matches!(self.mode, Mode::Cut | Mode::Restart);
        let record_cash = matches!(self.mode, Mode::Dry | Mode::Cut | Mode::Restart);
        // The adapter publishes its first state while connecting, before this strategy starts
        if record_cash
            && let Some(state) = self
                .cache()
                .account_for_venue(&Venue::from(IB))
                .and_then(|account| account.last_event())
        {
            line(&account_cash_line(&state));
        }
        self.subscribe_quotes(instrument(), client(), None);
        self.subscribe_bars(
            BarType::from("EUR/USD.IDEALPRO-5-SECOND-MID-EXTERNAL"),
            client(),
            None,
        );
        self.subscribe_bars(BarType::from(MINUTE_BARS), client(), None);
        self.subscribe_book_deltas(
            instrument(),
            BookType::L2_MBP,
            NonZeroUsize::new(10),
            client(),
            true,
            None,
        );
        subscribe_account_state(
            "events.account.*".into(),
            TypedHandler::from(move |state: &AccountState| {
                count("account");
                if observe_account {
                    line(&format!(
                        "ACCOUNT summary update ts_event={}",
                        state.ts_event
                    ));
                }
                if record_cash {
                    line(&account_cash_line(state));
                }
            }),
            None,
        );
        self.clock().set_timer_ns(
            TIMER,
            DurationNanos::from_secs(1),
            None,
            None,
            None,
            None,
            None,
        )?;
        Ok(())
    }

    fn on_data_response(&mut self, envelope: &DataResponseEnvelope) -> anyhow::Result<()> {
        if self.mode == Mode::Cut && envelope.completed() {
            self.record_outage_ticks(envelope)?;
        }
        if self.bar_history.as_ref() == Some(envelope.correlation_id()) && envelope.completed() {
            record_bar_history(envelope)?;
        }
        Ok(())
    }

    fn on_quote(&mut self, quote: &QuoteTick) -> anyhow::Result<()> {
        if self.cut_fill.is_some() && quote.instrument_id == instrument() {
            self.fill_quote = Some((
                quote.bid_price.as_f64(),
                quote.ask_price.as_f64(),
                Instant::now(),
            ));
        }
        self.last_bid = Some(quote.bid_price.as_f64());
        count("quotes");
        let now = Timestamp::now();
        let crossed = quote.bid_price > quote.ask_price;
        {
            let mut state = EVIDENCE.lock().unwrap();
            let evidence = state.as_mut().unwrap();
            if crossed
                || evidence
                    .last_quote_log
                    .is_none_or(|last| seconds(last, now) >= 5.0)
            {
                evidence.last_quote_log = Some(now);
                line(&format!(
                    "QUOTE bid={} ask={} ts_event={} crossed={crossed}",
                    quote.bid_price,
                    quote.ask_price,
                    quote.ts_event.to_rfc3339(),
                ));
            }
        }
        if self.mode != Mode::Control && self.resting.is_none() {
            self.resting = self.place("resting")?;
        }
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        let span = bar.bar_type.spec().timedelta().as_secs();
        let name = if span == 5 { "bars_5s" } else { "bars_1m" };
        line(&format!(
            "BAR {name} {} close={} o={} h={} l={} c={} v={}",
            bar.ts_event.as_u64() / 1_000_000_000,
            bar.ts_event.to_rfc3339(),
            bar.open,
            bar.high,
            bar.low,
            bar.close,
            bar.volume,
        ));
        count(name);
        Ok(())
    }

    fn on_book_deltas(&mut self, deltas: &OrderBookDeltas) -> anyhow::Result<()> {
        // The clear the adapter sends on subscribe and reconnect carries no market data
        if deltas
            .deltas
            .iter()
            .any(|delta| delta.action != BookAction::Clear)
        {
            count("book_l2");
        }
        for delta in &deltas.deltas {
            match delta.action {
                BookAction::Clear => {
                    self.depth_reset = Some((delta.sequence, None));
                    line(&format!(
                        "BOOK CLEAR {} seq={} ts_event={}",
                        delta.instrument_id,
                        delta.sequence,
                        delta.ts_event.to_rfc3339(),
                    ));
                }
                BookAction::Add => {
                    if let Some((clear, first_add)) = &mut self.depth_reset {
                        if first_add.get_or_insert_with(Instant::now).elapsed()
                            < DEPTH_REFILL_WINDOW
                        {
                            line(&format!(
                                "BOOK REINSERT {} clear_seq={clear} seq={} {:?}",
                                delta.instrument_id, delta.sequence, delta.order,
                            ));
                        } else {
                            self.depth_reset = None;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name != TIMER {
            return Ok(());
        }
        if self.mode == Mode::Control {
            return Ok(());
        }
        if self
            .equity_sampled
            .is_none_or(|last| last.elapsed() >= EQUITY_INTERVAL)
        {
            self.equity_sampled = Some(Instant::now());
            self.sample_equity();
        }
        if self.mode == Mode::Dry {
            if self.second.is_none()
                && self.resting.is_some()
                && self.started.elapsed().as_secs() >= 35
            {
                self.second = self.place("second")?;
            }
            // Late enough that the download holds a bar this run published
            if self.bar_history.is_none() && self.started.elapsed().as_secs() >= 80 {
                self.request_bar_history("")?;
            }
            if self.cut_fill.is_some() {
                let marks = fs::read_to_string(self.dir.join("phase.log"))?;
                self.drive_cut_fill(&marks)?;
            }
            return Ok(());
        }

        let marks = fs::read_to_string(self.dir.join("phase.log"))?;
        if self.bar_history.is_none() && mark_at(&marks, "BARS_CHECK").is_some() {
            self.request_bar_history(&marks)?;
        }
        if self.mode == Mode::Cut {
            self.advance_outage_ticks(&marks);
        }
        self.drive_cut_fill(&marks)?;
        if self.mode == Mode::Cut
            && let Some(cut) = mark_at(&marks, "CUT")
        {
            if !self.cut_seen {
                self.cut_seen = true;
                line("OUTAGE sending new order and cancel for the resting order");
                self.second = self.place("during-cut")?;
                if let Some(id) = self.resting {
                    line(&format!("CANCEL during-cut {id}"));
                    if let Err(e) = self.cancel_order(id, client(), None) {
                        line(&format!("CANCEL during-cut failed: {e:#}"));
                    }
                }
            }
            self.track_execution_link(cut)?;
            if self.submit_after_loss
                && self.third.is_none()
                && self.link_restored.is_none()
                && self
                    .link_lost
                    .is_some_and(|lost| seconds(lost, Timestamp::now()) >= 30.0)
            {
                self.submit_after_loss = false;
                self.third = self.place("after-1100")?;
            }
            self.compare_cut_orders(mark_at(&marks, "RESTORE"));
        } else if self.mode == Mode::Restart {
            self.compare_restart_orders(mark_at(&marks, "PORT_UP"));
        }
        Ok(())
    }

    fn on_stop(&mut self) -> anyhow::Result<()> {
        line("SHUTDOWN begin");
        let fill_ids = self.cut_fill.iter().flat_map(|fill| {
            fill.entries
                .iter()
                .map(|entry| &entry.id)
                .chain(&fill.exits)
        });
        if let Some(fill) = &self.cut_fill {
            for entry in &fill.entries {
                if let Some(order) = self.cache().order(&entry.id) {
                    let reference = if fill.entry_count > 1 {
                        format!(" ref={}", entry.id)
                    } else {
                        String::new()
                    };
                    line(&format!(
                        "FILL PROBE adapter at shutdown status={}{reference}",
                        order.status()
                    ));
                }
            }
        }
        let ids = [self.resting, self.second, self.third]
            .into_iter()
            .flatten()
            .chain(fill_ids.copied())
            .collect::<Vec<_>>();
        for id in ids {
            let open = self
                .cache()
                .order(&id)
                .is_some_and(|order| order.is_open() || order.is_inflight());
            if open {
                line(&format!("CANCEL shutdown {id}"));
                if let Err(e) = self.cancel_order(id, client(), None) {
                    line(&format!("CANCEL shutdown failed: {e:#}"));
                }
            }
        }
        Ok(())
    }
}
