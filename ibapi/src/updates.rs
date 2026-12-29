//! A record of everything one client receives on its order update stream.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::StreamExt;
use ibapi::orders::OrderUpdate;
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use crate::notices::describe;
use crate::run::Run;

#[derive(Clone, Debug)]
pub enum Kind {
    Status(String),
    Open { status: String },
    Notice(i32),
    Execution { side: String, shares: f64 },
    Commission,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub at: Instant,
    /// The order the update names; `-1` when it names none.
    pub order_id: i32,
    /// The permanent id the update carries; 0 when it carries none.
    pub perm_id: i64,
    pub kind: Kind,
}

#[derive(Clone, Default)]
pub struct Updates {
    events: Arc<Mutex<Vec<Event>>>,
}

impl Updates {
    /// Records and logs the stream under `updates/<label>` until the client goes away.
    pub async fn watch(run: &Run, client: &Client, label: &str) -> Result<Updates, Error> {
        let mut stream = client.order_update_stream().await?;
        let updates = Updates::default();
        let events = updates.events.clone();
        let run = run.clone();
        let tag = format!("updates/{label}");
        tokio::spawn(async move {
            while let Some(item) = stream.next().await {
                let (order_id, perm_id, kind, text) = match item {
                    Ok(SubscriptionItem::Data(OrderUpdate::OrderStatus(s))) => (
                        s.order_id,
                        s.perm_id,
                        Kind::Status(s.status.to_string()),
                        format!(
                            "status {} filled={} remaining={} perm_id={}",
                            s.status, s.filled, s.remaining, s.perm_id
                        ),
                    ),
                    Ok(SubscriptionItem::Data(OrderUpdate::OpenOrder(d))) => {
                        let status = d.order_state.status.to_string();
                        (
                            d.order.order_id,
                            d.order.perm_id,
                            Kind::Open {
                                status: status.clone(),
                            },
                            format!(
                                "openOrder {status} quantity={} lmt={:?} what_if={}",
                                d.order.total_quantity, d.order.limit_price, d.order.what_if
                            ),
                        )
                    }
                    Ok(SubscriptionItem::Data(OrderUpdate::ExecutionData(d))) => {
                        let e = &d.execution;
                        let security_type = d
                            .contract
                            .security_type
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_default();
                        let text = format!(
                            "execution {security_type} {} {:?} {} @ {}",
                            d.contract.local_symbol, e.side, e.shares, e.price
                        );
                        let kind = Kind::Execution {
                            side: format!("{:?}", e.side),
                            shares: e.shares,
                        };
                        (e.order_id, e.perm_id, kind, text)
                    }
                    Ok(SubscriptionItem::Data(OrderUpdate::CommissionAndFeesReport(r))) => (
                        -1,
                        0,
                        Kind::Commission,
                        format!("commission report for {}", r.execution_id),
                    ),
                    Ok(SubscriptionItem::Data(OrderUpdate::OrderBound(_))) => continue,
                    Ok(SubscriptionItem::Notice(n)) => (
                        n.request_id.unwrap_or(-1),
                        0,
                        Kind::Notice(n.code),
                        format!("notice {}", describe(&n)),
                    ),
                    Ok(SubscriptionItem::Gap(gap)) => {
                        run.line(&tag, format!("gap {gap:?}"));
                        continue;
                    }
                    Err(e) => {
                        run.line(&tag, format!("stream error {e}"));
                        continue;
                    }
                };
                run.line(&tag, format!("order {order_id} {text}"));
                events
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Event {
                        at: Instant::now(),
                        order_id,
                        perm_id,
                        kind,
                    });
            }
        });
        Ok(updates)
    }

    pub fn since(&self, from: Instant) -> Vec<Event> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|e| e.at >= from)
            .cloned()
            .collect()
    }

    /// The status and permanent id of each status and open order frame of `order_id` since `from`.
    pub fn states(&self, order_id: i32, from: Instant) -> Vec<(String, i64)> {
        self.since(from)
            .into_iter()
            .filter(|e| e.order_id == order_id)
            .filter_map(|e| match e.kind {
                Kind::Status(status) | Kind::Open { status } => Some((status, e.perm_id)),
                _ => None,
            })
            .collect()
    }

    /// Status names and notice codes of `order_id` since `from`, in arrival order.
    pub fn sequence(&self, order_id: i32, from: Instant) -> Vec<String> {
        self.since(from)
            .into_iter()
            .filter(|e| e.order_id == order_id)
            .filter_map(|e| match e.kind {
                Kind::Status(status) => Some(status),
                Kind::Notice(code) => Some(code.to_string()),
                _ => None,
            })
            .collect()
    }

    pub fn last_status(&self, order_id: i32, from: Instant) -> Option<String> {
        self.since(from)
            .into_iter()
            .filter(|e| e.order_id == order_id)
            .filter_map(|e| match e.kind {
                Kind::Status(status) => Some(status),
                _ => None,
            })
            .next_back()
    }

    pub fn codes(&self, order_id: i32, from: Instant) -> Vec<i32> {
        self.since(from)
            .into_iter()
            .filter(|e| e.order_id == order_id)
            .filter_map(|e| match e.kind {
                Kind::Notice(code) => Some(code),
                _ => None,
            })
            .collect()
    }
}
