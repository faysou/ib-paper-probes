//! The open-order and TWS checks the commands and the sessions use.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ibapi::notices::{ConnectivityStatus, LinkState, TwsLink};
use ibapi::Client;

use crate::link;
use crate::notices::Notices;
use crate::orders::{self, Listing, Row};
use crate::run::Run;
use crate::tws;

/// The client id the checks connect as.
const CHECK_CLIENT: i32 = 929;

pub async fn tws(run: &Run, wait_seconds: u64) -> u8 {
    let (client, stream) = match tws::connect_with_notices(run, CHECK_CLIENT).await {
        Ok(pair) => pair,
        Err(e) => {
            run.line("check", format!("TWS DOWN: connect failed: {e}"));
            return 1;
        }
    };
    let client = Arc::new(client);
    Notices::new().record(run, "check", stream);
    tokio::time::sleep(Duration::from_secs(4)).await;
    let usable = |state: &LinkState| {
        !matches!(state.tws, TwsLink::Lost { .. })
            && !state.farms.is_empty()
            && state.farms.iter().all(|f| {
                matches!(
                    f.status,
                    ConnectivityStatus::Ok | ConnectivityStatus::Inactive
                )
            })
    };
    let deadline = Instant::now() + Duration::from_secs(wait_seconds);
    let mut state = client.link_state();
    while !usable(&state) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;
        state = client.link_state();
    }
    let ok = usable(&state);
    run.line(
        "check",
        format!(
            "TWS {}: {}",
            if ok { "OK" } else { "NOT OK" },
            link::describe(&state)
        ),
    );
    settings(run, &client).await;
    client.disconnect().await;
    if ok {
        0
    } else {
        3
    }
}

/// Logs the API settings that change what a probe or a scenario sees.
async fn settings(run: &Run, client: &Client) {
    let text = match tws::api_settings(client).await {
        Ok((master, bypass)) => format!(
            "SETTINGS: Master API client ID {master:?}, Bypass Order Precautions for API Orders {bypass:?}"
        ),
        Err(e) => format!("SETTINGS UNKNOWN: {e}"),
    };
    run.line("check", text);
}

/// Every open order of the client ids in `clients`, or `Err` when TWS did not answer.
async fn open_orders(run: &Run, clients: &[i32]) -> Result<Vec<Row>, String> {
    let mut attempts = 0;
    let client = loop {
        match tws::connect(run, CHECK_CLIENT).await {
            Ok(client) => break client,
            Err(e) if attempts >= 10 => return Err(format!("connect failed: {e}")),
            Err(_) => attempts += 1,
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    };
    let rows = orders::list(run, &client, Listing::AllOpen, Duration::from_secs(20)).await;
    client.disconnect().await;
    rows.map(|rows| {
        rows.into_iter()
            .filter(|r| clients.contains(&r.client_id))
            .collect()
    })
}

fn report(run: &Run, rows: &Result<Vec<Row>, String>) -> u8 {
    match rows {
        Ok(rows) if rows.is_empty() => {
            run.line("check", "ORDERS: 0 open orders of the probe client ids");
            0
        }
        Ok(rows) => {
            for r in rows {
                run.line(
                    "check",
                    format!(
                        "ORDER OPEN: client {} order {} {} {} ref {:?}",
                        r.client_id, r.order_id, r.symbol, r.status, r.order_ref
                    ),
                );
            }
            4
        }
        Err(e) => {
            run.line("check", format!("ORDERS UNKNOWN: {e}"));
            1
        }
    }
}

fn probe_ids() -> Vec<i32> {
    tws::CLIENT_IDS.collect()
}

pub async fn orders(run: &Run) -> u8 {
    report(run, &open_orders(run, &probe_ids()).await)
}

pub async fn cancel(run: &Run, extra: &[String]) -> u8 {
    let listed = match open_orders(run, &probe_ids()).await {
        Ok(rows) => rows,
        Err(e) => return report(run, &Err(e)),
    };
    let mut ids: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
    for r in &listed {
        ids.entry(r.client_id).or_default().push(r.order_id);
    }
    for pair in extra {
        match pair
            .split_once(':')
            .and_then(|(c, o)| Some((c.trim().parse::<i32>().ok()?, o.trim().parse::<i32>().ok()?)))
        {
            Some((client, order)) if tws::CLIENT_IDS.contains(&client) => {
                ids.entry(client).or_default().push(order)
            }
            _ => run.line(
                "check",
                format!("ignored {pair:?}: not <probe client id>:<order id>"),
            ),
        }
    }
    cancel_all(run, ids).await;
    report(run, &open_orders(run, &probe_ids()).await)
}

/// Cancels each order as the client id that placed it, the only one TWS accepts it from.
async fn cancel_all(run: &Run, ids: BTreeMap<i32, Vec<i32>>) {
    for (client_id, mut order_ids) in ids {
        order_ids.sort_unstable();
        order_ids.dedup();
        match tws::connect(run, client_id).await {
            Ok(client) => {
                for id in order_ids {
                    let replies = orders::cancel(run, &client, id, Duration::from_secs(5))
                        .await
                        .unwrap_or_default();
                    run.line(
                        "check",
                        format!(
                            "CANCEL client {client_id} order {id}: {:?}",
                            orders::sequence(&replies)
                        ),
                    );
                }
                client.disconnect().await;
            }
            Err(e) => run.line(
                "check",
                format!("client {client_id}: cannot connect to cancel {order_ids:?}: {e}"),
            ),
        }
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
}

/// The check at the end of a run: cancels what the probe's client ids left open, and returns the
/// exit code for what is left.
pub async fn sweep(run: &Run, clients: &[i32]) -> u8 {
    match open_orders(run, clients).await {
        Ok(rows) if rows.is_empty() => report(run, &Ok(rows)),
        Ok(rows) => {
            run.line(
                "check",
                format!("cancelling {} order(s) the probe left open", rows.len()),
            );
            let mut ids: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
            for r in rows {
                ids.entry(r.client_id).or_default().push(r.order_id);
            }
            cancel_all(run, ids).await;
            report(run, &open_orders(run, clients).await)
        }
        Err(e) => report(run, &Err(e)),
    }
}
