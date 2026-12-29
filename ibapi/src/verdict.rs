//! Claims, their verdicts, and the verdict of a run.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The run observed what the claim says.
    Confirmed,
    /// The run observed the opposite.
    Refuted,
    /// The run did not reach the situation the claim is about.
    NotObserved,
}

impl Verdict {
    /// Confirmed when `confirmed`, else refuted when `refuted`, else not observed.
    pub fn judge(confirmed: bool, refuted: bool) -> Verdict {
        if confirmed {
            Verdict::Confirmed
        } else if refuted {
            Verdict::Refuted
        } else {
            Verdict::NotObserved
        }
    }

    /// Refuted if any claim is refuted, else confirmed if all are confirmed, else not observed.
    pub fn overall(findings: &[Finding]) -> Verdict {
        if findings.iter().any(|f| f.verdict == Verdict::Refuted) {
            Verdict::Refuted
        } else {
            Verdict::judge(
                !findings.is_empty() && findings.iter().all(|f| f.verdict == Verdict::Confirmed),
                false,
            )
        }
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Verdict::Confirmed => "CONFIRMED",
            Verdict::Refuted => "REFUTED",
            Verdict::NotObserved => "NOT OBSERVED",
        })
    }
}

/// One claim a probe settles, with its verdict and the lines that show it.
pub struct Finding {
    pub claim: String,
    pub verdict: Verdict,
    pub evidence: Vec<String>,
}

impl Finding {
    pub fn new(claim: impl Into<String>, verdict: Verdict, evidence: Vec<String>) -> Finding {
        Finding {
            claim: claim.into(),
            verdict,
            evidence,
        }
    }

    /// A claim the run could not reach, and why.
    pub fn not_observed(claim: impl Into<String>, why: impl Into<String>) -> Finding {
        Finding::new(claim, Verdict::NotObserved, vec![why.into()])
    }

    pub fn stopped(why: &str) -> Finding {
        Finding::not_observed(
            "the probe runs to its end",
            format!("it stopped early: {why}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overall(verdicts: &[Verdict]) -> Verdict {
        Verdict::overall(
            &verdicts
                .iter()
                .map(|v| Finding::new("claim", *v, vec![]))
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn overall_verdict() {
        use Verdict::{Confirmed, NotObserved, Refuted};
        assert_eq!(overall(&[Confirmed, Confirmed]), Confirmed);
        assert_eq!(overall(&[Confirmed, NotObserved]), NotObserved);
        assert_eq!(overall(&[NotObserved, Refuted, Confirmed]), Refuted);
        assert_eq!(overall(&[]), NotObserved);
    }
}
