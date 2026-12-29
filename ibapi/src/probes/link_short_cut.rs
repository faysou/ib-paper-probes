use std::sync::Arc;
use std::time::Duration;

use super::Outcome;
use crate::link;
use crate::net::{self, NetWatch, Operator};
use crate::notices::Notices;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const CLIENT: i32 = 918;

pub const PROBE: Probe = Probe {
    name: "link_short_cut",
    question: "Does a cut shorter than TWS's loss detection bring a 1102 with no 1100 before it?",
    steps: &["cut the network for 5 s, restore, record 90 s", "cut it for 10 s, restore, record 90 s"],
    expected: "a short cut may draw no link notice at all, or a restore notice without a 1100",
    places: NOTHING,
    duration: "4 minutes",
    needs: Need::NetworkCut,
    options: &[("--cuts <s,s>", "cut lengths in seconds (default 5,10)"), ("--record <s>", "seconds to record after each restore (default 90)")],
    clients: &[CLIENT],
};

pub async fn run(run: Run, args: Args) -> Outcome {
    let cuts: Vec<u64> = args.value("--cuts", "5,10".to_string()).split(',').filter_map(|s| s.parse().ok()).collect();
    let record = Duration::from_secs(args.value("--record", 90));
    let notices = Notices::new();
    let (client, stream) = tws::connect_with_notices(&run, CLIENT).await?;
    let client = Arc::new(client);
    notices.record_with_link(&run, "client", stream, client.clone());
    let net = NetWatch::spawn(&run);
    let mut operator = Operator::for_outage(&run, &net);
    tokio::time::sleep(Duration::from_secs(10)).await;
    let mut findings = Vec::new();

    for secs in cuts {
        let claim = format!("A {secs} s cut brings a 1102 or 1101 with no 1100 before it");
        let Some(cut) = operator.cut(&format!("Cut the network now for about {secs} s (Wi-Fi off).")).await else {
            findings.push(Finding::not_observed(claim, "the connectivity check saw no cut"));
            break;
        };
        if !net::unattended() {
            tokio::time::sleep(Duration::from_secs(secs)).await;
        }
        let Some(restore) = operator.restore("Restore the network now.", cut).await else {
            findings.push(Finding::not_observed(claim, "the connectivity check did not see the network back"));
            break;
        };
        run.line("step", format!("cut held {:.1} s; recording {} s", restore.saturating_duration_since(cut).as_secs_f64(), record.as_secs()));
        tokio::time::sleep(record).await;
        let window: Vec<_> = notices.all().into_iter().filter(|r| r.at >= cut).collect();
        let codes: Vec<i32> = window.iter().filter(|r| [1100, 1101, 1102].contains(&r.code)).map(|r| r.code).collect();
        let restored = codes.iter().position(|c| *c == 1101 || *c == 1102);
        let lost_first = restored.is_some_and(|i| codes[..i].contains(&1100));
        let mut evidence = vec![format!("link codes in order: {codes:?}"), format!("link state at the end: {}", link::describe(&client.link_state()))];
        evidence.extend(window.iter().map(|r| r.describe(&run)));
        findings.push(Finding::new(claim, Verdict::judge(restored.is_some() && !lost_first, lost_first), evidence));
    }
    client.disconnect().await;
    Ok(findings)
}
