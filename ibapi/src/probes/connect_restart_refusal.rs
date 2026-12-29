use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::Outcome;
use crate::link;
use crate::net::Operator;
use crate::notices::Notices;
use crate::probe::{Args, Need, Probe, NOTHING};
use crate::run::Run;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const HELD: i32 = 924;
const FRESH: i32 = 925;
const RETRYING: i32 = 926;
const LIMIT: Duration = Duration::from_secs(900);
const RETRY_BUDGET: Duration = Duration::from_secs(90);

pub const PROBE: Probe = Probe {
    name: "connect_restart_refusal",
    question: "How does TWS refuse new API connections across a restart, and does a client that retries get through?",
    steps: &[
        "connect one client with reconnect enabled, then restart TWS",
        "from the socket loss, try a new connection every second",
        "10 s after the loss, connect with connect_retry_for(90 s)",
    ],
    expected: "the port refuses, then notice 10141 for at most 15 s, then success; the retrying client connects within its budget",
    places: NOTHING,
    duration: "up to 15 minutes after the restart",
    needs: Need::TwsRestart,
    options: &[("--wait <s>", "seconds to wait for the restart to drop the socket (default 900)")],
    clients: &[HELD, FRESH, RETRYING],
};

pub async fn run(run: Run, args: Args) -> Outcome {
    const PHASE: &str = "The 10141 refusals last at most 15 s before a new connection succeeds";
    const RETRY: &str = "A client built with connect_retry_for(90 s) connects by itself";
    const STATE: &str = "After the restart the earlier client's link_state() reads session 1 and tws Unknown, with no 1100, 1101 or 1102";
    run.capture_library_log(log::LevelFilter::Info, &["10141", "econnected"]);
    let notices = Notices::new();
    let builder = tws::builder(&run, HELD).max_reconnect_attempts(200);
    let (held, stream) = tws::connect_built_with_notices(&run, builder).await?;
    let held = Arc::new(held);
    notices.record_with_link(&run, "held", stream, held.clone());
    // Logs any note typed while TWS restarts.
    let _operator = Operator::spawn(&run);
    let wait = Duration::from_secs(args.value("--wait", 900));
    run.line("operator", ">>> Restart TWS now (auto-restart, or File > Exit and relaunch with a paper login).");
    run.line("operator", format!("READY: waiting up to {} s for the restart to drop the socket", wait.as_secs()));
    let started = Instant::now();
    while held.is_connected() && held.link_state().session == 0 {
        if started.elapsed() > wait {
            held.disconnect().await;
            return Ok([PHASE, RETRY, STATE].map(|claim| Finding::not_observed(claim, "no TWS restart seen")).into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let dropped = Instant::now();
    link::log(&run, "held", &held);

    let retrying: Arc<Mutex<Option<(bool, String)>>> = Arc::default();
    let retry = tokio::spawn({
        let (run, retrying) = (run.clone(), retrying.clone());
        async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let started = Instant::now();
            let builder = tws::builder(&run, RETRYING).connect_retry_for(RETRY_BUDGET);
            let outcome = match tws::connect_built(&run, builder).await {
                Ok(client) => {
                    client.disconnect().await;
                    (true, format!("connected after {:.1} s", started.elapsed().as_secs_f64()))
                }
                Err(e) => (false, format!("failed after {:.1} s: {e}", started.elapsed().as_secs_f64())),
            };
            run.line("retry", &outcome.1);
            *retrying.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
        }
    });

    let address = tws::address().parse().map_err(|_| ibapi::Error::InvalidArgument("bad address".into()))?;
    let mut attempts = Vec::new();
    let mut connected = None;
    while connected.is_none() && dropped.elapsed() < LIMIT {
        let at = Instant::now();
        let port = match std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1)) {
            Ok(_) => "port accepts".to_string(),
            Err(e) => format!("port: {:?}", e.kind()),
        };
        let builder = tws::builder(&run, FRESH).max_reconnect_attempts(0);
        let outcome = match tokio::time::timeout(Duration::from_secs(10), tws::connect_built(&run, builder)).await {
            Ok(Ok(client)) => {
                connected = Some(Instant::now());
                client.disconnect().await;
                "connected".to_string()
            }
            Ok(Err(e)) => format!("{e}"),
            Err(_) => "no handshake within 10 s".to_string(),
        };
        let line = format!("{} {port}; {outcome}", run.clock(at));
        run.line("attempt", &line);
        attempts.push((at, outcome.contains("10141"), line));
        tokio::time::sleep(Duration::from_secs(1).saturating_sub(at.elapsed())).await;
    }
    let _ = tokio::time::timeout(RETRY_BUDGET + Duration::from_secs(20), retry).await;
    tokio::time::sleep(Duration::from_secs(20)).await;

    let library = run.library_lines();
    let library_10141 = library.iter().find(|(at, text)| *at >= dropped && text.contains("10141")).map(|(at, _)| *at);
    let attempt_10141 = attempts.iter().find(|(_, refused, _)| *refused).map(|(at, ..)| *at);
    let first_10141 = [library_10141, attempt_10141].into_iter().flatten().min();
    let phase = first_10141.zip(connected).map(|(a, b)| b.saturating_duration_since(a));
    let mut evidence: Vec<String> = attempts.iter().map(|(.., line)| line.clone()).collect();
    evidence.push(format!("10141 phase: {:?}", phase.map(|d| format!("{:.1} s", d.as_secs_f64()))));
    let mut findings = vec![Finding::new(
        PHASE,
        Verdict::judge(phase.is_some_and(|d| d <= Duration::from_secs(15)), phase.is_some_and(|d| d > Duration::from_secs(15))),
        evidence,
    )];
    let retry = retrying.lock().unwrap_or_else(|e| e.into_inner()).clone();
    findings.push(Finding::new(
        RETRY,
        Verdict::judge(retry.as_ref().is_some_and(|(ok, _)| *ok), retry.as_ref().is_some_and(|(ok, _)| !ok)),
        vec![retry.map_or("still trying at the end".into(), |(_, outcome)| outcome)],
    ));
    let reconnected = library.iter().find(|(at, text)| *at >= dropped && text.contains("econnected")).map(|(at, _)| *at);
    let state = held.link_state();
    let link_after = notices.find(Some("held"), &[1100, 1101, 1102], reconnected.unwrap_or(dropped));
    let expected = state.session == 1 && matches!(state.tws, ibapi::notices::TwsLink::Unknown { .. }) && link_after.is_empty();
    let mut evidence = vec![format!("reconnected at {:?}", reconnected.map(|at| run.clock(at))), link::describe(&state)];
    evidence.extend(link_after.iter().map(|r| r.describe(&run)));
    findings.push(Finding::new(STATE, Verdict::judge(reconnected.is_some() && expected, reconnected.is_some() && !expected), evidence));
    held.disconnect().await;
    Ok(findings)
}
