use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::{Stream, StreamExt};
use ibapi::market_data::historical::{BarSize, Duration as HistoricalDuration, WhatToShow};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::Error;

use super::Outcome;
use crate::instruments::eurusd;
use crate::link;
use crate::net::{NetWatch, Operator};
use crate::notices::Notices;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 919;

pub const PROBE: Probe = Probe {
    name: "link_long_outage",
    question: "How does a long internet outage end: 1102 (data kept) or 1101 (data lost), and do open streams resume?",
    steps: &["open EUR.USD quotes and keep-up-to-date 1-minute bars", "cut the network for 12 minutes or more", "restore, watch both streams for 60 s, cancel them"],
    expected: "1102, both streams resume on their old ids, and the API socket stays up",
    places: NOTHING,
    duration: "2 minutes plus the cut",
    needs: Need::NetworkCut,
    options: &[("--minutes <m>", "cut length named in the prompt (default 12)")],
    clients: &[CLIENT],
};

/// Arrival times of each stream's data items.
type Arrivals = Arc<Mutex<Vec<Instant>>>;

fn times(arrivals: &Arrivals) -> Vec<Instant> {
    arrivals.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Records a stream's arrivals on a clone and returns the subscription, to cancel it later.
fn record<S, T>(run: &Run, name: &'static str, subscription: Result<S, Error>, arrivals: Arrivals) -> Result<S, Error>
where
    S: Stream<Item = Result<SubscriptionItem<T>, Error>> + Clone + Unpin + Send + 'static,
    T: Send + 'static,
{
    let subscription = subscription?;
    let mut reader = subscription.clone();
    let run = run.clone();
    tokio::spawn(async move {
        while let Some(item) = reader.next().await {
            match item {
                Ok(SubscriptionItem::Data(_)) => arrivals.lock().unwrap_or_else(|e| e.into_inner()).push(Instant::now()),
                Ok(SubscriptionItem::Notice(n)) => run.line(name, format!("notice {}", crate::notices::describe(&n))),
                Ok(SubscriptionItem::Gap(gap)) => run.line(name, format!("gap {gap:?}")),
                Err(e) => {
                    run.line(name, format!("ended: {e}"));
                    break;
                }
            }
        }
    });
    Ok(subscription)
}

pub async fn run(run: Run, args: Args) -> Outcome {
    const KIND: &str = "A long outage ends in 1102, data kept";
    const RESUME: &str = "Streams opened before the outage resume on their old ids within 60 s of the restore";
    const SOCKET: &str = "The API socket to TWS stays up through the outage";
    run.capture_library_log(log::LevelFilter::Info, &["no recipient for"]);
    let notices = Notices::new();
    let (client, stream) = tws::connect_with_notices(&run, CLIENT).await?;
    let client = Arc::new(client);
    notices.record_with_link(&run, "client", stream, client.clone());
    let net = NetWatch::spawn(&run);
    let mut operator = Operator::for_outage(&run, &net);
    let eur = eurusd();
    let (quotes, bars) = (Arrivals::default(), Arrivals::default());
    let quote_stream = record(&run, "quotes", client.market_data(&eur).subscribe().await, quotes.clone())?;
    let bar_request = client.historical_data(&eur, BarSize::Min).duration(HistoricalDuration::seconds(1800)).what_to_show(WhatToShow::MidPoint).subscribe_with_updates();
    let bar_stream = record(&run, "bars", bar_request.await, bars.clone())?;
    tokio::time::sleep(Duration::from_secs(20)).await;

    let minutes: u64 = args.value("--minutes", 12);
    let Some(cut) = operator.cut(&format!("Cut the network now and keep it down for {minutes} minutes or longer.")).await else {
        quote_stream.cancel().await;
        bar_stream.cancel().await;
        client.disconnect().await;
        return Ok([KIND, RESUME, SOCKET].map(|claim| Finding::not_observed(claim, "the connectivity check saw no cut")).into());
    };
    let restore = operator.restore("Restore the network now (press Enter once it is back).", cut).await.unwrap_or_else(Instant::now);
    let restored = notices.wait_for(Some("client"), &[1101, 1102], restore, operator.notice_limit(Duration::from_secs(1800))).await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    let cancel_from = Instant::now();
    quote_stream.cancel().await;
    bar_stream.cancel().await;
    tokio::time::sleep(Duration::from_secs(10)).await;

    let outage = format!("cut {} to restore {} ({:.1} min)", run.clock(cut), run.clock(restore), restore.saturating_duration_since(cut).as_secs_f64() / 60.0);
    let link: Vec<String> = notices.find(Some("client"), &[1100, 1101, 1102], cut).iter().map(|r| r.describe(&run)).collect();
    let code = restored.as_ref().map(|r| r.code);
    let mut findings = vec![Finding::new(KIND, Verdict::judge(code == Some(1102), code == Some(1101)), [outage].into_iter().chain(link).collect())];
    let resumed = |arrivals: &Arrivals| restored.as_ref().and_then(|r| times(arrivals).into_iter().find(|at| *at >= r.at && *at <= r.at + Duration::from_secs(60)));
    let flowed = |arrivals: &Arrivals| times(arrivals).iter().any(|at| *at < cut);
    let (quote_resumed, bar_resumed) = (resumed(&quotes), resumed(&bars));
    let orphans = run.library_lines().into_iter().filter(|(at, t)| *at >= cancel_from && t.contains("no recipient")).count();
    let live = flowed(&quotes) && flowed(&bars) && restored.is_some();
    findings.push(Finding::new(
        RESUME,
        Verdict::judge(live && quote_resumed.is_some() && bar_resumed.is_some(), live && (quote_resumed.is_none() || bar_resumed.is_none())),
        vec![
            format!("quotes resumed at {:?}, bars at {:?}", quote_resumed.map(|at| run.clock(at)), bar_resumed.map(|at| run.clock(at))),
            format!("replies to the cancels that found no subscription: {orphans}"),
        ],
    ));
    let end = client.link_state();
    findings.push(Finding::new(SOCKET, Verdict::judge(restored.is_some() && end.session == 0, end.session > 0), vec![format!("link state at the end: {}", link::describe(&end))]));
    client.disconnect().await;
    Ok(findings)
}
