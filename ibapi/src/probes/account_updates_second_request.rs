use std::time::{Duration, Instant};

use ibapi::accounts::AccountUpdate;
use ibapi::subscriptions::SubscriptionItem;

use super::Outcome;
use crate::orders::next_before;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 900;

pub const PROBE: Probe = Probe {
    name: "account_updates_second_request",
    question: "What does a second account-updates subscription get while a first one is open on the same connection?",
    steps: &["subscribe account updates and read 8 s", "subscribe again on the same client and read both for 8 s"],
    expected: "TWS sends no second dump; the library serves the second subscription from what it recorded, with its own End",
    places: NOTHING,
    duration: "20 s",
    needs: Need::Nothing,
    options: &[],
    clients: &[CLIENT],
};

#[derive(Default)]
struct Counts {
    values: usize,
    portfolio: usize,
    ends: usize,
}

async fn drain<S>(run: &Run, label: &str, stream: &mut S, wait: Duration) -> Counts
where
    S: futures::Stream<Item = Result<SubscriptionItem<AccountUpdate>, ibapi::Error>> + Unpin,
{
    let deadline = Instant::now() + wait;
    let mut counts = Counts::default();
    while let Some(item) = next_before(stream, deadline).await {
        match item {
            Ok(SubscriptionItem::Data(AccountUpdate::AccountValue(_))) => counts.values += 1,
            Ok(SubscriptionItem::Data(AccountUpdate::PortfolioValue(_))) => counts.portfolio += 1,
            Ok(SubscriptionItem::Data(AccountUpdate::End)) => counts.ends += 1,
            Ok(SubscriptionItem::Data(AccountUpdate::UpdateTime(_))) => {}
            Ok(SubscriptionItem::Notice(n)) => run.line(label, format!("notice {}", crate::notices::describe(&n))),
            Ok(SubscriptionItem::Gap(gap)) => run.line(label, format!("gap {gap:?}")),
            Err(e) => run.line(label, format!("error {e}")),
        }
    }
    run.line(label, format!("values {} portfolio rows {} ends {}", counts.values, counts.portfolio, counts.ends));
    counts
}

pub async fn run(run: Run, _args: Args) -> Outcome {
    let client = tws::connect(&run, CLIENT).await?;
    let mut first = client.account_updates(run.account()).await?;
    let initial = drain(&run, "first", &mut first, Duration::from_secs(8)).await;
    let mut second = client.account_updates(run.account()).await?;
    let repeated = drain(&run, "second", &mut second, Duration::from_secs(5)).await;
    let after = drain(&run, "first after the second request", &mut first, Duration::from_secs(3)).await;
    drop(second);
    drop(first);
    client.disconnect().await;

    let counted = |c: &Counts| format!("{} values, {} portfolio rows, {} end markers", c.values, c.portfolio, c.ends);
    Ok(vec![
        Finding::new(
            "A second request draws no second dump: the first subscription sees no further end marker",
            Verdict::judge(initial.ends == 1 && after.ends == 0, after.ends > 0),
            vec![format!("first subscription: {}", counted(&initial)), format!("first subscription after the second request: {}", counted(&after))],
        ),
        Finding::new(
            "The second subscription still gets the current values and an end marker",
            Verdict::judge(repeated.values > 0 && repeated.ends == 1, initial.ends == 1 && (repeated.values == 0 || repeated.ends == 0)),
            vec![format!("second subscription: {}", counted(&repeated))],
        ),
    ])
}
