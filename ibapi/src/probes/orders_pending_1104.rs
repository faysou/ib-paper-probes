use std::sync::Arc;
use std::time::{Duration, Instant};

use ibapi::{Client, Error};

use super::Outcome;
use crate::net::{NetWatch, Operator};
use crate::notices::Notices;
use crate::orders::{self, far_limit, is_working};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::updates::Updates;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 922;

pub const PROBE: Probe = Probe {
    name: "orders_pending_1104",
    question: "What becomes of orders sent while TWS has lost its link to IB, and how does its 1104 pending list change?",
    steps: &["cut the network", "place orders 5 s after the cut, 1 s after the 1100 and 30 s after it", "restore, wait 120 s, cancel each"],
    expected: "a 1104 list only grows; an order it names is never created, and its cancel says it is not found",
    places: "three AAPL BUY 1 LMT 1.00; all cancelled",
    duration: "4 minutes plus the cut",
    needs: Need::NetworkCut,
    options: &[],
    clients: &[CLIENT],
};

async fn place(run: &Run, client: &Client) -> Result<i32, Error> {
    let (contract, order) = far_limit(true);
    let id = client.next_order_id();
    run.line("order", format!("place order {id}"));
    client.submit_order(id, &contract, &order).await?;
    Ok(id)
}

/// The order ids a 1104 text lists after its last colon.
fn named_ids(message: &str) -> Vec<i32> {
    message.rsplit(':').next().unwrap_or_default().split(',').filter_map(|s| s.trim().trim_end_matches('.').parse().ok()).collect()
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    const GROWS: &str = "A later 1104 never drops an order id an earlier one named";
    const NONE_AFTER: &str = "TWS sends no 1104 after the restore";
    const NOT_CREATED: &str = "No order named in a 1104 is created later";
    let notices = Notices::new();
    let (client, stream) = tws::connect_with_notices(&run, CLIENT).await?;
    let client = Arc::new(client);
    notices.record_with_link(&run, "client", stream, client.clone());
    let updates = Updates::watch(&run, &client, "client").await?;
    let net = NetWatch::spawn(&run);
    let mut operator = Operator::for_outage(&run, &net);
    let start = Instant::now();

    let Some(cut) = operator.cut("Cut the network now (Wi-Fi off or uplink unplugged).").await else {
        client.disconnect().await;
        return Ok([GROWS, NONE_AFTER, NOT_CREATED].map(|claim| Finding::not_observed(claim, "the connectivity check saw no cut; no order was placed")).into());
    };
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut placed = vec![place(&run, &client).await?];
    let lost = operator.wait_loss(&notices, None, &[1100], cut, Duration::from_secs(300)).await;
    if let Some(lost) = &lost {
        tokio::time::sleep(Duration::from_secs(1).saturating_sub(lost.at.elapsed())).await;
        placed.push(place(&run, &client).await?);
        tokio::time::sleep(Duration::from_secs(29)).await;
        placed.push(place(&run, &client).await?);
    }
    let restore = operator.restore("Restore the network now.", cut).await.unwrap_or_else(Instant::now);
    let restored = notices.wait_for(None, &[1101, 1102], restore, operator.notice_limit(Duration::from_secs(1800))).await;
    tokio::time::sleep(Duration::from_secs(120)).await;
    let mut exit = Vec::new();
    for id in &placed {
        let replies = orders::cancel(&run, &client, *id, Duration::from_secs(5)).await?;
        exit.push(format!("cancel of {id}: {:?}; on the update stream {:?}", orders::sequence(&replies), updates.sequence(*id, start)));
    }

    let lists: Vec<(Instant, Vec<i32>, String)> = notices.find(None, &[1104], cut).into_iter().map(|r| (r.at, named_ids(&r.message), r.describe(&run))).collect();
    let shrinks = lists.windows(2).any(|w| w[0].1.iter().any(|id| !w[1].1.contains(id)));
    let after_restore: Vec<String> = lists.iter().filter(|(at, ..)| restored.as_ref().is_some_and(|r| *at > r.at)).map(|(.., d)| d.clone()).collect();
    let named: Vec<i32> = lists.iter().flat_map(|(_, ids, _)| ids.clone()).collect();
    let created: Vec<i32> = named.iter().copied().filter(|id| updates.sequence(*id, start).iter().any(|s| is_working(s))).collect();
    let mut evidence = vec![
        format!("1100: {}", lost.as_ref().map_or("none within 5 minutes".into(), |r| r.describe(&run))),
        format!("restore: {}", restored.as_ref().map_or("none".into(), |r| r.describe(&run))),
        format!("orders placed {placed:?}"),
    ];
    evidence.extend(lists.iter().map(|(_, ids, d)| format!("1104 {ids:?}: {d}")));
    let mut findings = vec![
        Finding::new(GROWS, Verdict::judge(lists.len() >= 2 && !shrinks, shrinks), evidence),
        Finding::new(NONE_AFTER, Verdict::judge(restored.is_some() && !lists.is_empty() && after_restore.is_empty(), !after_restore.is_empty()), after_restore),
    ];
    findings.push(Finding::new(NOT_CREATED, Verdict::judge(!named.is_empty() && created.is_empty(), !created.is_empty()), exit));
    client.disconnect().await;
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_named_by_a_pending_notice() {
        assert_eq!(named_ids("Pending to create orders: 7, 9, 11."), [7, 9, 11]);
        assert_eq!(named_ids("no list"), Vec::<i32>::new());
    }
}
