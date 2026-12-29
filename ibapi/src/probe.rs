//! The head of a probe: what it asks, what it does, and what it needs.

use std::fmt::Write;
use std::str::FromStr;

/// The `places` value of a probe that places no order.
pub const NOTHING: &str = "nothing";

/// What a probe needs besides TWS signed in to a paper account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Nothing,
    /// The named market is open.
    MarketOpen(&'static str),
    /// Someone, or a session script, cuts the internet connection of the TWS machine.
    NetworkCut,
    /// Someone, or a session script, has TWS restart.
    TwsRestart,
    /// A person changes TWS settings, restarts it, and answers it when prompted.
    Operator,
}

impl std::fmt::Display for Need {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Need::Nothing => f.write_str("TWS only"),
            Need::MarketOpen(market) => write!(f, "{market} open"),
            Need::NetworkCut => f.write_str("a network cut"),
            Need::TwsRestart => f.write_str("a TWS restart"),
            Need::Operator => f.write_str("a person at TWS"),
        }
    }
}

pub struct Probe {
    pub name: &'static str,
    pub question: &'static str,
    pub steps: &'static [&'static str],
    /// The answer earlier runs gave.
    pub expected: &'static str,
    /// The orders it places at IB, or [`NOTHING`].
    pub places: &'static str,
    pub duration: &'static str,
    pub needs: Need,
    /// Optional modes: the flag (with its value's shape) and what it adds or changes.
    pub options: &'static [(&'static str, &'static str)],
    /// The API client ids it connects as.
    pub clients: &'static [i32],
}

impl Probe {
    /// The block `list` prints.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "{}\n  needs: {}; takes: {}\n  places: {}\n  question: {}",
            self.name, self.needs, self.duration, self.places, self.question
        );
        for (flag, what) in self.options {
            let _ = write!(text, "\n  {flag}: {what}");
        }
        text
    }

    /// The block printed at the start of each run.
    pub fn header(&self) -> String {
        let mut text = format!(
            "=== probe {}\nquestion: {}\nsteps:",
            self.name, self.question
        );
        for (n, step) in self.steps.iter().enumerate() {
            let _ = write!(text, "\n  {}. {step}", n + 1);
        }
        let _ = write!(
            text,
            "\nexpected: {}\nplaces at IB: {}\ntakes: {}\nneeds: {}",
            self.expected, self.places, self.duration, self.needs
        );
        for (flag, what) in self.options {
            let _ = write!(text, "\noption {flag}: {what}");
        }
        text
    }
}

/// The options given to a probe, checked against its head.
pub struct Args(Vec<String>);

impl Args {
    pub fn parse(head: &Probe, args: Vec<String>) -> Result<Args, String> {
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            let Some((flag, _)) = head
                .options
                .iter()
                .find(|(flag, _)| flag.split(' ').next() == Some(arg))
            else {
                return Err(format!("{}: unknown option {arg}", head.name));
            };
            if flag.contains(' ') && rest.next().is_none() {
                return Err(format!("{}: {arg} needs a value", head.name));
            }
        }
        Ok(Args(args))
    }

    pub fn has(&self, flag: &str) -> bool {
        self.0.iter().any(|arg| arg == flag)
    }

    /// The value after `flag`, or `default` when absent or unreadable.
    pub fn value<T: FromStr>(&self, flag: &str, default: T) -> T {
        self.0
            .iter()
            .position(|arg| arg == flag)
            .and_then(|i| self.0.get(i + 1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// The run log name: the probe's name and the flags given.
    pub fn log_name(&self, head: &Probe) -> String {
        self.0
            .iter()
            .filter_map(|arg| arg.strip_prefix("--"))
            .fold(head.name.to_string(), |name, flag| name + "-" + flag)
    }
}
