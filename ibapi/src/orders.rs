//! Orders the probes place, and the order operations they repeat: place, cancel, and list, each
//! recording every reply with its time.

use std::time::{Duration, Instant};

use futures::StreamExt;
use ibapi::contracts::Contract;
use ibapi::orders::order_builder::{limit_order, market_order};
use ibapi::orders::{
    Action, ApiOnly, CancelOrder, CompletedOrder, Order, OrderData, OrderState, Orders, PlaceOrder,
};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use crate::notices::describe;
use crate::run::Run;

/// The start of every probe order's reference. Each order gets its own reference, since clients
/// such as the NautilusTrader adapter take orders that share one for a single order.
pub const ORDER_REF: &str = "ibprobe";

pub fn limit(action: Action, quantity: f64, price: f64) -> Order {
    let mut order = limit_order(action, quantity, price);
    order.order_ref = unique_ref();
    order
}

pub fn market(action: Action, quantity: f64) -> Order {
    let mut order = market_order(action, quantity);
    order.order_ref = unique_ref();
    order
}

/// AAPL BUY 1 LMT 1.00 on SMART: it rests at any hour and never fills.
pub fn far_limit(transmit: bool) -> (Contract, Order) {
    let mut order = limit(Action::Buy, 1.0, 1.0);
    order.transmit = transmit;
    (crate::instruments::aapl(), order)
}

/// One reply to an order operation, with its arrival time.
#[derive(Clone, Debug)]
pub struct Reply {
    pub at: Instant,
    pub text: String,
    /// The TWS code when the reply is a notice or an error.
    pub code: Option<i32>,
    /// The status when the reply is an order status or an open order.
    pub status: Option<String>,
    /// The permanent order ID, where the reply carries one.
    pub perm_id: Option<i64>,
}

impl Reply {
    fn new(text: String, code: Option<i32>, status: Option<String>) -> Reply {
        Reply {
            at: Instant::now(),
            text,
            code,
            status,
            perm_id: None,
        }
    }

    fn with_perm_id(self, perm_id: i64) -> Reply {
        Reply {
            perm_id: (perm_id != 0).then_some(perm_id),
            ..self
        }
    }
}

/// The replies as status names and notice codes, in arrival order: `["Cancelled", "202", "161"]`.
pub fn sequence(replies: &[Reply]) -> Vec<String> {
    replies
        .iter()
        .filter_map(|r| r.status.clone().or(r.code.map(|c| c.to_string())))
        .collect()
}

/// The statuses among the replies.
pub fn statuses(replies: &[Reply]) -> Vec<String> {
    replies.iter().filter_map(|r| r.status.clone()).collect()
}

/// Whether a status names a live order at IB.
pub fn is_working(status: &str) -> bool {
    matches!(status, "PreSubmitted" | "Submitted")
}

/// Evidence lines, one per reply.
pub fn lines(run: &Run, replies: &[Reply]) -> Vec<String> {
    replies
        .iter()
        .map(|r| format!("{} {}", run.clock(r.at), r.text))
        .collect()
}

/// Places `order` as `order_id` and records every reply on its subscription for `wait`.
pub async fn place(
    run: &Run,
    client: &Client,
    order_id: i32,
    contract: &Contract,
    order: &Order,
    wait: Duration,
) -> Result<Vec<Reply>, Error> {
    run.line(
        "order",
        format!(
            "place order {order_id}: {:?} {} {} {} lmt={:?} transmit={}",
            order.action,
            order.total_quantity,
            contract.symbol,
            order
                .order_type
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            order.limit_price,
            order.transmit
        ),
    );
    let mut subscription = client.place_order(order_id, contract, order).await?;
    let mut replies = Vec::new();
    let deadline = Instant::now() + wait;
    while let Some(item) = next_before(&mut subscription, deadline).await {
        let reply = match item {
            Ok(SubscriptionItem::Data(PlaceOrder::OrderStatus(s))) => Reply::new(
                format!(
                    "status {} filled={} remaining={} why_held={:?}",
                    s.status, s.filled, s.remaining, s.why_held
                ),
                None,
                Some(s.status.to_string()),
            )
            .with_perm_id(s.perm_id),
            Ok(SubscriptionItem::Data(PlaceOrder::OpenOrder(d))) => Reply::new(
                format!(
                    "openOrder status {} transmit={}",
                    d.order_state.status, d.order.transmit
                ),
                None,
                Some(d.order_state.status.to_string()),
            )
            .with_perm_id(d.order.perm_id),
            Ok(SubscriptionItem::Data(PlaceOrder::ExecutionData(d))) => Reply::new(
                format!(
                    "execution {:?} {} @ {}",
                    d.execution.side, d.execution.shares, d.execution.price
                ),
                None,
                None,
            ),
            Ok(SubscriptionItem::Data(PlaceOrder::CommissionAndFeesReport(_))) => {
                Reply::new("commission report".into(), None, None)
            }
            Ok(SubscriptionItem::Notice(n)) => {
                Reply::new(format!("notice {}", describe(&n)), Some(n.code), None)
            }
            Ok(SubscriptionItem::Gap(gap)) => Reply::new(format!("gap {gap:?}"), None, None),
            Err(Error::Notice(n)) => Reply::new(
                format!("error {} (ends the subscription)", describe(&n)),
                Some(n.code),
                None,
            ),
            Err(e) => Reply::new(format!("error {e}"), None, None),
        };
        run.line("order", format!("order {order_id} reply: {}", reply.text));
        replies.push(reply);
    }
    Ok(replies)
}

/// Cancels `order_id`, records every reply on the cancel's subscription, and returns after
/// `wait`. The library ends that subscription at the cancel's outcome, so what TWS sends after it
/// (161 behind a 202) shows only on the order update stream.
pub async fn cancel(
    run: &Run,
    client: &Client,
    order_id: i32,
    wait: Duration,
) -> Result<Vec<Reply>, Error> {
    run.line("order", format!("cancel order {order_id}"));
    let mut subscription = client.cancel_order(order_id).await?;
    let mut replies = Vec::new();
    let deadline = Instant::now() + wait;
    while let Some(item) = next_before(&mut subscription, deadline).await {
        let reply = match item {
            Ok(SubscriptionItem::Data(CancelOrder::OrderStatus(s))) => Reply::new(
                format!(
                    "status {} filled={} remaining={}",
                    s.status, s.filled, s.remaining
                ),
                None,
                Some(s.status.to_string()),
            ),
            Ok(SubscriptionItem::Notice(n)) => {
                Reply::new(format!("notice {}", describe(&n)), Some(n.code), None)
            }
            Ok(SubscriptionItem::Gap(gap)) => Reply::new(format!("gap {gap:?}"), None, None),
            Err(Error::Notice(n)) => Reply::new(
                format!("error {} (ends the subscription)", describe(&n)),
                Some(n.code),
                None,
            ),
            Err(e) => Reply::new(format!("error {e}"), None, None),
        };
        run.line(
            "order",
            format!("order {order_id} cancel reply: {}", reply.text),
        );
        replies.push(reply);
    }
    tokio::time::sleep(deadline.saturating_duration_since(Instant::now())).await;
    Ok(replies)
}

/// The status and permanent id of each row an own-client open order list holds for `order_id`,
/// status-only rows included, which [`list`] leaves out.
pub async fn open_states(client: &Client, order_id: i32) -> Result<Vec<(String, i64)>, Error> {
    let mut open = client.open_orders().await?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut states = Vec::new();
    while let Some(item) = next_before(&mut open, deadline).await {
        match item? {
            SubscriptionItem::Data(Orders::OrderStatus(s)) if s.order_id == order_id => {
                states.push((s.status.to_string(), s.perm_id));
            }
            SubscriptionItem::Data(Orders::OpenOrder(d)) if d.order.order_id == order_id => {
                states.push((d.order_state.status.to_string(), d.order.perm_id));
            }
            _ => {}
        }
    }
    Ok(states)
}

/// Which order listing to request.
#[derive(Clone, Copy, Debug)]
pub enum Listing {
    /// `reqOpenOrders`: this client's open orders.
    Open,
    /// `reqAllOpenOrders`: every client's open orders.
    AllOpen,
    /// `reqCompletedOrders` for all orders, not only API ones.
    Completed,
}

/// One row of a listing.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub client_id: i32,
    pub order_id: i32,
    pub perm_id: i64,
    pub symbol: String,
    pub status: String,
    pub quantity: f64,
    pub limit_price: Option<f64>,
    pub order_ref: String,
}

/// An item of a list subscription that may describe one order.
pub trait ListingItem {
    fn row(&self) -> Option<Row>;
}

fn row(contract: &Contract, order: &Order, state: &OrderState) -> Row {
    Row {
        client_id: order.client_id,
        order_id: order.order_id,
        perm_id: order.perm_id,
        symbol: contract.symbol.to_string(),
        status: state.status.to_string(),
        quantity: order.total_quantity,
        limit_price: order.limit_price,
        order_ref: order.order_ref.clone(),
    }
}

impl ListingItem for Orders {
    fn row(&self) -> Option<Row> {
        match self {
            Orders::OpenOrder(OrderData {
                contract,
                order,
                order_state,
            }) => Some(row(contract, order, order_state)),
            Orders::OrderStatus(_) => None,
        }
    }
}

/// A completed order's `order_id` can be 0; match it by perm id or order reference.
impl ListingItem for CompletedOrder {
    fn row(&self) -> Option<Row> {
        Some(row(&self.contract, &self.order, &self.order_state))
    }
}

/// Requests a listing and reads it to its end. `Err` says what went wrong.
pub async fn list(
    run: &Run,
    client: &Client,
    listing: Listing,
    limit: Duration,
) -> Result<Vec<Row>, String> {
    let label = format!("{listing:?}");
    let failed = |e: Error| format!("{listing:?}: request failed: {e}");
    match listing {
        Listing::Open => {
            read_listing(
                run,
                &label,
                client.open_orders().await.map_err(failed)?,
                limit,
            )
            .await
        }
        Listing::AllOpen => {
            read_listing(
                run,
                &label,
                client.all_open_orders().await.map_err(failed)?,
                limit,
            )
            .await
        }
        Listing::Completed => {
            read_listing(
                run,
                &label,
                client.completed_orders(ApiOnly::No).await.map_err(failed)?,
                limit,
            )
            .await
        }
    }
}

/// Reads a list subscription to its end, or until `limit`.
pub async fn read_listing<S, T>(
    run: &Run,
    label: &str,
    mut subscription: S,
    limit: Duration,
) -> Result<Vec<Row>, String>
where
    S: futures::Stream<Item = Result<SubscriptionItem<T>, Error>> + Unpin,
    T: ListingItem,
{
    let sent = Instant::now();
    let deadline = sent + limit;
    let mut rows = Vec::new();
    loop {
        match next_before(&mut subscription, deadline).await {
            None if Instant::now() >= deadline => {
                return Err(format!(
                    "{label}: no end within {} s ({} rows so far)",
                    limit.as_secs(),
                    rows.len()
                ))
            }
            None => break,
            Some(Ok(SubscriptionItem::Data(item))) => rows.extend(item.row()),
            Some(Ok(SubscriptionItem::Notice(_) | SubscriptionItem::Gap(_))) => {}
            Some(Err(e)) => return Err(format!("{label}: {e}")),
        }
    }
    let ours: Vec<String> = rows
        .iter()
        .filter(|r| r.order_ref.starts_with(ORDER_REF))
        .map(|r| {
            format!(
                "; probe order {} of client {} {}",
                r.order_id, r.client_id, r.status
            )
        })
        .collect();
    run.line(
        "list",
        format!(
            "{label}: {} rows in {} ms{}",
            rows.len(),
            sent.elapsed().as_millis(),
            ours.concat()
        ),
    );
    Ok(rows)
}

/// An order reference no other order carries, to find the order among completed ones.
pub fn unique_ref() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{ORDER_REF}-{nanos}")
}

/// The row of `client`'s order `order_id` in a fresh listing.
pub async fn find(
    run: &Run,
    client: &Client,
    listing: Listing,
    order_id: i32,
) -> Result<Option<Row>, String> {
    let rows = list(run, client, listing, Duration::from_secs(15)).await?;
    Ok(rows
        .into_iter()
        .find(|r| r.order_id == order_id && r.client_id == client.client_id()))
}

/// The next item, or `None` at the deadline or the end of the stream.
pub async fn next_before<S, T>(stream: &mut S, deadline: Instant) -> Option<T>
where
    S: futures::Stream<Item = T> + Unpin,
{
    let now = Instant::now();
    if now >= deadline {
        return None;
    }
    tokio::time::timeout(deadline - now, stream.next())
        .await
        .ok()
        .flatten()
}
