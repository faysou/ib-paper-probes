//! Which clients TWS sends the live execution of another client's order, and whether rust-ibapi
//! puts it on their order update stream.

use std::time::{Duration, Instant};

use ibapi::orders::Action;
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::eurusd;
use crate::orders;
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::{Kind, Updates};
use crate::verdict::{Finding, Verdict};

const PLACER: i32 = 928;
const OTHER: i32 = 930;
const QUANTITY: f64 = 20_000.0;
/// The library record of a live execution of another client, which it hands to no subscription.
const UNROUTED: &str = "execution answers no request";

pub const PROBE: Probe = Probe {
    name: "orders_master_client",
    question: "Which clients does TWS send the live execution of another client's order, and does rust-ibapi deliver it?",
    steps: &[
        "read the Master API client ID from the TWS settings",
        "listen with that ID, buy EUR.USD at market as another client, and sell it back",
        "the same, listening with a client ID that is not the master",
    ],
    expected: "on 2026-12-29 TWS sent it to the master client only, and rust-ibapi 6.3.0 did not put it on the order update stream",
    places: "two EUR.USD market buys of 20,000, each sold back",
    duration: "about 1 minute",
    needs: Need::MarketOpen("FX"),
    options: &[],
    clients: &[PLACER],
};

const TO_MASTER: &str =
    "TWS sends the Master API client ID the live execution of another client's order";
const TO_OTHER: &str = "TWS sends no execution of it to a client that is not the master";
const STREAM: &str =
    "rust-ibapi puts no execution of another client's order on the order update stream";

/// What one listening client saw of a market buy of the placer.
struct Heard {
    listener: i32,
    filled: bool,
    /// Execution frames the library handed to no subscription.
    unrouted: usize,
    /// Executions on the order update stream.
    streamed: usize,
}

impl Heard {
    fn line(&self) -> String {
        format!(
            "client {}: {} execution frame(s) delivered to no subscription, {} on the order update stream; the buy filled: {}",
            self.listener, self.unrouted, self.streamed, self.filled
        )
    }
}

/// The verdicts of [`TO_MASTER`], [`TO_OTHER`], and [`STREAM`].
fn judge(master: &Heard, other: &Heard) -> [Verdict; 3] {
    let reached = |heard: &Heard| heard.unrouted + heard.streamed > 0;
    [
        Verdict::judge(
            master.filled && reached(master),
            master.filled && !reached(master),
        ),
        Verdict::judge(
            other.filled && !reached(other),
            other.filled && reached(other),
        ),
        Verdict::judge(
            master.filled && reached(master) && master.streamed == 0,
            master.streamed > 0,
        ),
    ]
}

/// A market order of the placer; whether it filled.
async fn trade(run: &Run, placer: &Client, action: Action) -> Result<bool, Error> {
    let order = orders::market(action, QUANTITY);
    let id = placer.next_order_id();
    let replies = orders::place(
        run,
        placer,
        id,
        &eurusd(),
        &order,
        Duration::from_secs(3),
    )
    .await?;
    let filled = replies.iter().any(|r| r.status.as_deref() == Some("Filled"));
    if !filled {
        orders::cancel(run, placer, id, Duration::from_secs(3)).await?;
    }
    Ok(filled)
}

async fn hear(run: &Run, placer: &Client, listener: i32) -> Result<Heard, Error> {
    let client = tws::connect_listener(run, listener).await?;
    let updates = Updates::watch(run, &client, "listener").await?;
    let from = Instant::now();
    let filled = trade(run, placer, Action::Buy).await?;
    let unrouted = run
        .library_lines()
        .iter()
        .filter(|(at, _)| *at >= from)
        .count();
    let streamed = updates
        .since(from)
        .iter()
        .filter(|event| matches!(event.kind, Kind::Execution { .. }))
        .count();
    client.disconnect().await;
    if filled {
        trade(run, placer, Action::Sell).await?;
    }
    Ok(Heard {
        listener,
        filled,
        unrouted,
        streamed,
    })
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    run.capture_library_log(log::LevelFilter::Debug, &[UNROUTED]);
    let placer = tws::connect(&run, PLACER).await?;
    let (master, _) = tws::api_settings(&placer).await?;
    run.line("tws", format!("Master API client ID: {master:?}"));
    let Some(master) = master.filter(|id| ![PLACER, OTHER].contains(id)) else {
        placer.disconnect().await;
        let why = "set a Master API client ID in TWS under Global Configuration > API > Settings";
        return Ok([TO_MASTER, TO_OTHER, STREAM]
            .map(|claim| Finding::not_observed(claim, why))
            .into());
    };
    let heard = hear(&run, &placer, master).await?;
    let other = hear(&run, &placer, OTHER).await?;
    placer.disconnect().await;
    let [to_master, to_other, stream] = judge(&heard, &other);
    Ok(vec![
        Finding::new(TO_MASTER, to_master, vec![heard.line()]),
        Finding::new(TO_OTHER, to_other, vec![other.line()]),
        Finding::new(STREAM, stream, vec![heard.line()]),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use Verdict::{Confirmed, NotObserved, Refuted};

    fn heard(filled: bool, unrouted: usize, streamed: usize) -> Heard {
        Heard {
            listener: 0,
            filled,
            unrouted,
            streamed,
        }
    }

    #[test]
    fn the_master_alone_receives_it_and_the_library_drops_it() {
        assert_eq!(
            judge(&heard(true, 1, 0), &heard(true, 0, 0)),
            [Confirmed; 3]
        );
    }

    #[test]
    fn what_refutes_each_claim() {
        assert_eq!(
            judge(&heard(true, 0, 0), &heard(true, 1, 0)),
            [Refuted, Refuted, NotObserved]
        );
        assert_eq!(
            judge(&heard(true, 0, 1), &heard(true, 0, 0)),
            [Confirmed, Confirmed, Refuted]
        );
    }

    #[test]
    fn an_unfilled_buy_shows_nothing() {
        assert_eq!(
            judge(&heard(false, 0, 0), &heard(false, 0, 0)),
            [NotObserved; 3]
        );
    }
}
