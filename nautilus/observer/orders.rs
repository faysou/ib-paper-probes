use std::{
    collections::BTreeSet,
    fs::File,
    io::{BufRead as _, BufReader, Seek as _, SeekFrom},
    sync::mpsc,
    time::{Duration, Instant},
};

use ibapi::orders::OrderStatusKind;
use jiff::Timestamp;
use nautilus_common::{actor::DataActor as _, live::get_runtime};
use nautilus_model::{
    enums::{OrderSide, TimeInForce},
    identifiers::{ClientOrderId, InstrumentId},
    instruments::Instrument as _,
    orders::Order as _,
    types::{Price, Quantity},
};
use nautilus_trading::{StrategyNative as _, strategy::Strategy as _};

use crate::{
    EVIDENCE, RECOVERY_WINDOW, SNAPSHOT_INTERVAL, SNAPSHOT_TIMEOUT,
    actor::Observer,
    checks::{execution_link_restored, execution_notice, seconds},
    record::{Evidence, OrderRecord, line},
    session::{Snapshot, client, instrument, tws_snapshot},
};

impl Observer {
    pub(crate) fn place(&mut self, tag: &'static str) -> anyhow::Result<Option<ClientOrderId>> {
        let Some(bid) = self.last_bid else {
            return Ok(None);
        };
        let price = {
            let cache = self.cache();
            let Some(instrument) = cache.instrument(&instrument()) else {
                return Ok(None);
            };
            let increment = instrument.price_increment().as_f64();
            instrument.make_price((bid * 0.8 / increment).floor() * increment)
        };
        self.place_limit(tag, instrument(), Quantity::from("20000"), price)
    }

    pub(crate) fn place_limit(
        &mut self,
        tag: &'static str,
        instrument: InstrumentId,
        qty: Quantity,
        price: Price,
    ) -> anyhow::Result<Option<ClientOrderId>> {
        self.place_limit_order(
            tag,
            instrument,
            OrderSide::Buy,
            qty,
            price,
            TimeInForce::Gtc,
        )
    }

    pub(crate) fn place_limit_order(
        &mut self,
        tag: &'static str,
        instrument: InstrumentId,
        side: OrderSide,
        qty: Quantity,
        price: Price,
        tif: TimeInForce,
    ) -> anyhow::Result<Option<ClientOrderId>> {
        let order = self.order_factory().limit(
            instrument,
            side,
            qty,
            price,
            Some(tif),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let id = order.client_order_id();
        EVIDENCE
            .lock()
            .unwrap()
            .get_or_insert_with(Evidence::default)
            .orders
            .insert(
                id,
                OrderRecord {
                    tag,
                    events: Vec::new(),
                },
            );
        if matches!(tag, "cut-fill-entry" | "cut-fill-exit") {
            line(&format!(
                "ORDER {tag} submit {id} {side} {qty} {instrument} LMT {price}"
            ));
        } else {
            line(&format!(
                "ORDER {tag} submit {id} BUY 20000 EUR/USD LMT {price}"
            ));
        }
        if let Err(e) = self.submit_order(order, None, client(), None) {
            line(&format!("ORDER {tag} submit failed: {e:#}"));
        }
        Ok(Some(id))
    }

    pub(crate) fn track_execution_link(&mut self, cut: Timestamp) -> anyhow::Result<()> {
        let mut reader = BufReader::new(File::open(self.dir.join("node.log"))?);
        reader.seek(SeekFrom::Start(self.node_offset))?;
        let mut entry = String::new();
        while reader.read_line(&mut entry)? > 0 && entry.ends_with('\n') {
            self.node_offset += entry.len() as u64;
            if let Some((stamp, text)) = entry.trim_end().split_once(' ')
                && let Ok(time) = stamp.parse::<Timestamp>()
                && time >= cut
            {
                if matches!(
                    text,
                    "WIRE IN protobuf msg_id=63" | "WIRE IN protobuf msg_id=64"
                ) {
                    self.outage_ticks.account_wire = Some(time);
                }
                if execution_notice(text, 1100) {
                    if self.link_restored.take().is_some() {
                        self.snapshot_done = false;
                        self.recovery_started = None;
                        self.snapshot_mismatches = 0;
                        self.snapshot_last_mismatch = None;
                        self.snapshot_retry = None;
                    }
                    self.link_lost.get_or_insert(time);
                } else if execution_link_restored(text) && self.link_lost.is_some() {
                    self.link_restored.get_or_insert(time);
                    self.submit_after_loss = false;
                }
            }
            entry.clear();
        }
        Ok(())
    }

    pub(crate) fn compare_cut_orders(&mut self, host_restored: Option<Timestamp>) {
        let now = Instant::now();
        let mut result = self.snapshot_result();
        if self.snapshot_done || host_restored.is_none() || self.link_restored.is_none() {
            return;
        }
        if self.recovery_started.is_none() {
            if self.snapshot.is_some() {
                return;
            }
            self.recovery_started = Some(now);
            result = None;
            line("SNAPSHOT recovery eligible after execution link restore and host restore");
        }
        let elapsed = self.recovery_started.unwrap().elapsed();
        if elapsed <= RECOVERY_WINDOW {
            match result {
                Some(Ok(actual)) => match self.compare_snapshot(&actual, true) {
                    Some(true) => {
                        line("SNAPSHOT recovery complete match=true");
                        self.snapshot_done = true;
                    }
                    Some(false) => {
                        self.snapshot_mismatches += 1;
                        self.snapshot_last_mismatch = Some(now);
                    }
                    None => {
                        self.snapshot_mismatches = 0;
                        self.snapshot_last_mismatch = None;
                    }
                },
                Some(Err(e)) => line(&format!("SNAPSHOT failed: {e:#}")),
                None => {}
            }
        }
        if self.snapshot_done {
            return;
        }
        if elapsed >= RECOVERY_WINDOW {
            if self.snapshot_mismatches >= 2
                && self
                    .snapshot_last_mismatch
                    .is_some_and(|last| last.elapsed() <= SNAPSHOT_TIMEOUT)
            {
                line("SNAPSHOT recovery complete match=false");
            } else {
                line("SNAPSHOT recovery incomplete at 60s deadline");
            }
            self.snapshot_done = true;
        } else if self.snapshot.is_none()
            && self.snapshot_retry.is_none_or(|retry| now >= retry)
            && RECOVERY_WINDOW.checked_sub(elapsed).unwrap() >= SNAPSHOT_INTERVAL
        {
            self.start_snapshot(
                SNAPSHOT_TIMEOUT.min(RECOVERY_WINDOW.checked_sub(elapsed).unwrap()),
            );
            self.snapshot_retry = Some(now + SNAPSHOT_INTERVAL);
        }
    }

    pub(crate) fn compare_restart_orders(&mut self, port_up: Option<Timestamp>) {
        if !self.snapshot_done
            && self.snapshot.is_none()
            && port_up.is_some_and(|time| seconds(time, Timestamp::now()) >= 120.0)
        {
            self.start_snapshot(Duration::from_secs(35));
            self.snapshot_done = true;
        }
        match self.snapshot_result() {
            Some(Ok(actual)) => {
                self.compare_snapshot(&actual, false);
            }
            Some(Err(e)) => line(&format!("SNAPSHOT failed: {e:#}")),
            None => {}
        }
    }

    pub(crate) fn snapshot_result(&mut self) -> Option<anyhow::Result<Snapshot>> {
        let result = self.snapshot.as_ref()?.try_recv();
        match result {
            Ok(result) => {
                self.snapshot = None;
                Some(result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(e) => {
                self.snapshot = None;
                Some(Err(e.into()))
            }
        }
    }

    pub(crate) fn start_snapshot(&mut self, timeout: Duration) {
        let refs: BTreeSet<String> = [self.resting, self.second, self.third]
            .into_iter()
            .flatten()
            .map(|id| id.to_string())
            .collect();
        line("SNAPSHOT querying TWS on independent client");
        self.start_snapshot_for(refs, timeout);
    }

    pub(crate) fn start_snapshot_for(&mut self, refs: BTreeSet<String>, timeout: Duration) {
        let (tx, rx) = mpsc::channel();
        self.snapshot = Some(rx);
        let ids = self.ids;
        get_runtime().spawn(async move {
            let result = tokio::time::timeout(timeout, tws_snapshot(ids, &refs, true))
                .await
                .unwrap_or_else(|e| Err(e.into()));
            let _ = tx.send(result);
        });
    }

    pub(crate) fn compare_snapshot(
        &self,
        actual: &Snapshot,
        require_settled: bool,
    ) -> Option<bool> {
        let mut matches = true;
        let mut settling = false;
        let cache = self.cache();
        for id in [self.resting, self.second, self.third]
            .into_iter()
            .flatten()
        {
            let reference = id.to_string();
            let order = cache.order(&id);
            let order = order.as_ref();
            let adapter_open = order.is_some_and(|order| order.is_open());
            let adapter_filled = order.map_or(0.0, |order| order.filled_qty().as_f64());
            let tws_order = actual.orders.get(&reference);
            let open = tws_order.is_some();
            let filled = actual.fills.get(&reference).copied().unwrap_or_default();
            let same = order.is_some_and(|order| order.is_closed() || order.is_open())
                && adapter_open == open
                && (adapter_filled - filled).abs() < 1e-8;
            matches &= same;
            settling |= order.is_some_and(|order| order.is_inflight())
                || tws_order.is_some_and(|(_, status)| {
                    matches!(
                        status,
                        OrderStatusKind::ApiPending
                            | OrderStatusKind::PendingSubmit
                            | OrderStatusKind::PendingCancel
                    )
                });
            line(&format!(
                "SNAPSHOT {id} adapter={:?} adapter_filled={adapter_filled} tws_open={open} tws_filled={filled} match={same}",
                order.map(|order| order.status()),
            ));
        }
        if require_settled && matches && settling {
            line("SNAPSHOT compared settling");
            None
        } else {
            line(&format!("SNAPSHOT compared match={matches}"));
            Some(matches)
        }
    }
}
