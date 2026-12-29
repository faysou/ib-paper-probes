//! A paper `LiveNode` on the NautilusTrader Interactive Brokers adapter that records what the
//! adapter does across a network cut or a TWS restart, and judges the recording.
//!
//! - `session`: arguments, clients, the node, and independent order reads
//! - `record`: the masked observer log
//! - `actor`: the strategy that receives data and order events
//! - `orders`, `fill`, `broker`, `during_cut`: the orders and requests the run places
//! - `checks`: verdicts computed from the saved logs

mod actor;
mod broker;
mod checks;
mod during_cut;
mod fill;
mod orders;
mod record;
mod session;

use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use nautilus_common::live::get_runtime;

use crate::{
    broker::{cut_fill_balance, verify_cut_fill_cash, watch_ledger},
    checks::{seconds, write_verdicts},
    fill::CutFill,
    record::{Evidence, line, mask},
    session::{
        ClientIds, Mode, build_node, check_contract, check_paper_account, cleanup_orders, port,
    },
};

pub(crate) const TIMER: &str = "OUTAGE_TICK";

pub(crate) const RECOVERY_WINDOW: Duration = Duration::from_secs(60);

pub(crate) const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) const OWNING_STATUS_MAX_AGE: Duration = Duration::from_secs(30);

pub(crate) const DEPTH_REFILL_WINDOW: Duration = Duration::from_secs(5);

pub(crate) const LEDGER_INTERVAL: Duration = Duration::from_secs(3);

pub(crate) const EQUITY_INTERVAL: Duration = Duration::from_secs(5);

// How far apart the adapter and the probe can read the same IB ledger
pub(crate) const LEDGER_SKEW_SECS: f64 = 10.0;

// IB sends ledger updates up to about three minutes apart, so a published state can lag by that
pub(crate) const LEDGER_UPDATE_SECS: f64 = 180.0;

// A paper FX quote can trail the market by several increments, which leaves an IOC limit unfilled
pub(crate) const FX_IOC_TICKS: u8 = 10;

// The most a priced holding can move between two equity samples minutes apart, in percent
pub(crate) const MAX_PRICE_MOVE_PERCENT: i64 = 5;

pub(crate) const STREAMS: [&str; 5] = ["quotes", "bars_5s", "bars_1m", "book_l2", "account"];

pub(crate) const QUESTIONS: [&str; 8] = [
    "Keep-up-to-date bars",
    "Cancel after 10182",
    "5-second bars after cut",
    "Orders across cut",
    "API socket restart",
    "Quotes after restore",
    "Acceptance timing",
    "Shutdown cancels",
];

pub(crate) const BARS_QUESTION: &str = "Minute bars after outage";

pub(crate) const RESTART_FILL_QUESTION: &str = "Fills across restart";

pub(crate) const REHEARSAL_QUESTION: &str = "Restart fill rehearsal";

pub(crate) const BARS_REHEARSAL_QUESTION: &str = "Minute bar rehearsal";

pub(crate) const CASH_QUESTION: &str = "Cash per currency";

pub(crate) const EQUITY_QUESTION: &str = "Equity across restart";

pub(crate) const BOOKING_QUESTION: &str = "Cash and position after fills";

pub(crate) const MINUTE_BARS: &str = "EUR/USD.IDEALPRO-1-MINUTE-MID-EXTERNAL";

pub(crate) static ACCOUNT: OnceLock<String> = OnceLock::new();

pub(crate) static OUTPUT: OnceLock<Mutex<File>> = OnceLock::new();

pub(crate) static EVIDENCE: Mutex<Option<Evidence>> = Mutex::new(None);

fn main() -> std::process::ExitCode {
    if let Err(e) = run() {
        eprintln!("{}", mask(&format!("{e:#}")));
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

pub(crate) fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, dir] = args.as_slice()
        && flag == "--replay-node-log"
    {
        return write_verdicts(Path::new(dir));
    }
    let (args, exec_port) = match args.as_slice() {
        [args @ .., flag, listener] if flag == "--exec-port" => (args, listener.parse::<u16>()?),
        args => (args, port()),
    };
    let [mode_flag, mode, duration_flag, duration, out_flag, out_dir] = args else {
        anyhow::bail!("Run this observer through outage/suite.sh");
    };
    anyhow::ensure!(
        mode_flag == "--mode" && duration_flag == "--duration" && out_flag == "--out-dir",
        "Run this observer through outage/suite.sh"
    );
    let mode = match mode.as_str() {
        "observe" => Mode::Dry,
        "control" => Mode::Control,
        "verify-cut" => Mode::Cut,
        "verify-restart" => Mode::Restart,
        _ => anyhow::bail!("Invalid observer mode"),
    };
    let duration = Duration::from_secs(duration.parse()?);
    let dir = PathBuf::from(out_dir);
    let account = std::env::var("TWS_ACCOUNT").map_err(|_| anyhow::anyhow!("Set TWS_ACCOUNT"))?;
    anyhow::ensure!(
        account.strip_prefix("DU").is_some_and(
            |digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        ),
        "Expected a paper TWS account"
    );
    anyhow::ensure!(
        std::env::var_os("IBAPI_RECORDING_DIR").is_none()
            && std::env::var_os("IBAPI_RAW_CAPTURE_DIR").is_none(),
        "Disable unredacted ibapi captures"
    );
    ACCOUNT.set(account.clone()).expect("account set once");
    OUTPUT
        .set(Mutex::new(File::create(dir.join("observer.log"))?))
        .expect("output set once");
    let fill_during_cut = match std::env::var("FILL_DURING_CUT").as_deref() {
        Ok("1") if matches!(mode, Mode::Dry | Mode::Cut | Mode::Restart) && port() == 7497 => true,
        Ok("0") | Err(std::env::VarError::NotPresent) => false,
        _ => anyhow::bail!("FILL_DURING_CUT=1 requires a paper TWS dry run, cut, or restart"),
    };
    let fill_race = match std::env::var("FILL_RACE").as_deref() {
        Ok("1") if mode == Mode::Cut && port() == 7497 => true,
        Ok("0") | Err(std::env::VarError::NotPresent) => false,
        _ => anyhow::bail!("FILL_RACE=1 requires a paper TWS cut"),
    };
    let ids = ClientIds::from_env()?;
    anyhow::ensure!(port() == 7497, "The observer runs on paper TWS port 7497");
    line(&format!(
        "START {mode:?} clients data={} exec={} check={}",
        ids.data, ids.exec, ids.check
    ));
    get_runtime().block_on(check_paper_account(ids))?;
    if mode == Mode::Control {
        get_runtime().block_on(check_contract(ids))?;
    }
    let fill_cash_before = if fill_during_cut || fill_race {
        anyhow::ensure!(ids.data == 930, "Fill probe requires client base 930");
        match get_runtime().block_on(cut_fill_balance(ids, true, None)) {
            Ok((balance, _)) => {
                line(&format!("FILL PROBE baseline EUR cash={}", balance.eur));
                if fill_race && let Some(usd) = balance.usd {
                    line(&format!("FILL PROBE baseline USD cash={usd}"));
                }
                Some(balance)
            }
            // The restart is still worth recording without its fill
            Err(e) if mode == Mode::Restart => {
                line(&format!("FILL PROBE skipped: {e:#}"));
                None
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    let cut_fill = fill_cash_before.map(|cash_before| CutFill {
        cash_before,
        entry_count: if fill_race { 3 } else { 1 },
        ..CutFill::default()
    });
    let mut node = build_node(account, ids, dir, mode, cut_fill, exec_port)?;
    let ledger_watch = matches!(mode, Mode::Dry | Mode::Cut | Mode::Restart)
        .then(|| get_runtime().spawn(watch_ledger(ids)));
    let handle = node.handle();
    static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
    get_runtime().spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut term = signal(SignalKind::terminate()).expect("install SIGTERM listener");
            tokio::select! {
                () = tokio::time::sleep(duration) => {}
                _ = term.recv() => line("STOP requested by suite"),
            }
        }
        #[cfg(not(unix))]
        tokio::time::sleep(duration).await;
        STOP_REQUESTED.store(true, Ordering::Release);
        handle.stop();
    });
    let result = get_runtime().block_on(node.run());
    line("NODE STOPPED");
    drop(node);
    if let Some(task) = ledger_watch {
        task.abort();
    }

    let mut evidence = EVIDENCE.lock().unwrap().take().unwrap_or_default();
    let leftover = get_runtime().block_on(cleanup_orders(ids, &evidence.orders));
    match &leftover {
        Ok(0) => line("LEFTOVER none: 0 orders from this phase open at TWS"),
        Ok(total) => line(&format!("LEFTOVER {total} still open")),
        Err(e) => line(&format!("LEFTOVER check failed: {e:#}")),
    }
    for name in STREAMS {
        line(&format!(
            "COUNT {name}={}",
            evidence.counts.remove(name).unwrap_or_default()
        ));
        if let Some((_, last)) = evidence.deliveries.get(name) {
            line(&format!("LAST {name} at={last}"));
        }
    }
    for record in evidence.orders.values() {
        line(&format!("ORDER SUMMARY {} {:?}", record.tag, record.events));
    }
    if let Some(before) = fill_cash_before {
        let verified = verify_cut_fill_cash(ids, before, fill_race, &evidence);
        match verified {
            // A restart fill that cannot be verified must not stop the cuts that follow
            Err(e) if mode == Mode::Restart => {
                line(&format!("FILL PROBE restart position not verified: {e:#}"));
            }
            result => result?,
        }
    }
    result?;
    anyhow::ensure!(
        STOP_REQUESTED.load(Ordering::Acquire),
        "Live node exited before the phase ended"
    );
    anyhow::ensure!(leftover? == 0, "Orders remain open after cleanup");
    if mode == Mode::Control {
        let active = ["quotes", "bars_5s", "book_l2"].into_iter().all(|stream| {
            evidence
                .deliveries
                .get(stream)
                .is_some_and(|(first, last)| seconds(*first, *last) >= 60.0)
        });
        anyhow::ensure!(
            active && evidence.deliveries.contains_key("bars_1m"),
            "TWS control did not deliver quotes, depth, and 5-second bars over 60 s and a completed 1-minute bar"
        );
        line("CONTROL PASS AAPL contract and 60 s of EUR/USD streams");
        return Ok(());
    }
    anyhow::ensure!(evidence.ready, "No resting order and stream baseline");
    if mode == Mode::Dry {
        let resting: Vec<_> = evidence
            .orders
            .values()
            .filter(|order| !order.tag.starts_with("cut-fill-"))
            .collect();
        anyhow::ensure!(
            resting.len() == 2
                && resting.iter().all(|order| {
                    order.events.contains(&"Accepted") && !order.events.contains(&"Filled")
                }),
            "Expected both paper orders to be accepted without a fill"
        );
    }
    Ok(())
}
