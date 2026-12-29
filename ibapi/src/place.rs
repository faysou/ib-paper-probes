//! One EUR.USD or MES order of a probe client ID, left at TWS for a scenario that needs the order
//! of another client.

use std::time::Duration;

use clap::ValueEnum;
use ibapi::contracts::Contract;
use ibapi::orders::Action;
use ibapi::{Client, Error};

use crate::instruments::{eurusd, mes_months};
use crate::orders;
use crate::run::Run;
use crate::tws;

/// Which MES contract month to trade.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Month {
    Near,
    Far,
}

/// The contract to trade, and the quantity when none is given.
async fn instrument(client: &Client, mes: Option<Month>) -> Result<(Contract, f64), Error> {
    let Some(month) = mes else {
        return Ok((eurusd(), 20_000.0));
    };
    let [near, far] = mes_months(client).await?;
    let contract = match month {
        Month::Near => near,
        Month::Far => far,
    };
    Ok((contract, 1.0))
}

/// Places a buy, or a sell with `sell`, of EUR.USD or of the `mes` month: at the market, or
/// resting at `limit`. Prints a `PLACED` line and returns 0 when TWS shows the order working or
/// filled.
pub async fn place(
    run: &Run,
    client_id: i32,
    sell: bool,
    mes: Option<Month>,
    quantity: Option<f64>,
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
    let (contract, default_quantity) = match instrument(&client, mes).await {
        Ok(instrument) => instrument,
        Err(e) => {
            run.line("place", format!("no contract: {e}"));
            client.disconnect().await;
            return 1;
        }
    };
    let quantity = quantity.unwrap_or(default_quantity);
    let action = if sell { Action::Sell } else { Action::Buy };
    let mut order = match limit {
        Some(price) => orders::limit(action, quantity, price),
        None => orders::market(action, quantity),
    };
    if let Some(order_ref) = order_ref {
        order.order_ref = order_ref;
    }
    let id = client.next_order_id();
    let placed = orders::place(run, &client, id, &contract, &order, Duration::from_secs(3)).await;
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
