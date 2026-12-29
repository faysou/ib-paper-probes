use std::time::{Duration, Instant};

use ibapi::{Client, Error};

use super::Outcome;
use crate::orders::{self, far_limit, Listing, Row};
use crate::probe::{Args, Need, Probe};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const A: i32 = 906;
const B: i32 = 907;
const LIMIT: Duration = Duration::from_secs(15);

pub const PROBE: Probe = Probe {
    name: "orders_listings",
    question: "What do the order lists show after a cancel, and do overlapping list requests each get their own reply?",
    steps: &[
        "place two orders from one client and one from another",
        "request the own-client list twice back to back, then own and all-clients back to back",
        "cancel one order and poll the open, all-clients and completed lists for 5 s",
    ],
    expected: "each request gets its own full reply; a cancelled order leaves both open lists and appears in the completed list as Cancelled",
    places: "three AAPL BUY 1 LMT 1.00; all cancelled",
    duration: "40 s",
    needs: Need::Nothing,
    options: &[],
    clients: &[A, B],
};

fn error(why: String) -> Error {
    Error::InvalidArgument(why)
}

async fn place(run: &Run, client: &Client) -> Result<i32, Error> {
    let (contract, order) = far_limit(true);
    let id = client.next_order_id();
    orders::place(run, client, id, &contract, &order, Duration::from_secs(3)).await?;
    Ok(id)
}

/// The order ids of `clients` in `rows`, as `<client>:<order>`, sorted.
fn ids(rows: &[Row], clients: &[i32]) -> Vec<String> {
    let mut ids: Vec<String> = rows.iter().filter(|r| clients.contains(&r.client_id)).map(|r| format!("{}:{}", r.client_id, r.order_id)).collect();
    ids.sort();
    ids
}

/// Two requests written back to back, read one after the other.
async fn pair(run: &Run, client: &Client, first: Listing, second: Listing) -> Result<(Vec<Row>, Vec<Row>), Error> {
    let request = async |listing: Listing| match listing {
        Listing::AllOpen => client.all_open_orders().await,
        _ => client.open_orders().await,
    };
    let one = request(first).await?;
    let two = request(second).await?;
    let one = orders::read_listing(run, &format!("first {first:?}"), one, LIMIT).await.map_err(error)?;
    let two = orders::read_listing(run, &format!("second {second:?}"), two, LIMIT).await.map_err(error)?;
    Ok((one, two))
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    let a = tws::connect(&run, A).await?;
    let b = tws::connect(&run, B).await?;
    let own = [place(&run, &a).await?, place(&run, &a).await?];
    let other = place(&run, &b).await?;
    let mine: Vec<String> = own.iter().map(|id| format!("{A}:{id}")).collect();
    let mut all = mine.clone();
    all.push(format!("{B}:{other}"));
    all.sort();

    let mut findings = Vec::new();
    let (one, two) = pair(&run, &a, Listing::Open, Listing::Open).await?;
    findings.push(Finding::new(
        "Two own-client list requests sent back to back each get the full list",
        Verdict::judge(ids(&one, &[A, B]) == mine && ids(&two, &[A, B]) == mine, ids(&one, &[A, B]) != mine || ids(&two, &[A, B]) != mine),
        vec![format!("first {:?}, second {:?}, expected {mine:?}", ids(&one, &[A, B]), ids(&two, &[A, B]))],
    ));
    let (one, two) = pair(&run, &a, Listing::Open, Listing::AllOpen).await?;
    let matches = ids(&one, &[A, B]) == mine && ids(&two, &[A, B]) == all;
    findings.push(Finding::new(
        "An own-client and an all-clients request sent back to back each get their own list",
        Verdict::judge(matches, !matches),
        vec![format!("own {:?} (expected {mine:?}), all clients {:?} (expected {all:?})", ids(&one, &[A, B]), ids(&two, &[A, B]))],
    ));

    let cancelled = own[0];
    let key = format!("{A}:{cancelled}");
    let perm = orders::find(&run, &a, Listing::Open, cancelled).await.map_err(error)?.map(|r| r.perm_id);
    let from = Instant::now();
    orders::cancel(&run, &a, cancelled, Duration::from_secs(1)).await?;
    let mut evidence = Vec::new();
    let mut left_open = true;
    let mut completed = None;
    for seconds in [1u64, 2, 5] {
        tokio::time::sleep((from + Duration::from_secs(seconds)).saturating_duration_since(Instant::now())).await;
        let open = orders::list(&run, &a, Listing::Open, LIMIT).await.map_err(error)?;
        let everyone = orders::list(&run, &b, Listing::AllOpen, LIMIT).await.map_err(error)?;
        let done = orders::list(&run, &a, Listing::Completed, LIMIT).await.map_err(error)?;
        let row = done.iter().find(|r| Some(r.perm_id) == perm);
        left_open &= ids(&open, &[A]).iter().chain(ids(&everyone, &[A]).iter()).all(|i| *i != key);
        completed = row.map(|r| r.status.clone()).or(completed);
        evidence.push(format!(
            "{seconds} s after the cancel: open list has it {}, all-clients list {}, completed list {:?}",
            ids(&open, &[A]).contains(&key),
            ids(&everyone, &[A]).contains(&key),
            row.map(|r| &r.status)
        ));
    }
    findings.push(Finding::new(
        "A cancelled order is absent from both open lists and listed as Cancelled among completed orders",
        Verdict::judge(left_open && completed.as_deref() == Some("Cancelled"), !left_open || completed.as_deref().is_none_or(|s| s != "Cancelled")),
        evidence,
    ));
    orders::cancel(&run, &a, own[1], Duration::from_secs(3)).await?;
    orders::cancel(&run, &b, other, Duration::from_secs(3)).await?;
    a.disconnect().await;
    b.disconnect().await;
    Ok(findings)
}
