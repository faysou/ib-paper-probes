//! One EUR.USD order of a probe client ID, left at TWS for a scenario that needs the order of
//! another client.

use std::time::Duration;

use ibapi::orders::Action;

use crate::instruments::eurusd;
use crate::orders;
use crate::run::Run;
use crate::tws;

/// Places a buy, or a sell with `sell`: at the market, or resting at `limit`. Prints a `PLACED`
/// line and returns 0 when TWS shows the order working or filled.
pub async fn place(
    run: &Run,
    client_id: i32,
    sell: bool,
    quantity: f64,
    limit: Option<f64>,
    order_ref: Option<String>,
) -> u8 {
    let client = match tws::connect(run, client_id).await {
        Ok(client) => client,
        Err(e) => {
            run.line("place", format!("connect failed: {e}"));
            return 1;
        }
    };
    let action = if sell { Action::Sell } else { Action::Buy };
    let mut order = match limit {
        Some(price) => orders::limit(action, quantity, price),
        None => orders::market(action, quantity),
    };
    if let Some(order_ref) = order_ref {
        order.order_ref = order_ref;
    }
    let id = client.next_order_id();
    let placed = orders::place(run, &client, id, &eurusd(), &order, Duration::from_secs(3)).await;
    client.disconnect().await;
    let replies = match placed {
        Ok(replies) => replies,
        Err(e) => {
            run.line("place", format!("order {id} not placed: {e}"));
            return 1;
        }
    };
    let status = replies.iter().rev().find_map(|r| r.status.clone());
    let perm_id = replies.iter().find_map(|r| r.perm_id);
    match (status, perm_id) {
        (Some(status), Some(perm_id)) if status == "Filled" || orders::is_working(&status) => {
            run.raw(&format!(
                "PLACED client={client_id} order={id} perm={perm_id} status={status}"
            ));
            0
        }
        (status, _) => {
            run.line("place", format!("order {id} not accepted: {status:?}"));
            1
        }
    }
}
