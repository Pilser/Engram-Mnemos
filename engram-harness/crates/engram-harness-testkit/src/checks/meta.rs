//! Check 10 — `I-10`, the meta-check.
//!
//! Every other check in this harness can be made red by `--break`. That is a
//! claim about the *checks*; this one is the claim about the **runner**: a
//! planted failure must change the process exit code. Without it the whole file
//! can silently become decorative, which is exactly what happened in the prior
//! art this WP is written against.
//!
//! It is deliberately in-process and dependency-free: it builds two reports that
//! differ in exactly one planted `Fail`, and asserts the exit codes differ. No
//! daemon, no socket, no env.

use crate::report::{Line, Outcome, Report, Tier};

use super::Context;

/// Check 10.
// invariant: I-10 — a planted failing check makes the run exit non-zero.
pub fn a_planted_failure_fails_the_run(context: &Context) -> Outcome {
    // The control: every check passed.
    let clean = Report::new(vec![
        row(1, Outcome::pass("422 invalid_instance_id")),
        row(2, Outcome::pass("one name")),
    ]);
    // The experiment: one check planted red, nothing else changed.
    let planted = Report::new(vec![
        row(1, Outcome::pass("422 invalid_instance_id")),
        row(2, Outcome::fail("200 created", "planted: the duplicate was accepted")),
    ]);

    let clean_exit = clean.exit_code();
    let planted_exit = planted.exit_code();
    let observed = format!(
        "clean_exit={clean_exit} planted_exit={planted_exit} planted_failed={}",
        planted.failed()
    );

    let wanted = context.expects("i-10");
    let tag = if clean_exit == 0 && planted_exit == 1 {
        "planted failure exits 1"
    } else if clean_exit == 0 && planted_exit == 0 {
        "planted failure exits 0"
    } else {
        "unexpected exit codes"
    };
    if tag != wanted {
        return Outcome::fail(
            observed,
            format!(
                "expected {wanted}; a report with {} failures must exit 1",
                planted.failed()
            ),
        );
    }
    if clean_exit != 0 {
        return Outcome::fail(
            observed,
            "a report with no failure and no skip must exit 0, or every green run is suspect",
        );
    }
    if planted_exit != 1 {
        return Outcome::fail(
            observed,
            "a report with a failure must exit 1; the runner cannot report a pass",
        );
    }
    // A required skip is a failure too: that is the *other* half of the rule,
    // and the one that made the prior art print a false all-green.
    let skipped = Report::new(vec![row(3, Outcome::skip("the daemon was missing"))]);
    if skipped.exit_code() != 1 {
        return Outcome::fail(
            format!("{observed} required_skip_exit={}", skipped.exit_code()),
            "a required check that did not run must exit 1, not 0",
        );
    }

    Outcome::pass(observed)
}

/// One synthetic row, so the report shape is the real one.
fn row(number: u8, outcome: Outcome) -> Line {
    Line {
        number,
        name: "planted",
        invariant: "I-10",
        tier: Tier::Required,
        expected: "planted",
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(broken: Option<&str>) -> Context {
        Context {
            driver: None,
            driver_error: None,
            image: "engram:test".to_owned(),
            tier2_error: None,
            portal: None,
            broken: broken.map(str::to_owned),
        }
    }

    // invariant: I-10 — the meta-check passes on a runner that fails a failure.
    #[test]
    fn the_meta_check_passes() {
        assert!(matches!(
            a_planted_failure_fails_the_run(&context(None)),
            Outcome::Pass { .. }
        ));
    }

    // invariant: I-10 — and it is itself fail-able under `--break`.
    #[test]
    fn the_meta_check_goes_red_when_broken() {
        match a_planted_failure_fails_the_run(&context(Some("i-10"))) {
            Outcome::Fail { observed, .. } => assert!(observed.contains("clean_exit=0")),
            other => panic!("expected a failure, got {other:?}"),
        }
    }
}
