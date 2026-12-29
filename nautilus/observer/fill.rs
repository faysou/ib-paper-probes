use std::{
    collections::{BTreeMap, BTreeSet},
    sync::mpsc,
    time::{Duration, Instant},
};

use nautilus_common::{actor::DataActor as _, live::get_runtime};
use nautilus_model::{
    enums::{OrderSide, TimeInForce},
    identifiers::ClientOrderId,
    instruments::Instrument as _,
    orders::Order as _,
    types::{Price, Quantity},
};
use nautilus_trading::strategy::Strategy as _;

use crate::{
    FX_IOC_TICKS, SNAPSHOT_INTERVAL, SNAPSHOT_TIMEOUT,
    actor::Observer,
    broker::{CashBalances, cut_fill_at_tws, cut_fill_balance},
    checks::mark_at,
    record::line,
    session::{Mode, client, instrument},
};

#[derive(Debug, Default)]
pub(crate) struct CutFill {
    pub(crate) entries: Vec<CutFillEntry>,
    pub(crate) entry_count: usize,
    pub(crate) last_entry_at: Option<Instant>,
    pub(crate) exits: Vec<ClientOrderId>,
    pub(crate) armed: bool,
    pub(crate) cash_before: CashBalances,
    pub(crate) broker_check: Option<mpsc::Receiver<anyhow::Result<Option<f64>>>>,
    pub(crate) broker_checked_at: Option<Instant>,
    pub(crate) broker_filled: Option<f64>,
    pub(crate) settled: bool,
    pub(crate) changed_before_cut: bool,
}

#[derive(Debug)]
pub(crate) struct CutFillEntry {
    pub(crate) id: ClientOrderId,
    pub(crate) side: OrderSide,
    pub(crate) cancel_requested: Option<Instant>,
}

impl CutFillEntry {
    pub(crate) fn should_cancel(&self, open: bool, accepted: bool, now: Instant) -> bool {
        open && self
            .cancel_requested
            .is_none_or(|last| accepted && now.duration_since(last) >= Duration::from_secs(5))
    }
}

pub(crate) const FX_FILL_SIZE: u32 = 20_000;

// `None` for a quote to price no order from: locked, crossed, wide, or implausible
pub(crate) fn fx_limit_level(
    bid: f64,
    ask: f64,
    side: OrderSide,
    ticks: u8,
    increment: f64,
) -> Option<f64> {
    if ask <= bid || ask - bid > 0.001 || !(0.8..1.5).contains(&bid) {
        return None;
    }
    let offset = f64::from(ticks) * increment;
    Some(if side == OrderSide::Buy {
        ask + offset
    } else {
        bid - offset
    })
}

pub(crate) fn cut_fill_entry(count: usize, index: usize) -> (OrderSide, OrderSide, u8) {
    match (count, index) {
        (3, 0) => (OrderSide::Sell, OrderSide::Buy, 1),
        (3, 2) => (OrderSide::Sell, OrderSide::Buy, 0),
        _ => (OrderSide::Buy, OrderSide::Sell, 0),
    }
}

pub(crate) fn cut_fill_remaining(net: f64, offset: f64, entries: usize) -> anyhow::Result<f64> {
    anyhow::ensure!(
        (0.0..=f64::from(FX_FILL_SIZE) * entries as f64).contains(&net.abs())
            && (0.0..=net.abs()).contains(&offset),
        "Fill probe quantities exceed the entry or unwind bounds"
    );
    Ok((net.abs() - offset).copysign(net))
}

impl Observer {
    pub(crate) fn drive_cut_fill(&mut self, marks: &str) -> anyhow::Result<()> {
        let Some(mut fill) = self.cut_fill.take() else {
            return Ok(());
        };
        let result = self.advance_cut_fill(&mut fill, marks);
        self.cut_fill = Some(fill);
        result
    }

    // The restart phase, and its dry rehearsal, fill and offset at once
    pub(crate) fn fills_at_once(&self) -> bool {
        matches!(self.mode, Mode::Dry | Mode::Restart)
    }

    pub(crate) fn advance_cut_fill(
        &mut self,
        fill: &mut CutFill,
        marks: &str,
    ) -> anyhow::Result<()> {
        if fill.settled || mark_at(marks, "FILL_ARM").is_none() {
            return Ok(());
        }
        let cut = mark_at(marks, "CUT").is_some();
        let abort = mark_at(marks, "FILL_ABORT").is_some();
        let restored = mark_at(marks, "RESTORE").is_some();
        let at_once = self.fills_at_once();
        let unwind = abort
            || at_once && !fill.entries.is_empty()
            || restored && (fill.entry_count == 1 || mark_at(marks, "FILL_RACE_UNWIND").is_some());
        let now = Instant::now();
        let cache = self.cache();
        let mut closed = BTreeMap::new();
        let mut accepted = 0;
        let mut changed_before_cut = false;
        let mut cancels = Vec::new();
        for entry in &mut fill.entries {
            let Some(order) = cache.order(&entry.id) else {
                closed.insert(entry.id.to_string(), (entry.side, None));
                continue;
            };
            let filled = order.filled_qty().as_f64();
            let is_closed = order.is_closed();
            let is_accepted = order.status() == nautilus_model::enums::OrderStatus::Accepted;
            accepted += usize::from(is_accepted);
            changed_before_cut |= !at_once && !cut && (filled > 0.0 || is_closed);
            closed.insert(
                entry.id.to_string(),
                (entry.side, is_closed.then_some(filled)),
            );
            if unwind
                && (!at_once || abort)
                && fill.broker_filled.is_none()
                && entry.should_cancel(order.is_open(), is_accepted, now)
            {
                entry.cancel_requested = Some(now);
                cancels.push(entry.id);
            }
        }
        drop(cache);
        if changed_before_cut && !fill.changed_before_cut {
            fill.changed_before_cut = true;
            line("FILL PROBE entry changed before cut");
        }
        if !unwind {
            if !cut && !fill.changed_before_cut && accepted == fill.entries.len() {
                if accepted == fill.entry_count {
                    if !fill.armed {
                        fill.armed = true;
                        if fill.entry_count == 1 {
                            line(&format!("FILL PROBE armed {}", fill.entries[0].id));
                        } else {
                            line(&format!("FILL PROBE armed entries={accepted}"));
                        }
                    }
                } else if fill
                    .last_entry_at
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(3))
                {
                    self.place_cut_fill_entry(fill, now)?;
                }
            }
            return Ok(());
        }

        for entry in cancels {
            if let Err(e) = self.cancel_order(entry, client(), None) {
                line(&format!("FILL PROBE cancel {entry} failed: {e:#}"));
            }
        }
        let local_filled: Option<f64> = closed.values().map(|(_, qty)| *qty).sum();
        if !closed.is_empty()
            && (fill.entry_count > 1 || local_filled.is_none())
            && fill.broker_filled.is_none()
            && (local_filled.is_some() || self.link_restored.is_some())
        {
            self.check_cut_fill(fill, closed);
        }
        let Some(entry_filled) = fill.broker_filled.or_else(|| {
            (fill.entry_count == 1 || fill.entries.is_empty())
                .then_some(local_filled)
                .flatten()
        }) else {
            return Ok(());
        };
        let cache = self.cache();
        let mut offset = 0.0;
        for exit in &fill.exits {
            let Some(order) = cache.order(exit) else {
                return Ok(());
            };
            if !order.is_closed() {
                return Ok(());
            }
            offset += order.filled_qty().as_f64();
        }
        drop(cache);

        let remaining = cut_fill_remaining(entry_filled, offset, fill.entries.len())?;
        let side = if remaining < 0.0 {
            OrderSide::Buy
        } else {
            OrderSide::Sell
        };
        if remaining == 0.0 {
            fill.settled = true;
            if at_once {
                self.list_fills(fill);
            } else {
                line("FILL PROBE settled");
            }
        } else if fill.exits.len() < 3
            && let Some(price) =
                self.fx_marketable_price(side, (fill.exits.len() as u8 + 1) * FX_IOC_TICKS)?
            && let Some(exit) = self.place_limit_order(
                "cut-fill-exit",
                instrument(),
                side,
                self.fx_fill_quantity(remaining.abs())?,
                price,
                TimeInForce::Ioc,
            )?
        {
            fill.exits.push(exit);
        }
        Ok(())
    }

    pub(crate) fn place_cut_fill_entry(
        &mut self,
        fill: &mut CutFill,
        now: Instant,
    ) -> anyhow::Result<()> {
        if fill.entry_count > 1 && self.fill_quote.is_some_and(|(bid, ask, _)| bid >= ask) {
            return Ok(());
        }
        let (side, quote_side, ticks, time_in_force) = if self.fills_at_once() {
            (
                OrderSide::Buy,
                OrderSide::Buy,
                FX_IOC_TICKS,
                TimeInForce::Ioc,
            )
        } else {
            let (side, quote_side, ticks) = cut_fill_entry(fill.entry_count, fill.entries.len());
            (side, quote_side, ticks, TimeInForce::Gtc)
        };
        if let Some(price) = self.fx_marketable_price(quote_side, ticks)?
            && let Some(id) = self.place_limit_order(
                "cut-fill-entry",
                instrument(),
                side,
                self.fx_fill_quantity(f64::from(FX_FILL_SIZE))?,
                price,
                time_in_force,
            )?
        {
            fill.last_entry_at = Some(now);
            fill.entries.push(CutFillEntry {
                id,
                side,
                cancel_requested: None,
            });
        }
        Ok(())
    }

    // Lists the executions before any restart, while TWS still holds them
    pub(crate) fn list_fills(&self, fill: &CutFill) {
        let refs: BTreeSet<String> = fill
            .entries
            .iter()
            .map(|entry| &entry.id)
            .chain(&fill.exits)
            .map(ToString::to_string)
            .collect();
        let ids = self.ids;
        get_runtime().spawn(async move {
            if let Err(e) = cut_fill_balance(ids, false, Some(&refs)).await {
                line(&format!("FILL PROBE listing failed: {e:#}"));
            }
            line("FILL PROBE settled");
        });
    }

    pub(crate) fn check_cut_fill(
        &self,
        fill: &mut CutFill,
        entries: BTreeMap<String, (OrderSide, Option<f64>)>,
    ) {
        if let Some(check) = &fill.broker_check {
            let result = match check.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(e) => Err(e.into()),
            };
            fill.broker_check = None;
            match result {
                Ok(Some(filled)) => {
                    fill.broker_filled = Some(filled);
                    return;
                }
                Ok(None) => {}
                Err(e) => line(&format!("FILL PROBE TWS check incomplete: {e:#}")),
            }
        }
        if fill
            .broker_checked_at
            .is_some_and(|last| last.elapsed() < SNAPSHOT_INTERVAL)
        {
            return;
        }
        let (tx, rx) = mpsc::channel();
        fill.broker_check = Some(rx);
        fill.broker_checked_at = Some(Instant::now());
        let ids = self.ids;
        let cash_before = fill.cash_before.eur;
        get_runtime().spawn(async move {
            let result = tokio::time::timeout(
                SNAPSHOT_TIMEOUT,
                cut_fill_at_tws(ids, &entries, cash_before),
            )
            .await
            .unwrap_or_else(|e| Err(e.into()));
            let _ = tx.send(result);
        });
    }

    pub(crate) fn fx_fill_quantity(&self, quantity: f64) -> anyhow::Result<Quantity> {
        let inst = self
            .cache()
            .instrument(&instrument())
            .ok_or_else(|| anyhow::anyhow!("EUR/USD instrument is unavailable"))?;
        Ok(inst.make_qty(quantity, None))
    }

    pub(crate) fn fx_marketable_price(
        &self,
        side: OrderSide,
        ticks: u8,
    ) -> anyhow::Result<Option<Price>> {
        let Some((bid, ask, received)) = self.fill_quote else {
            return Ok(None);
        };
        if received.elapsed() > Duration::from_secs(5) {
            return Ok(None);
        }
        let cache = self.cache();
        let inst = cache
            .instrument(&instrument())
            .ok_or_else(|| anyhow::anyhow!("EUR/USD instrument is unavailable"))?;
        Ok(
            fx_limit_level(bid, ask, side, ticks, inst.price_increment().as_f64())
                .map(|price| inst.make_price(price)),
        )
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::buy_through_the_ask(1.0670, 1.0673, OrderSide::Buy, 10, Some(1.0678))]
    #[case::sell_through_the_bid(1.0670, 1.0673, OrderSide::Sell, 20, Some(1.0660))]
    #[case::rest_at_the_bid(1.0670, 1.0673, OrderSide::Sell, 0, Some(1.0670))]
    #[case::locked(1.0673, 1.0673, OrderSide::Sell, 10, None)]
    #[case::crossed(1.0674, 1.0673, OrderSide::Sell, 10, None)]
    #[case::wide(1.0670, 1.0690, OrderSide::Sell, 10, None)]
    fn fx_orders_are_priced_from_a_usable_quote(
        #[case] bid: f64,
        #[case] ask: f64,
        #[case] side: OrderSide,
        #[case] ticks: u8,
        #[case] expected: Option<f64>,
    ) {
        let level = fx_limit_level(bid, ask, side, ticks, 0.00005);
        assert_eq!(
            level.map(|price| (price * 100_000.0).round()),
            expected.map(|price| (price * 100_000.0).round())
        );
    }

    #[rstest]
    #[case(60_000.0, 0.0, 60_000.0)]
    #[case(42_500.0, 20_000.0, 22_500.0)]
    #[case(42_500.0, 42_500.0, 0.0)]
    #[case(-32_500.0, 20_000.0, -12_500.0)]
    #[case(-20_000.0, 20_000.0, 0.0)]
    #[case(0.0, 0.0, 0.0)]
    fn three_entry_unwind_offsets_the_remaining_net_quantity(
        #[case] net: f64,
        #[case] offset: f64,
        #[case] remaining: f64,
    ) {
        assert_eq!(cut_fill_remaining(net, offset, 3).unwrap(), remaining);
    }

    #[rstest]
    #[case(60_001.0, 0.0)]
    #[case(20_000.0, 20_001.0)]
    #[case(-20_000.0, 20_001.0)]
    fn three_entry_unwind_rejects_quantities_outside_its_bounds(
        #[case] bought: f64,
        #[case] sold: f64,
    ) {
        assert_eq!(
            cut_fill_remaining(bought, sold, 3).unwrap_err().to_string(),
            "Fill probe quantities exceed the entry or unwind bounds"
        );
    }

    #[rstest]
    #[case(1, 0, OrderSide::Buy, OrderSide::Sell, 0)]
    #[case(3, 0, OrderSide::Sell, OrderSide::Buy, 1)]
    #[case(3, 1, OrderSide::Buy, OrderSide::Sell, 0)]
    #[case(3, 2, OrderSide::Sell, OrderSide::Buy, 0)]
    fn entries_use_both_sides_of_the_touch(
        #[case] count: usize,
        #[case] index: usize,
        #[case] side: OrderSide,
        #[case] quote: OrderSide,
        #[case] ticks: u8,
    ) {
        assert_eq!(cut_fill_entry(count, index), (side, quote, ticks));
    }

    #[rstest]
    fn open_entries_are_canceled_independently_and_only_accepted_entries_retry() {
        let now = Instant::now();
        let entries = [
            CutFillEntry {
                id: ClientOrderId::from("O-1"),
                side: OrderSide::Buy,
                cancel_requested: None,
            },
            CutFillEntry {
                id: ClientOrderId::from("O-2"),
                side: OrderSide::Sell,
                cancel_requested: Some(now - Duration::from_secs(5)),
            },
            CutFillEntry {
                id: ClientOrderId::from("O-3"),
                side: OrderSide::Sell,
                cancel_requested: Some(now - Duration::from_secs(4)),
            },
        ];
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.should_cancel(true, true, now))
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            [ClientOrderId::from("O-1"), ClientOrderId::from("O-2")]
        );
        assert!(!entries[1].should_cancel(true, false, now));
        assert!(!entries[0].should_cancel(false, true, now));
    }
}
