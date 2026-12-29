//! The library's view of TWS's link (`Client::link_state()`), logged beside the notices. See
//! rust-ibapi `docs/state-machines.md`, "Link state".

use std::sync::Arc;
use std::time::{Duration, Instant};

use ibapi::notices::{LinkState, TwsLink};
use ibapi::Client;

use crate::run::Run;

/// `tws=Lost(12.3s) farms=[usfarm:Ok, ushmds:Broken] epoch=1 data_losses=0 session=0`; the
/// seconds are since the state's `since`, read now.
pub fn describe(state: &LinkState) -> String {
    format!("{} {}", tws(state.tws), counters(state))
}

/// [`describe`] without the elapsed seconds, so two reads of an unchanged state compare equal.
fn key(state: &LinkState) -> String {
    let tws = match state.tws {
        TwsLink::Up => "Up".to_string(),
        TwsLink::Lost { .. } => "Lost".to_string(),
        TwsLink::Unknown { .. } => "Unknown".to_string(),
        other => format!("{other:?}"),
    };
    format!("tws={tws} {}", counters(state))
}

fn tws(link: TwsLink) -> String {
    match link {
        TwsLink::Up => "tws=Up".into(),
        TwsLink::Lost { since } => format!("tws=Lost({:.1}s)", since.elapsed().as_secs_f64()),
        TwsLink::Unknown { since } => format!("tws=Unknown({:.1}s)", since.elapsed().as_secs_f64()),
        other => format!("tws={other:?}"),
    }
}

fn counters(state: &LinkState) -> String {
    let farms: Vec<String> = state
        .farms
        .iter()
        .map(|f| format!("{}:{:?}", f.name.as_deref().unwrap_or("?"), f.status))
        .collect();
    format!(
        "farms=[{}] epoch={} data_losses={} session={}",
        farms.join(", "),
        state.epoch,
        state.data_losses,
        state.session
    )
}

/// Logs `client`'s link state under `link/<label>` now and whenever it changes, checked once a
/// second, until the process ends.
pub fn watch(run: &Run, label: &str, client: Arc<Client>) {
    let run = run.clone();
    let tag = format!("link/{label}");
    tokio::spawn(async move {
        let mut last = String::new();
        loop {
            let state = client.link_state();
            let now = key(&state);
            if now != last {
                run.line(
                    &tag,
                    format!("{} (connected {})", describe(&state), client.is_connected()),
                );
                last = now;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

/// Logs `client`'s link state under `link/<label>`, for a probe to call at a step or a notice.
pub fn log(run: &Run, label: &str, client: &Client) {
    run.line(
        &format!("link/{label}"),
        format!(
            "{} (connected {})",
            describe(&client.link_state()),
            client.is_connected()
        ),
    );
}

/// The first time at or after `from` that `test` holds for `client`'s link state, polled every
/// 200 ms up to `limit`.
pub async fn wait_until(
    client: &Client,
    from: Instant,
    limit: Duration,
    test: impl Fn(&LinkState) -> bool,
) -> Option<Instant> {
    let deadline = from + limit;
    loop {
        if test(&client.link_state()) {
            return Some(Instant::now());
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
