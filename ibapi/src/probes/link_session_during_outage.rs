use std::sync::Arc;
use std::time::{Duration, Instant};

use ibapi::notices::TwsLink;

use super::Outcome;
use crate::link;
use crate::net::{NetWatch, Operator};
use crate::notices::Notices;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const FIRST: i32 = 920;
const SECOND: i32 = 921;
const LINK: [i32; 3] = [1100, 1101, 1102];

pub const PROBE: Probe = Probe {
    name: "link_session_during_outage",
    question: "Which link notices does a client receive when it connects while TWS has lost its link to IB?",
    steps: &["connect client A, then cut the network", "after A's 1100 connect client B and record 60 s", "restore and compare what A and B get and their link_state()"],
    expected: "B receives 1100 during its handshake or right after, the same restore notice as A, and its link_state() goes Lost then Up",
    places: NOTHING,
    duration: "3 minutes plus the cut",
    needs: Need::NetworkCut,
    options: &[],
    clients: &[FIRST, SECOND],
};

pub async fn run(run: Run, _args: Args) -> Outcome {
    const RECEIVES: &str = "A client that connects during an outage receives 1100 within 60 s";
    const RESTORE: &str = "At the restore it gets the same restore notice as a client connected before the outage";
    const STATE: &str = "Its link_state() reads Lost after the 1100 and Up with epoch 1 after the restore notice";
    let unreached = |why: &str| [RECEIVES, RESTORE, STATE].map(|claim| Finding::not_observed(claim, why)).into();
    let notices = Notices::new();
    let (a, stream) = tws::connect_with_notices(&run, FIRST).await?;
    let a = Arc::new(a);
    notices.record_with_link(&run, "A", stream, a.clone());
    let net = NetWatch::spawn(&run);
    let mut operator = Operator::for_outage(&run, &net);
    let Some(cut) = operator.cut("Cut the network now (Wi-Fi off or uplink unplugged).").await else {
        a.disconnect().await;
        return Ok(unreached("the connectivity check saw no cut"));
    };
    let Some(lost) = operator.wait_loss(&notices, Some("A"), &[1100], cut, Duration::from_secs(300)).await else {
        operator.restore("No 1100 on client A yet. Restore the network now.", cut).await;
        a.disconnect().await;
        return Ok(unreached("client A got no 1100 during the cut"));
    };
    let connecting = Instant::now();
    let (b, stream) = tws::connect_with_notices(&run, SECOND).await?;
    let b = Arc::new(b);
    link::log(&run, "B", &b);
    notices.record_with_link(&run, "B", stream, b.clone());
    tokio::time::sleep(Duration::from_secs(60)).await;
    let during = b.link_state();
    let first_loss = notices.find(Some("B"), &[1100], connecting).into_iter().next();
    let mut evidence = vec![format!("A: {}", lost.describe(&run))];
    evidence.extend(notices.all().iter().filter(|r| r.client == "B").map(|r| format!("B {}", r.describe(&run))));
    let mut findings = vec![Finding::new(RECEIVES, Verdict::judge(first_loss.is_some(), first_loss.is_none()), evidence)];

    let restore = operator.restore("Restore the network now.", cut).await.unwrap_or_else(Instant::now);
    let a_restore = notices.wait_for(Some("A"), &[1101, 1102], restore, operator.notice_limit(Duration::from_secs(900))).await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    let b_restore = notices.find(Some("B"), &[1101, 1102], restore).into_iter().next();
    let same = a_restore.as_ref().zip(b_restore.as_ref()).is_some_and(|(a, b)| a.code == b.code);
    findings.push(Finding::new(
        RESTORE,
        Verdict::judge(same, a_restore.is_some() && !same),
        vec![
            format!("A: {}", a_restore.as_ref().map_or("none".into(), |r| r.describe(&run))),
            format!("B: {}", b_restore.as_ref().map_or("none".into(), |r| r.describe(&run))),
        ],
    ));
    let after = b.link_state();
    let was_lost = matches!(during.tws, TwsLink::Lost { .. });
    let is_up = after.tws == TwsLink::Up && after.epoch >= 1;
    let codes: Vec<i32> = notices.find(Some("B"), &LINK, connecting).iter().map(|r| r.code).collect();
    findings.push(Finding::new(
        STATE,
        Verdict::judge(first_loss.is_some() && was_lost && b_restore.is_some() && is_up, (first_loss.is_some() && !was_lost) || (b_restore.is_some() && !is_up)),
        vec![format!("B's link codes in order: {codes:?}"), format!("B after 60 s: {}", link::describe(&during)), format!("B after the restore: {}", link::describe(&after))],
    ));
    b.disconnect().await;
    a.disconnect().await;
    Ok(findings)
}
