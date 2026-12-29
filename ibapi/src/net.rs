//! The machine's connectivity check and the operator prompts.
//!
//! The check connects over TCP to each target once a second on its own thread, so a busy
//! runtime cannot slow it. Any answer, refusal included, is up. Down is one check failing with
//! "network unreachable", "no route to host", "network down" or a missing local address (Wi-Fi
//! off), or `DOWN_TIMEOUTS` timed-out checks in a row (an uplink cut, where Wi-Fi stays
//! associated), dated at the first failed check.
//!
//! Unattended runs (`IB_PROBES_UNATTENDED=1`, see [`Operator::for_outage`]) replace the cut and
//! restore prompts with waits on the check, so a session script can cut the network at times
//! the probe does not control.

use std::io::{BufRead, ErrorKind, IsTerminal};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::notices::{Notices, Record};
use crate::run::Run;

pub const TARGETS: [&str; 2] = ["1.1.1.1:443", "8.8.8.8:443"];
pub const DOWN_TIMEOUTS: u32 = 5;
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// Set to `1` to run without an operator: see [`Operator::for_outage`].
pub const UNATTENDED_VARIABLE: &str = "IB_PROBES_UNATTENDED";
/// Unattended: seconds to wait for the check to see the cut (default [`CUT_WAIT`]).
pub const CUT_WAIT_VARIABLE: &str = "IB_PROBES_CUT_WAIT";
/// Unattended: seconds to wait for the check to see the network back after the cut (default
/// [`RESTORE_WAIT`]).
pub const RESTORE_WAIT_VARIABLE: &str = "IB_PROBES_RESTORE_WAIT";
/// Unattended: the longest wait for a TWS notice the probe would otherwise wait up to 30 minutes
/// for (default [`NOTICE_WAIT`]).
pub const NOTICE_WAIT_VARIABLE: &str = "IB_PROBES_NOTICE_WAIT";
/// A dry run's simulated cut: while the file this names exists, the check reports down.
pub const SIMULATED_DOWN_VARIABLE: &str = "IB_PROBES_SIMULATED_DOWN";
pub const CUT_WAIT: Duration = Duration::from_secs(900);
pub const RESTORE_WAIT: Duration = Duration::from_secs(1500);
pub const NOTICE_WAIT: Duration = Duration::from_secs(300);
/// Unattended: how long after the check saw the network back a probe still waits for a loss
/// notice (1100, a broken farm) before it gives up on the cut.
pub const LOSS_GRACE: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct NetChange {
    pub at: Instant,
    pub up: bool,
    pub detail: String,
}

/// Connectivity changes the check saw. `changes()` lists them; the first entry may be the
/// starting state.
#[derive(Clone)]
pub struct NetWatch {
    changes: Arc<Mutex<Vec<NetChange>>>,
    started: Instant,
}

impl NetWatch {
    pub fn spawn(run: &Run) -> NetWatch {
        let watch = NetWatch {
            changes: Arc::default(),
            started: Instant::now(),
        };
        let targets: Vec<SocketAddr> = TARGETS.iter().filter_map(|t| t.parse().ok()).collect();
        let changes = watch.changes.clone();
        let simulated = std::env::var_os(SIMULATED_DOWN_VARIABLE).map(std::path::PathBuf::from);
        let run = run.clone();
        let spawned = std::thread::Builder::new()
            .name("net-check".into())
            .spawn(move || watch_net(&run, &targets, simulated.as_deref(), &changes));
        if let Err(e) = spawned {
            eprintln!("cannot start the connectivity check: {e}");
        }
        watch
    }

    pub fn changes(&self) -> Vec<NetChange> {
        self.changes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The first up change after `from`.
    pub fn up_after(&self, from: Instant) -> Option<NetChange> {
        self.changes().into_iter().find(|c| c.up && c.at > from)
    }

    /// The first down change at or after `from`.
    pub fn down_after(&self, from: Instant) -> Option<NetChange> {
        self.changes().into_iter().find(|c| !c.up && c.at >= from)
    }
}

enum Check {
    Up(String),
    Unreachable(String),
    TimedOut(String),
}

fn watch_net(
    run: &Run,
    targets: &[SocketAddr],
    simulated: Option<&std::path::Path>,
    changes: &Mutex<Vec<NetChange>>,
) {
    run.line("net", format!("connectivity check: TCP connect to {TARGETS:?} once a second; down = one 'unreachable' or {DOWN_TIMEOUTS} timeouts in a row"));
    if let Some(path) = simulated {
        run.line(
            "net",
            format!(
                "dry run: the check reports down while {} exists",
                path.display()
            ),
        );
    }
    let mut down: Option<bool> = None;
    let mut timeouts = 0;
    let mut first_failure: Option<Instant> = None;
    let push = |up: bool, detail: String, at: Instant| {
        run.line(
            "net",
            format!(
                "NET {} at {} ({detail})",
                if up { "up" } else { "down" },
                run.clock(at)
            ),
        );
        changes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(NetChange { at, up, detail });
    };
    loop {
        let started = Instant::now();
        let result = match simulated {
            Some(path) if path.exists() => {
                Check::Unreachable(format!("simulated cut: {} exists", path.display()))
            }
            _ => check(targets),
        };
        match result {
            Check::Up(detail) => {
                if down != Some(false) {
                    push(true, detail, started);
                }
                down = Some(false);
                timeouts = 0;
                first_failure = None;
            }
            Check::Unreachable(detail) => {
                let at = *first_failure.get_or_insert(started);
                if down != Some(true) {
                    push(false, format!("unreachable: {detail}"), at);
                }
                down = Some(true);
            }
            Check::TimedOut(detail) => {
                let at = *first_failure.get_or_insert(started);
                timeouts += 1;
                if down != Some(true) && timeouts >= DOWN_TIMEOUTS {
                    push(
                        false,
                        format!("{DOWN_TIMEOUTS} timeouts in a row: {detail}"),
                        at,
                    );
                    down = Some(true);
                }
            }
        }
        if let Some(rest) = Duration::from_secs(1).checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

fn check(targets: &[SocketAddr]) -> Check {
    let results: Vec<(SocketAddr, Duration, std::io::Result<TcpStream>)> =
        std::thread::scope(|scope| {
            let handles: Vec<_> = targets
                .iter()
                .map(|t| {
                    scope.spawn(move || {
                        let started = Instant::now();
                        let result = TcpStream::connect_timeout(t, CHECK_TIMEOUT);
                        (*t, started.elapsed(), result)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
    let mut details = Vec::new();
    let mut unreachable = false;
    for (target, took, result) in &results {
        match result {
            Ok(_) => return Check::Up(format!("connect {target} in {} ms", took.as_millis())),
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                return Check::Up(format!("{target} refused (reachable)"))
            }
            Err(e) if is_unreachable(e) => {
                unreachable = true;
                details.push(format!("{target}: {e}"));
            }
            Err(e) => details.push(format!("{target}: {e}")),
        }
    }
    if unreachable {
        Check::Unreachable(details.join("; "))
    } else {
        Check::TimedOut(details.join("; "))
    }
}

fn is_unreachable(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::NetworkUnreachable
            | ErrorKind::HostUnreachable
            | ErrorKind::NetworkDown
            | ErrorKind::AddrNotAvailable
    ) || matches!(e.raw_os_error(), Some(50 | 51 | 65 | 49))
}

/// Lines the operator types, or, unattended, the connectivity check standing in for the
/// operator's cut and restore marks. Each typed line is logged as `[operator]`.
pub struct Operator {
    lines: mpsc::UnboundedReceiver<(Instant, String)>,
    run: Run,
    auto: Option<Auto>,
}

/// What an unattended run waits on, and for how long.
struct Auto {
    net: NetWatch,
    cut_wait: Duration,
    restore_wait: Duration,
    notice_wait: Duration,
    /// Cuts the check saw before this are spent (a restore moves it on).
    since: Instant,
}

/// Whether `IB_PROBES_UNATTENDED` is `1`.
pub fn unattended() -> bool {
    std::env::var(UNATTENDED_VARIABLE).is_ok_and(|v| v == "1")
}

fn seconds_variable(name: &str, default: Duration) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(default, Duration::from_secs)
}

impl Operator {
    /// Reads the operator's lines from stdin; unattended, reads nothing and every
    /// [`Operator::prompt`] returns at once.
    pub fn spawn(run: &Run) -> Operator {
        let (tx, rx) = mpsc::unbounded_channel();
        if !unattended() {
            let logged = run.clone();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    logged.line("operator", format!("typed {:?}", line.trim()));
                    if tx.send((Instant::now(), line.trim().to_string())).is_err() {
                        break;
                    }
                }
            });
        }
        Operator {
            lines: rx,
            run: run.clone(),
            auto: None,
        }
    }

    /// [`Operator::spawn`] for a probe that needs a network cut. With `IB_PROBES_UNATTENDED=1`,
    /// [`Operator::cut`] waits for `net` to see the network go down and [`Operator::restore`]
    /// for it to come back, each up to its limit (`IB_PROBES_CUT_WAIT`, `IB_PROBES_RESTORE_WAIT`);
    /// waits for TWS notices are capped by `IB_PROBES_NOTICE_WAIT` ([`Operator::notice_limit`]).
    pub fn for_outage(run: &Run, net: &NetWatch) -> Operator {
        let mut operator = Operator::spawn(run);
        if unattended() {
            let auto = Auto {
                net: net.clone(),
                cut_wait: seconds_variable(CUT_WAIT_VARIABLE, CUT_WAIT),
                restore_wait: seconds_variable(RESTORE_WAIT_VARIABLE, RESTORE_WAIT),
                notice_wait: seconds_variable(NOTICE_WAIT_VARIABLE, NOTICE_WAIT),
                since: net.started,
            };
            run.line(
                "operator",
                format!(
                    "unattended: the connectivity check marks the cut and the restore; waits: cut {} s, restore {} s, TWS notices {} s",
                    auto.cut_wait.as_secs(),
                    auto.restore_wait.as_secs(),
                    auto.notice_wait.as_secs()
                ),
            );
            operator.auto = Some(auto);
        }
        operator
    }

    /// Prints `>>> <action>` and waits for Enter. Returns when the operator pressed it;
    /// unattended, at once.
    pub async fn prompt(&mut self, action: &str) -> Instant {
        if unattended() {
            self.run.line(
                "operator",
                format!(">>> {action} (unattended: not waiting)"),
            );
            return Instant::now();
        }
        self.run
            .line("operator", format!(">>> {action} Then press Enter."));
        print!("\x07");
        match self.lines.recv().await {
            Some((at, _)) => at,
            None => Instant::now(),
        }
    }

    /// Prints `>>> <action>` and reads until the line typed is one of `answers`, or any line when
    /// `answers` is empty. Lines typed before the question are dropped at a terminal, so that an
    /// extra Enter answers nothing. `None` when the input ends.
    pub async fn ask(&mut self, action: &str, answers: &[&str]) -> Option<String> {
        if std::io::stdin().is_terminal() {
            while self.lines.try_recv().is_ok() {}
        }
        self.run.line("operator", format!(">>> {action}"));
        print!("\x07");
        loop {
            let (_, line) = self.lines.recv().await?;
            if answers.is_empty() || answers.contains(&line.as_str()) {
                return Some(line);
            }
            self.run.line(
                "operator",
                format!("Type one of {} and press Enter.", answers.join(", ")),
            );
        }
    }

    /// The cut: the operator's Enter, or unattended the check's first down after the last
    /// restore (it may already have happened). `None` when the check saw no cut in time.
    pub async fn cut(&mut self, action: &str) -> Option<Instant> {
        let Some(auto) = &self.auto else {
            return Some(self.prompt(action).await);
        };
        self.run.line(
            "operator",
            format!(
                "READY: waiting for the connectivity check to see the cut (at most {} s)",
                auto.cut_wait.as_secs()
            ),
        );
        let deadline = Instant::now() + auto.cut_wait;
        loop {
            if let Some(down) = auto.net.down_after(auto.since) {
                self.run.line(
                    "operator",
                    format!(
                        "cut seen by the connectivity check at {} ({})",
                        self.run.clock(down.at),
                        down.detail
                    ),
                );
                return Some(down.at);
            }
            if Instant::now() >= deadline {
                self.run.line(
                    "operator",
                    format!(
                        "TIMEOUT: the connectivity check saw no cut within {} s",
                        auto.cut_wait.as_secs()
                    ),
                );
                return None;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The restore: the operator's Enter, or unattended the check's first up after `cut`.
    /// `None` when the check did not see the network back in time.
    pub async fn restore(&mut self, action: &str, cut: Instant) -> Option<Instant> {
        let Some(auto) = &mut self.auto else {
            return Some(self.prompt(action).await);
        };
        self.run.line(
            "operator",
            format!(
                "waiting for the connectivity check to see the network back (at most {} s)",
                auto.restore_wait.as_secs()
            ),
        );
        let deadline = Instant::now() + auto.restore_wait;
        loop {
            if let Some(up) = auto.net.up_after(cut) {
                self.run.line(
                    "operator",
                    format!(
                        "restore seen by the connectivity check at {} ({})",
                        self.run.clock(up.at),
                        up.detail
                    ),
                );
                auto.since = up.at;
                return Some(up.at);
            }
            if Instant::now() >= deadline {
                self.run.line(
                    "operator",
                    format!(
                        "TIMEOUT: the connectivity check did not see the network back within {} s",
                        auto.restore_wait.as_secs()
                    ),
                );
                return None;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// `attended`, or unattended the smaller of it and `IB_PROBES_NOTICE_WAIT`.
    pub fn notice_limit(&self, attended: Duration) -> Duration {
        self.auto
            .as_ref()
            .map_or(attended, |auto| attended.min(auto.notice_wait))
    }

    /// Waits up to `limit` for a notice of `client` with one of `codes` at or after `cut`.
    /// Unattended, also gives up [`LOSS_GRACE`] after the check saw the network back: TWS did not
    /// report this cut.
    pub async fn wait_loss(
        &self,
        notices: &Notices,
        client: Option<&str>,
        codes: &[i32],
        cut: Instant,
        limit: Duration,
    ) -> Option<Record> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(found) = notices.find(client, codes, cut).into_iter().next() {
                return Some(found);
            }
            if Instant::now() >= deadline {
                return None;
            }
            if let Some(up) = self.auto.as_ref().and_then(|auto| auto.net.up_after(cut)) {
                if up.at.elapsed() >= LOSS_GRACE {
                    self.run.line("operator", format!("no {codes:?} by {} s after the check saw the network back: giving up on it", LOSS_GRACE.as_secs()));
                    return None;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
