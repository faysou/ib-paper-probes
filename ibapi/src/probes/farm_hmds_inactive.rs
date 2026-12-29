use std::sync::Arc;
use std::time::{Duration, Instant};

use ibapi::market_data::historical::{BarSize, Duration as HistoricalDuration, WhatToShow};
use ibapi::market_data::TradingHours;
use ibapi::Client;

use super::Outcome;
use crate::instruments::{aapl, eurusd};
use crate::link;
use crate::net::{self, NetWatch, Operator};
use crate::notices::{Notices, Record};
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 917;
const HMDS_BROKEN: i32 = 2105;
const HMDS_OK: i32 = 2106;
const HMDS_INACTIVE: i32 = 2107;

pub const PROBE: Probe = Probe {
    name: "farm_hmds_inactive",
    question: "Does an idle or restored historical-data (HMDS) farm report 2107, inactive?",
    steps: &[
        "request EUR.USD bars and an AAPL head timestamp so that HMDS farms are in use",
        "idle 40 minutes and watch for 2107",
        "with --cut: cut the network instead, and compare the farm notices with link_state().farms",
    ],
    expected: "no 2107 during 40 idle minutes; after a cut each broken farm reports 2106 again",
    places: NOTHING,
    duration: "40 minutes; with --cut about 5 minutes plus the cut. Other historical requests on this TWS keep a farm in use",
    needs: Need::Nothing,
    options: &[
        ("--minutes <m>", "idle minutes (default 40)"),
        ("--cut", "cut the network instead of idling; needs a network cut"),
        ("--after-restore <s>", "with --cut: seconds to watch after the restore (default 180)"),
    ],
    clients: &[CLIENT],
};

/// One EUR.USD historical request (cashhmds) and one AAPL head timestamp (ushmds).
async fn use_hmds(run: &Run, client: &Client, label: &str) {
    let eur = eurusd();
    let bars = client.historical_data(&eur, BarSize::Hour).duration(HistoricalDuration::days(1)).what_to_show(WhatToShow::MidPoint).fetch();
    let bars = tokio::time::timeout(Duration::from_secs(60), bars).await;
    let answer = match bars {
        Ok(Ok(data)) => format!("{} bars", data.bars.len()),
        Ok(Err(e)) => e.to_string(),
        Err(_) => "no answer in 60 s".into(),
    };
    run.line("hmds", format!("{label}: EUR.USD 1-hour bars: {answer}"));
    let head = tokio::time::timeout(Duration::from_secs(60), client.head_timestamp(&aapl(), WhatToShow::Trades, TradingHours::Regular)).await;
    run.line("hmds", format!("{label}: AAPL head timestamp: {head:?}"));
}

/// The farm name at the end of a farm notice.
fn farm(message: &str) -> String {
    message.rsplit([':', '.']).next().unwrap_or_default().trim().to_string()
}

pub async fn run(run: Run, args: Args) -> Outcome {
    let notices = Notices::new();
    let (client, stream) = tws::connect_with_notices(&run, CLIENT).await?;
    let client = Arc::new(client);
    let cut = args.has("--cut");
    if cut {
        notices.record_with_link(&run, "client", stream, client.clone());
    } else {
        notices.record(&run, "client", stream);
    }
    let started = Instant::now();
    use_hmds(&run, &client, "start").await;
    let findings = if cut {
        after_cut(&run, &client, &notices, Duration::from_secs(args.value("--after-restore", 180))).await
    } else {
        idle(&run, &client, &notices, started, args.value("--minutes", 40)).await
    };
    client.disconnect().await;
    Ok(findings)
}

async fn idle(run: &Run, client: &Client, notices: &Notices, started: Instant, minutes: u64) -> Vec<Finding> {
    run.line("step", format!("idling {minutes} minutes, watching for {HMDS_INACTIVE}"));
    let inactive = notices.wait_for(None, &[HMDS_INACTIVE], started, Duration::from_secs(minutes * 60)).await;
    let mut evidence: Vec<String> = notices.all().iter().filter(|r| r.message.contains("hmds")).map(|r| r.describe(run)).collect();
    if let Some(r) = &inactive {
        evidence.push(format!("2107 after {:.0} s: {}", r.at.saturating_duration_since(started).as_secs_f64(), r.describe(run)));
    }
    evidence.push(format!("link state at the end: {}", link::describe(&client.link_state())));
    let seen = notices.all().iter().any(|r| r.message.contains("hmds"));
    vec![Finding::new(
        format!("No HMDS farm reports 2107 during {minutes} idle minutes after a historical request"),
        Verdict::judge(seen && inactive.is_none(), inactive.is_some()),
        evidence,
    )]
}

async fn after_cut(run: &Run, client: &Client, notices: &Notices, after_restore: Duration) -> Vec<Finding> {
    const RECOVER: &str = "Every HMDS farm that reported broken (2105) reports 2106 after the restore";
    const STATE: &str = "link_state().farms holds each farm's last notice status";
    let net = NetWatch::spawn(run);
    let mut operator = Operator::for_outage(run, &net);
    let Some(cut) = operator.cut("Cut the network now (Wi-Fi off or uplink unplugged).").await else {
        return [RECOVER, STATE].map(|claim| Finding::not_observed(claim, "the connectivity check saw no cut")).into();
    };
    let broken = operator.wait_loss(notices, None, &[HMDS_BROKEN], cut, Duration::from_secs(300)).await;
    run.line("step", format!("HMDS broken: {}", broken.as_ref().map_or("none during the cut".into(), |r| r.describe(run))));
    if !net::unattended() {
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
    let restore = operator.restore("Restore the network now.", cut).await.unwrap_or_else(Instant::now);
    notices.wait_for(None, &[1101, 1102], restore, operator.notice_limit(Duration::from_secs(900))).await;
    tokio::time::sleep(after_restore).await;
    use_hmds(run, client, "after the restore").await;
    let end = client.link_state();
    let hmds: Vec<Record> = notices.all().into_iter().filter(|r| r.at >= cut && [HMDS_BROKEN, HMDS_OK, HMDS_INACTIVE].contains(&r.code)).collect();
    let down: Vec<String> = hmds.iter().filter(|r| r.code == HMDS_BROKEN).map(|r| farm(&r.message)).collect();
    let recovered = !down.is_empty() && down.iter().all(|name| hmds.iter().any(|r| r.code == HMDS_OK && &farm(&r.message) == name));
    let farm_notices: Vec<Record> = notices.all().into_iter().filter(|r| ibapi::notices::DataFarmKind::from_code(r.code).is_some()).collect();
    let differ: Vec<String> = end
        .farms
        .iter()
        .filter_map(|f| {
            let name = f.name.as_deref()?;
            let last = farm_notices.iter().rev().find(|r| farm(&r.message) == name)?;
            (ibapi::notices::ConnectivityStatus::from_code(last.code) != Some(f.status)).then(|| format!("{name}: link_state {:?}, last notice {}", f.status, last.code))
        })
        .collect();
    vec![
        Finding::new(RECOVER, Verdict::judge(recovered, !down.is_empty() && !recovered), hmds.iter().map(|r| r.describe(run)).collect()),
        Finding::new(
            STATE,
            Verdict::judge(broken.is_some() && !end.farms.is_empty() && differ.is_empty(), !differ.is_empty()),
            vec![format!("link state at the end: {}", link::describe(&end)), format!("farms that differ from their last notice: {differ:?}")],
        ),
    ]
}
