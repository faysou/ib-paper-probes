use std::time::{Duration, Instant};

use ibapi::orders::{Action, Order};
use ibapi::{Client, Error};

use super::Outcome;
use crate::instruments::aapl;
use crate::orders::{self, is_working, limit, Listing};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 904;
const WAIT: Duration = Duration::from_secs(5);

pub const PROBE: Probe = Probe {
    name: "orders_held_linked",
    question: "How does a held parent with held children behave, and does a bracket entry still go live when TWS refuses its stop?",
    steps: &[
        "place a held parent and two held children, the last with transmit true",
        "place a held parent and held child and cancel the parent",
        "place them again and resend the parent with transmit true",
        "place a bracket whose stop names an algo strategy TWS does not know",
    ],
    expected: "the last child releases the chain; cancelling a held parent leaves its held child; resending the parent releases both; with a refused stop the entry still works without it",
    places: "AAPL linked orders that cannot fill (BUY 1 LMT 1.00 with SELL LMT 1000 and SELL STP 0.50); all cancelled",
    duration: "1 minute",
    needs: Need::Nothing,
    options: &[],
    clients: &[CLIENT],
};

/// Sends one order of a chain without waiting for a reply.
async fn send(run: &Run, client: &Client, id: i32, mut order: Order, parent: i32, transmit: bool) -> Result<(), Error> {
    order.parent_id = parent;
    order.transmit = transmit;
    run.line("order", format!("place order {id}: {:?} {} lmt={:?} aux={:?} parent={parent} transmit={transmit} algo={:?}", order.action, order.total_quantity, order.limit_price, order.aux_price, order.algo_strategy));
    client.submit_order(id, &aapl(), &order).await
}

fn entry() -> Order {
    limit(Action::Buy, 1.0, 1.0)
}

fn target() -> Order {
    limit(Action::Sell, 1.0, 1000.0)
}

fn stop() -> Order {
    let mut order = limit(Action::Sell, 1.0, 0.0);
    order.order_type = Some(ibapi::orders::OrderType::Stop);
    order.limit_price = None;
    order.aux_price = Some(0.5);
    order
}

/// The statuses of each id in the open-order list, or `absent`.
async fn listed(run: &Run, client: &Client, ids: &[i32]) -> Result<Vec<String>, Error> {
    let rows = orders::list(run, client, Listing::Open, Duration::from_secs(15)).await.map_err(ibapi::Error::InvalidArgument)?;
    Ok(ids.iter().map(|id| rows.iter().find(|r| r.order_id == *id).map_or("absent".into(), |r| r.status.clone())).collect())
}

/// Cancels every id in order and returns what each drew.
async fn cancel_all(run: &Run, client: &Client, ids: &[i32]) -> Result<Vec<Vec<String>>, Error> {
    let mut drawn = Vec::new();
    for id in ids {
        drawn.push(orders::sequence(&orders::cancel(run, client, *id, Duration::from_secs(4)).await?));
    }
    Ok(drawn)
}

fn next_ids<const N: usize>(client: &Client) -> [i32; N] {
    std::array::from_fn(|_| client.next_order_id())
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    let client = tws::connect(&run, CLIENT).await?;
    let updates = Updates::watch(&run, &client, "client").await?;
    let mut findings = Vec::new();

    let [parent, first, last] = next_ids(&client);
    send(&run, &client, parent, entry(), 0, false).await?;
    send(&run, &client, first, target(), parent, false).await?;
    send(&run, &client, last, stop(), parent, true).await?;
    tokio::time::sleep(WAIT).await;
    let states = listed(&run, &client, &[parent, first, last]).await?;
    findings.push(Finding::new(
        "Transmitting the last child releases the held parent and the held child before it",
        Verdict::judge(states.iter().all(|s| is_working(s)), !states.iter().all(|s| is_working(s))),
        vec![format!("parent {parent}, children {first} and {last} listed: {states:?}")],
    ));
    cancel_all(&run, &client, &[parent]).await?;
    tokio::time::sleep(WAIT).await;

    let [parent, child] = next_ids(&client);
    send(&run, &client, parent, entry(), 0, false).await?;
    send(&run, &client, child, target(), parent, false).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let drawn = cancel_all(&run, &client, &[parent, child]).await?;
    let survived = drawn[1].iter().any(|c| c == "202");
    findings.push(Finding::new(
        "Cancelling a held parent leaves its held child, which its own cancel then discards (202)",
        Verdict::judge(survived, drawn[1].iter().any(|c| c == "10147" || c == "10148")),
        vec![format!("cancel of parent {parent}: {:?}", drawn[0]), format!("cancel of child {child}: {:?}", drawn[1])],
    ));

    let [parent, child] = next_ids(&client);
    send(&run, &client, parent, entry(), 0, false).await?;
    send(&run, &client, child, target(), parent, false).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    send(&run, &client, parent, entry(), 0, true).await?;
    tokio::time::sleep(WAIT).await;
    let states = listed(&run, &client, &[parent, child]).await?;
    findings.push(Finding::new(
        "Resending a held parent with transmit true releases it and its held child",
        Verdict::judge(states.iter().all(|s| is_working(s)), !states.iter().all(|s| is_working(s))),
        vec![format!("parent {parent} and child {child} listed: {states:?}")],
    ));
    cancel_all(&run, &client, &[parent, child]).await?;
    tokio::time::sleep(WAIT).await;

    let [parent, loss, profit] = next_ids(&client);
    let from = Instant::now();
    let mut refused = stop();
    refused.algo_strategy = "NoSuchAlgo".into();
    send(&run, &client, parent, entry(), 0, false).await?;
    send(&run, &client, loss, refused, parent, false).await?;
    send(&run, &client, profit, target(), parent, true).await?;
    tokio::time::sleep(Duration::from_secs(20)).await;
    let states = listed(&run, &client, &[parent, loss, profit]).await?;
    let codes = updates.codes(loss, from);
    let stop_refused = !codes.is_empty() && states[1] == "absent";
    findings.push(Finding::new(
        "When TWS refuses a bracket's stop, the entry still goes live without it",
        Verdict::judge(stop_refused && is_working(&states[0]), stop_refused && !is_working(&states[0])),
        vec![
            format!("stop {loss} drew codes {codes:?}"),
            format!("20 s later: entry {parent} {}, stop {loss} {}, take profit {profit} {}", states[0], states[1], states[2]),
        ],
    ));
    let drawn = cancel_all(&run, &client, &[parent, loss, profit]).await?;
    run.line("step", format!("cancels of the bracket: {drawn:?}"));
    client.disconnect().await;
    Ok(findings)
}
