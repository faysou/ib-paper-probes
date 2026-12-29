use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ibapi::orders::ApiOnly;
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use super::Outcome;
use crate::net::{NetWatch, Operator};
use crate::notices::Notices;
use crate::orders::{self, far_limit, is_working, next_before, ListingItem};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 923;
const RESTORE_SIGNS: [i32; 5] = [1101, 1102, 2104, 2106, 2158];

pub const PROBE: Probe = Probe {
    name: "orders_listing_held_reply",
    question: "When are order lists requested during an outage answered, and do they show the orders as of the request or of the answer?",
    steps: &["rest an order and cut the network", "after the 1100 request open and completed orders", "restore, cancel the order at the first sign of the restore, and compare"],
    expected: "both lists are held and answered within 5 s of the restore, showing the orders as of the answer",
    places: "one AAPL BUY 1 LMT 1.00; cancelled",
    duration: "2 minutes plus the cut",
    needs: Need::NetworkCut,
    options: &[],
    clients: &[CLIENT],
};

#[derive(Clone, Debug, Default)]
struct Answer {
    first: Option<Instant>,
    end: Option<Instant>,
    /// `(order id, status)`.
    rows: Vec<(i32, String)>,
}

fn snapshot(answer: &Arc<Mutex<Answer>>) -> Answer {
    answer.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Reads a list reply for up to 40 minutes.
async fn collect<S, T>(run: &Run, name: &str, mut subscription: S, shared: &Mutex<Answer>)
where
    S: futures::Stream<Item = Result<SubscriptionItem<T>, Error>> + Unpin,
    T: ListingItem,
{
    let deadline = Instant::now() + Duration::from_secs(2400);
    loop {
        let item = next_before(&mut subscription, deadline).await;
        let mut answer = shared.lock().unwrap_or_else(|e| e.into_inner());
        match item {
            Some(Ok(item)) => {
                answer.first.get_or_insert_with(Instant::now);
                if let SubscriptionItem::Data(data) = item {
                    answer.rows.extend(data.row().map(|r| (r.order_id, r.status)));
                }
            }
            Some(Err(e)) => {
                run.line("list", format!("{name}: ended by {e}"));
                answer.end = Some(Instant::now());
                break;
            }
            None => {
                if Instant::now() < deadline {
                    answer.end = Some(Instant::now());
                }
                break;
            }
        }
    }
}

/// Sends the list request now and reads it in the background.
fn listen(run: &Run, client: Arc<Client>, completed: bool) -> Arc<Mutex<Answer>> {
    let answer = Arc::new(Mutex::new(Answer::default()));
    let shared = answer.clone();
    let run = run.clone();
    let name = if completed { "completed orders" } else { "open orders" };
    tokio::spawn(async move {
        run.line("list", format!("{name}: sent"));
        let failed = |e: Error| run.line("list", format!("{name}: request failed: {e}"));
        if completed {
            match client.completed_orders(ApiOnly::No).await {
                Ok(subscription) => collect(&run, name, subscription, &shared).await,
                Err(e) => failed(e),
            }
        } else {
            match client.open_orders().await {
                Ok(subscription) => collect(&run, name, subscription, &shared).await,
                Err(e) => failed(e),
            }
        }
    });
    answer
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    const OPEN: &str = "An open-orders request sent after the 1100 is answered within 5 s after the restore notice";
    const COMPLETED: &str = "So is a completed-orders request";
    const AS_OF_ANSWER: &str = "A held open-orders reply shows the orders as of the answer: an order cancelled before it is not listed as working";
    let notices = Notices::new();
    let (client, stream) = tws::connect_with_notices(&run, CLIENT).await?;
    let client = Arc::new(client);
    notices.record_with_link(&run, "client", stream, client.clone());
    let net = NetWatch::spawn(&run);
    let mut operator = Operator::for_outage(&run, &net);
    let (contract, order) = far_limit(true);
    let resting = client.next_order_id();
    orders::place(&run, &client, resting, &contract, &order, Duration::from_secs(5)).await?;

    let cut = operator.cut("Cut the network now (Wi-Fi off or uplink unplugged).").await;
    let lost = match cut {
        Some(cut) => operator.wait_loss(&notices, Some("client"), &[1100], cut, Duration::from_secs(300)).await,
        None => None,
    };
    let (Some(cut), Some(lost)) = (cut, lost) else {
        if let Some(cut) = cut {
            operator.restore("No 1100 yet. Restore the network now.", cut).await;
        }
        orders::cancel(&run, &client, resting, Duration::from_secs(5)).await?;
        client.disconnect().await;
        let why = if cut.is_none() { "the connectivity check saw no cut" } else { "no 1100 during the cut" };
        return Ok([OPEN, COMPLETED, AS_OF_ANSWER].map(|claim| Finding::not_observed(claim, why)).into());
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let open = listen(&run, client.clone(), false);
    let completed = listen(&run, client.clone(), true);

    let restore = operator.restore("Restore the network now.", cut).await.unwrap_or_else(Instant::now);
    let sign = notices.wait_for(Some("client"), &RESTORE_SIGNS, restore, operator.notice_limit(Duration::from_secs(1800))).await;
    let early = if snapshot(&open).end.is_none() && sign.is_some() {
        Some(orders::cancel(&run, &client, resting, Duration::from_secs(5)).await?)
    } else {
        None
    };
    let restored = notices.wait_for(Some("client"), &[1101, 1102], restore, operator.notice_limit(Duration::from_secs(1800))).await;
    let deadline = Instant::now() + operator.notice_limit(Duration::from_secs(300));
    while (snapshot(&open).end.is_none() || snapshot(&completed).end.is_none()) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let cancel = match early {
        Some(replies) => replies,
        None => orders::cancel(&run, &client, resting, Duration::from_secs(5)).await?,
    };

    let (open, completed) = (snapshot(&open), snapshot(&completed));
    let restored_at = restored.as_ref().map(|r| r.at);
    let mut findings = Vec::new();
    for (claim, answer) in [(OPEN, &open), (COMPLETED, &completed)] {
        let at = answer.first.or(answer.end);
        let prompt = at.zip(restored_at).is_some_and(|(at, r)| at >= r && at - r <= Duration::from_secs(5));
        let during = at.zip(restored_at).is_some_and(|(at, r)| at < r);
        findings.push(Finding::new(
            claim,
            Verdict::judge(prompt, during),
            vec![
                format!("1100: {}", lost.describe(&run)),
                format!("restore: {}", restored.as_ref().map_or("none".into(), |r| r.describe(&run))),
                format!("first item {:?}, end {:?}, {} rows", answer.first.map(|a| run.clock(a)), answer.end.map(|a| run.clock(a)), answer.rows.len()),
            ],
        ));
    }
    let cancelled_at = cancel.iter().find(|r| r.status.as_deref() == Some("Cancelled")).map(|r| r.at);
    let answered_at = open.first.or(open.end);
    let listed_working = open.rows.iter().any(|(id, status)| *id == resting && is_working(status));
    let cancelled_first = cancelled_at.zip(answered_at).is_some_and(|(c, a)| c < a);
    findings.push(Finding::new(
        AS_OF_ANSWER,
        Verdict::judge(cancelled_first && !listed_working, cancelled_first && listed_working),
        vec![
            format!("Cancelled at {:?}, list answered at {:?}", cancelled_at.map(|a| run.clock(a)), answered_at.map(|a| run.clock(a))),
            format!("order {resting} listed as working: {listed_working}"),
        ],
    ));
    client.disconnect().await;
    Ok(findings)
}
