//! The run log: timestamped, masked lines to stdout and to `runs/<UTC stamp>-<name>.log` (or the
//! directory in `IB_PROBES_RUN_DIR`), and the library's log records.

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use time::macros::format_description;
use time::OffsetDateTime;

use crate::mask::mask;
use crate::tws;
use crate::verdict::{Finding, Verdict};

const RUN_DIR_VARIABLE: &str = "IB_PROBES_RUN_DIR";

#[derive(Clone)]
pub struct Run {
    inner: Arc<Inner>,
}

struct Inner {
    start: Instant,
    start_utc: OffsetDateTime,
    account: String,
    path: PathBuf,
    file: Mutex<File>,
    library: Mutex<Vec<(Instant, String)>>,
    keep: Mutex<&'static [&'static str]>,
}

static LIBRARY_LOG: OnceLock<Run> = OnceLock::new();

impl Run {
    /// Reads the settings and opens the run log. Stops the process (exit 2) when a setting is
    /// unsafe, without printing what it holds.
    pub fn start(name: &str) -> Run {
        let account = tws::account_from_environment().unwrap_or_else(|why| stop(&why));
        crate::mask::init(&account);
        let start_utc = OffsetDateTime::now_utc();
        let stamp = start_utc
            .format(format_description!(
                "[year][month][day]T[hour][minute][second]Z"
            ))
            .unwrap_or_default();
        let dir =
            std::env::var_os(RUN_DIR_VARIABLE).map_or_else(|| PathBuf::from("runs"), PathBuf::from);
        let path = dir.join(format!("{stamp}-{name}.log"));
        let file = fs::create_dir_all(&dir)
            .and_then(|()| File::create(&path))
            .unwrap_or_else(|e| stop(&format!("cannot create {}: {e}", path.display())));
        let run = Run {
            inner: Arc::new(Inner {
                start: Instant::now(),
                start_utc,
                account,
                path,
                file: Mutex::new(file),
                library: Mutex::default(),
                keep: Mutex::new(&[]),
            }),
        };
        if LIBRARY_LOG.set(run.clone()).is_ok() {
            let _ = log::set_logger(&LibraryLog);
            log::set_max_level(log::LevelFilter::Warn);
        }
        run
    }

    /// The paper account code, for requests that take it.
    pub fn account(&self) -> &str {
        &self.inner.account
    }

    /// Writes `+<seconds since start> <UTC time> [<tag>] <message>`.
    pub fn line(&self, tag: &str, message: impl AsRef<str>) {
        let now = Instant::now();
        let text = format!(
            "+{:>9.3}s {} [{tag}] {}",
            now.saturating_duration_since(self.inner.start)
                .as_secs_f64(),
            self.utc(now)
                .format(format_description!(
                    "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
                ))
                .unwrap_or_default(),
            message.as_ref()
        );
        self.raw(&text);
    }

    /// Writes `text` as it is, masked.
    pub fn raw(&self, text: &str) {
        let text = mask(text);
        println!("{text}");
        if let Ok(mut file) = self.inner.file.lock() {
            let _ = writeln!(file, "{text}");
            let _ = file.flush();
        }
    }

    pub fn utc(&self, at: Instant) -> OffsetDateTime {
        self.inner.start_utc + at.saturating_duration_since(self.inner.start)
    }

    /// `HH:MM:SS.mmm` UTC of a monotonic instant.
    pub fn clock(&self, at: Instant) -> String {
        self.utc(at)
            .format(format_description!(
                "[hour]:[minute]:[second].[subsecond digits:3]"
            ))
            .unwrap_or_default()
    }

    /// Records library messages down to `level`. Warnings are printed; lower levels are kept only
    /// when they contain one of `keep`, and are never printed, since debug and trace records
    /// can carry whole messages.
    pub fn capture_library_log(&self, level: log::LevelFilter, keep: &'static [&'static str]) {
        *self.inner.keep.lock().unwrap_or_else(|e| e.into_inner()) = keep;
        log::set_max_level(level.max(log::LevelFilter::Warn));
    }

    /// The library records kept so far, masked, with their arrival times.
    pub fn library_lines(&self) -> Vec<(Instant, String)> {
        self.inner
            .library
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Prints each claim with its verdict and evidence.
    pub fn finish(&self, probe: &str, findings: &[Finding]) {
        self.raw("");
        self.raw(&format!("=== {probe} result"));
        for (n, finding) in findings.iter().enumerate() {
            self.raw("");
            self.raw(&format!(
                "CLAIM {} {}: {}",
                n + 1,
                finding.verdict,
                finding.claim
            ));
            for line in &finding.evidence {
                self.raw(&format!("  {line}"));
            }
        }
        self.raw("");
        self.raw(&format!("log: {}", self.inner.path.display()));
    }

    /// The last line of a run.
    pub fn verdict(&self, findings: &[Finding]) {
        self.raw(&format!("VERDICT: {}", Verdict::overall(findings)));
    }
}

fn stop(why: &str) -> ! {
    eprintln!("STOP: {why}; nothing was sent");
    std::process::exit(2);
}

/// Records that quote a frame from TWS are cut before the frame: its raw fields hold the user
/// name in a form [`mask`] cannot recognize.
fn without_frame(text: &str) -> String {
    const QUOTING: [&str; 4] = [
        "could not route",
        "unhandled order message type",
        "without an execution id",
        "no recipient found for",
    ];
    match QUOTING
        .iter()
        .find_map(|marker| text.find(marker).map(|at| at + marker.len()))
    {
        Some(end) => format!("{} (frame not shown)", &text[..end]),
        None => text.to_string(),
    }
}

struct LibraryLog;

impl log::Log for LibraryLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level() && metadata.target().starts_with("ibapi")
    }

    fn log(&self, record: &log::Record) {
        let Some(run) = LIBRARY_LOG
            .get()
            .filter(|_| self.enabled(record.metadata()))
        else {
            return;
        };
        let text = format!("{} {}: {}", record.level(), record.target(), record.args());
        let keep = *run.inner.keep.lock().unwrap_or_else(|e| e.into_inner());
        let printed = record.level() <= log::Level::Warn;
        if !printed && !keep.iter().any(|needle| text.contains(needle)) {
            return;
        }
        let text = mask(&without_frame(&text));
        if printed {
            run.line("lib", &text);
        }
        run.inner
            .library
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((Instant::now(), text));
    }

    fn flush(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_quoted_by_library_records_are_cut() {
        assert_eq!(
            without_frame("WARN ibapi: could not route message [1, 2]"),
            "WARN ibapi: could not route (frame not shown)"
        );
        assert_eq!(
            without_frame("INFO ibapi: reconnected"),
            "INFO ibapi: reconnected"
        );
    }
}
