//! One line of evidence per check, and the exit code the process must carry.
//!
//! The failure this module exists to prevent: a runner that prints *"all N checks
//! passed"* while a check's body never ran. Two rules follow from that:
//!
//! * a skipped check is **not** a pass, and a skipped *required* check is a
//!   failure;
//! * every line carries the observed value next to the expected one, so a human
//!   reads evidence rather than a tally.

use std::fmt::Write as _;

use serde_json::json;

/// Which tier a check belongs to.
///
/// The tier decides what a skip *means*, never whether the body runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// Runs on this host: a real Docker daemon, or pure code. A skip is a failure.
    Required,
    /// Needs a live Engram instance answering `/cli`. A skip is reported and is
    /// never counted as a pass.
    Engram,
}

impl Tier {
    /// Stable spelling, used by the JSON report.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Engram => "engram",
        }
    }
}

/// What one check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The assertion held. `observed` is the value that was measured.
    Pass {
        /// What was measured, with the numbers that make it evidence.
        observed: String,
    },
    /// The assertion did not hold, or the check could not run at all.
    Fail {
        /// What was measured instead of the expected value.
        observed: String,
        /// Why it is a failure. Never a bare "assert failed".
        reason: String,
    },
    /// The check could not be attempted. Never a pass.
    Skip {
        /// Why it could not be attempted.
        reason: String,
    },
}

impl Outcome {
    /// The assertion held.
    pub fn pass(observed: impl Into<String>) -> Self {
        Self::Pass {
            observed: observed.into(),
        }
    }

    /// The assertion did not hold, or a precondition was missing.
    pub fn fail(observed: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Fail {
            observed: observed.into(),
            reason: reason.into(),
        }
    }

    /// The check could not be attempted.
    pub fn skip(reason: impl Into<String>) -> Self {
        Self::Skip {
            reason: reason.into(),
        }
    }

    /// Whether this outcome makes the run fail.
    fn failed(&self) -> bool {
        matches!(self, Self::Fail { .. })
    }

    /// Whether this outcome proves nothing.
    fn skipped(&self) -> bool {
        matches!(self, Self::Skip { .. })
    }
}

/// One check's row in the report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// `1`..=`10`, the ordinals from the WP table.
    pub number: u8,
    /// Short name, also the value `--break` accepts.
    pub name: &'static str,
    /// The invariant this check proves, e.g. `I-5`.
    pub invariant: &'static str,
    /// The tier, which decides whether a skip is fatal.
    pub tier: Tier,
    /// The expected observation, printed verbatim.
    pub expected: &'static str,
    /// What actually happened.
    pub outcome: Outcome,
}

/// Every check's row, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The rows, one per check.
    pub lines: Vec<Line>,
    /// Containers the cleanup path could not remove. A leaked container breaks
    /// the next run, so it fails this one.
    pub cleanup: Vec<String>,
}

impl Report {
    /// Build the report from the rows.
    #[must_use]
    pub fn new(lines: Vec<Line>) -> Self {
        Self {
            lines,
            cleanup: Vec::new(),
        }
    }

    /// Record what the cleanup path could not remove.
    pub fn set_cleanup(&mut self, failures: Vec<String>) {
        self.cleanup = failures;
    }

    /// Checks whose assertion did not hold, including setup failures.
    #[must_use]
    pub fn failed(&self) -> usize {
        self.lines.iter().filter(|line| line.outcome.failed()).count()
    }

    /// Checks that proved nothing.
    #[must_use]
    pub fn skipped(&self) -> usize {
        self.lines.iter().filter(|line| line.outcome.skipped()).count()
    }

    /// Checks that actually ran, whether they passed or failed.
    #[must_use]
    pub fn ran(&self) -> usize {
        self.lines.iter().filter(|line| !line.outcome.skipped()).count()
    }

    /// Skips that are not allowed to be skips: a `Required` check that did not run.
    #[must_use]
    pub fn required_skips(&self) -> usize {
        self.lines
            .iter()
            .filter(|line| line.tier == Tier::Required && line.outcome.skipped())
            .count()
    }

    /// Skips the tier permits, i.e. a missing Engram image.
    #[must_use]
    pub fn allowed_skips(&self) -> usize {
        self.lines
            .iter()
            .filter(|line| line.tier == Tier::Engram && line.outcome.skipped())
            .count()
    }

    /// `0` only when no check failed, no required check was skipped, and the
    /// cleanup path removed everything it created.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        if self.failed() > 0 || self.required_skips() > 0 || !self.cleanup.is_empty() {
            1
        } else {
            0
        }
    }

    /// One line per check, then one summary line.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            let tag = match &line.outcome {
                Outcome::Pass { .. } => "ok  ",
                Outcome::Fail { .. } => "FAIL",
                Outcome::Skip { .. } => "skip",
            };
            let (observed, reason) = match &line.outcome {
                Outcome::Pass { observed } => (observed.clone(), None),
                Outcome::Fail { observed, reason } => (observed.clone(), Some(reason.as_str())),
                Outcome::Skip { reason } => ("not proven".to_owned(), Some(reason.as_str())),
            };
            // The `write!` result is discarded: writing into a `String` cannot
            // fail, and a runner must not turn that into an error path.
            let _ = write!(
                out,
                "{tag} {:>2} {} {}  (expected={} observed={observed}",
                line.number, line.invariant, line.expected, line.expected
            );
            if let Some(reason) = reason {
                let _ = write!(out, " reason={reason}");
            }
            out.push_str(")\n");
        }
        out.push_str(&self.summary());
        out.push('\n');
        out
    }

    /// One line: how many ran, how many skipped, how many failed, and the exit.
    #[must_use]
    pub fn summary(&self) -> String {
        let cleanup = if self.cleanup.is_empty() {
            String::new()
        } else {
            format!("; cleanup left {} container(s): {}", self.cleanup.len(), self.cleanup.join(", "))
        };
        format!(
            "engram-harness-testkit: {} ran, {} skipped ({} allowed, {} required), {} failed{} — exit {}",
            self.ran(),
            self.skipped(),
            self.allowed_skips(),
            self.required_skips(),
            self.failed(),
            cleanup,
            self.exit_code()
        )
    }

    /// The report as one JSON object, for `--json`.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        let checks: Vec<serde_json::Value> = self
            .lines
            .iter()
            .map(|line| {
                let (outcome, observed, reason) = match &line.outcome {
                    Outcome::Pass { observed } => ("pass", observed.clone(), None),
                    Outcome::Fail { observed, reason } => {
                        ("fail", observed.clone(), Some(reason.clone()))
                    }
                    Outcome::Skip { reason } => ("skip", "not proven".to_owned(), Some(reason.clone())),
                };
                json!({
                    "number": line.number,
                    "invariant": line.invariant,
                    "name": line.name,
                    "tier": line.tier.as_str(),
                    "outcome": outcome,
                    "expected": line.expected,
                    "observed": observed,
                    "reason": reason,
                })
            })
            .collect();
        json!({
            "checks": checks,
            "ran": self.ran(),
            "skipped": self.skipped(),
            "allowed_skips": self.allowed_skips(),
            "required_skips": self.required_skips(),
            "failed": self.failed(),
            "exit": self.exit_code(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(number: u8, tier: Tier, outcome: Outcome) -> Line {
        Line {
            number,
            name: "i-x",
            invariant: "I-x",
            tier,
            expected: "something",
            outcome,
        }
    }

    // invariant: I-10 — a planted failure is what makes the run exit non-zero.
    #[test]
    fn a_planted_failure_fails_the_run() {
        let report = Report::new(vec![
            line(1, Tier::Required, Outcome::pass("ok")),
            line(2, Tier::Required, Outcome::fail("wrong", "planted")),
        ]);
        assert_eq!(report.failed(), 1);
        assert_eq!(report.exit_code(), 1);
    }

    // invariant: I-10 — a skip is never a pass, and a required skip is a failure.
    #[test]
    fn a_required_skip_fails_the_run_but_an_allowed_skip_does_not() {
        let allowed = Report::new(vec![line(1, Tier::Engram, Outcome::skip("no image"))]);
        assert_eq!(allowed.exit_code(), 0);
        assert_eq!(allowed.ran(), 0);
        assert_eq!(allowed.allowed_skips(), 1);

        let required = Report::new(vec![line(1, Tier::Required, Outcome::skip("no daemon"))]);
        assert_eq!(required.exit_code(), 1);
        assert_eq!(required.required_skips(), 1);
    }

    #[test]
    fn every_line_names_expected_and_observed() {
        let report = Report::new(vec![
            line(1, Tier::Required, Outcome::pass("422")),
            line(2, Tier::Required, Outcome::fail("502", "wrong refusal")),
            line(3, Tier::Engram, Outcome::skip("no image")),
        ]);
        let rendered = report.render();
        assert!(rendered.contains("expected=something observed=422"));
        assert!(rendered.contains("reason=wrong refusal"));
        assert!(rendered.contains("reason=no image"));
        assert!(rendered.contains("engram-harness-testkit: 2 ran"));
    }
}
