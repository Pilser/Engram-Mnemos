//! The ten checks and the context they share.
//!
//! Every check returns a [`crate::Outcome`]. A check whose precondition is
//! missing returns `Fail`, never `Pass` and never a silent success: that is the
//! single rule this module is written around.
//!
//! The **expected observation for each check lives here**, once, in [`RULES`].
//! A check compares its measured tag against `context.expects(name)`, so
//! `--break` needs no special case in any body: it replaces the expected string
//! with one the harness cannot produce, the ordinary comparison fails, and the
//! evidence line shows both values.

mod daemon;
mod in_process;
mod keyless;
mod meta;
mod naming;
mod recording;
mod shutdown_check;
mod tier2;

use std::sync::Arc;

use crate::driver::{self, Driver};
use crate::report::{Line, Outcome, Report, Tier};

/// The `--break` names, in check order. `--break` accepts exactly these.
pub const CHECK_NAMES: [&str; 10] = [
    "i-1", "i-2", "i-3", "i-4", "i-5", "i-6", "i-7", "i-8", "i-9", "i-10",
];

/// One check's expectation: the tag a correct run produces, and the tag
/// `--break` plants. The planted value is chosen so no correct path can ever
/// emit it.
pub struct Rule {
    /// The `--break` name.
    pub name: &'static str,
    /// What a correct run measures.
    pub good: &'static str,
    /// What `--break` makes the check expect, so it goes red.
    pub planted: &'static str,
}

/// Every rule, in check order. This table is the contract the checks hold
/// themselves to.
pub const RULES: [Rule; 10] = [
    Rule {
        name: "i-1",
        good: "422 invalid_instance_id",
        planted: "200 created",
    },
    Rule {
        name: "i-2",
        good: "eng-550e8400e29b41d4a716446655440000",
        planted: "eng-WRONG",
    },
    Rule {
        name: "i-3",
        good: "409 instance_exists",
        planted: "201 created",
    },
    Rule {
        name: "i-4",
        good: "AlreadyExists",
        planted: "created twice",
    },
    Rule {
        name: "i-5",
        good: "Died exit_code=7",
        planted: "Timeout",
    },
    Rule {
        name: "i-6",
        good: "keys empty, bearer injected",
        planted: "key populated",
    },
    Rule {
        name: "i-7",
        good: "up=false",
        planted: "up=true",
    },
    Rule {
        name: "i-8",
        good: "status 5 keys, cli verbatim",
        planted: "status mirrored",
    },
    Rule {
        name: "i-9",
        good: "0 running, 0 sockets",
        planted: "2 running",
    },
    Rule {
        name: "i-10",
        good: "planted failure exits 1",
        planted: "planted failure exits 0",
    },
];

/// The rule for one check name.
#[must_use]
pub fn rule(name: &str) -> Rule {
    RULES
        .iter()
        .find(|rule| rule.name == name)
        .map(|rule| Rule {
            name: rule.name,
            good: rule.good,
            planted: rule.planted,
        })
        .unwrap_or(Rule {
            name: "unknown",
            good: "unknown",
            planted: "unknown",
        })
}

/// Everything a check needs, prepared once so a setup failure is shared and
/// named rather than repeated per check.
pub struct Context {
    /// The daemon driver, or `None` with `driver_error` set.
    pub driver: Option<Arc<Driver>>,
    /// Why the driver is absent. Daemon-backed checks report this as a `FAIL`.
    pub driver_error: Option<String>,
    /// The image whose payload does not matter.
    pub image: String,
    /// Why the Tier-2 checks cannot run, or `None` when they can.
    pub tier2_error: Option<String>,
    /// `--portal <url>`, when given.
    pub portal: Option<String>,
    /// `--break <name>`: the one check that must go red on purpose.
    pub broken: Option<String>,
}

impl Context {
    /// Connect the daemon and probe the Engram image.
    ///
    /// A missing daemon is captured, not fatal: `run_all` still runs the
    /// in-process checks, and each daemon-backed check reports the reason as its
    /// own failure.
    pub async fn prepare(portal: Option<String>, broken: Option<String>) -> Self {
        let image = driver::test_image();
        let (driver, driver_error) = match Driver::connect(image.clone()).await {
            Ok(driver) => (Some(Arc::new(driver)), None),
            Err(error) => (None, Some(error)),
        };

        let tier2_error = match &portal {
            None => Some(
                "no --portal <url> was given, so there is no live harness to drive".to_owned(),
            ),
            Some(_) => {
                let engram = driver::engram_image();
                match &driver {
                    None => Some(format!(
                        "ENGRAM_HARNESS_IMAGE={engram} cannot be probed: the daemon is unavailable"
                    )),
                    Some(driver) => {
                        if driver.image_present(&engram).await {
                            None
                        } else {
                            Some(format!(
                                "ENGRAM_HARNESS_IMAGE={engram} is not present locally; \
                                 build it or set ENGRAM_HARNESS_IMAGE to a real Engram image"
                            ))
                        }
                    }
                }
            }
        };

        Self {
            driver,
            driver_error,
            image,
            tier2_error,
            portal,
            broken,
        }
    }

    /// The driver, or the named reason it is absent.
    ///
    /// # Errors
    /// `docker_unavailable: ...` describing the connect failure.
    pub fn driver(&self) -> Result<&Driver, String> {
        match (&self.driver, &self.driver_error) {
            (Some(driver), _) => Ok(driver.as_ref()),
            (None, Some(error)) => Err(error.clone()),
            (None, None) => Err("docker_unavailable: the driver was never prepared".to_owned()),
        }
    }

    /// Whether `--break` named this check.
    #[must_use]
    pub fn is_broken(&self, name: &str) -> bool {
        self.broken.as_deref() == Some(name)
    }

    /// The expectation to compare against: the good tag, or the planted one
    /// under `--break`.
    #[must_use]
    pub fn expects(&self, name: &str) -> &'static str {
        let rule = rule(name);
        if self.is_broken(name) {
            rule.planted
        } else {
            rule.good
        }
    }
}

/// Build one report line. `expected` is what the check compared against, so a
/// broken run prints the planted expectation next to what it measured.
fn line(
    number: u8,
    invariant: &'static str,
    tier: Tier,
    context: &Context,
    outcome: Outcome,
) -> Line {
    let name = CHECK_NAMES[usize::from(number.saturating_sub(1))];
    Line {
        number,
        name,
        invariant,
        tier,
        expected: context.expects(name),
        outcome,
    }
}

/// Run all ten checks in order. No short circuit: every check runs, whatever the
/// others found, and the ledger is drained afterwards.
pub async fn run_all(context: &Context) -> Report {
    let mut lines = Vec::with_capacity(10);

    lines.push(line(
        1,
        "I-1",
        Tier::Required,
        context,
        in_process::invalid_instance_id(context).await,
    ));
    lines.push(line(
        2,
        "I-2",
        Tier::Required,
        context,
        naming::one_name(context).await,
    ));
    lines.push(line(
        3,
        "I-3",
        Tier::Required,
        context,
        daemon::duplicate_create(context).await,
    ));
    lines.push(line(
        4,
        "I-4",
        Tier::Required,
        context,
        daemon::second_writer_refused(context).await,
    ));
    lines.push(line(
        5,
        "I-5",
        Tier::Required,
        context,
        daemon::boot_death_reports_exit(context).await,
    ));
    lines.push(line(
        6,
        "I-6",
        Tier::Required,
        context,
        keyless::no_key_in_container(context).await,
    ));
    lines.push(line(
        7,
        "I-7",
        Tier::Required,
        context,
        in_process::refusing_socket_is_not_up(context).await,
    ));
    lines.push(line(
        8,
        "I-8",
        Tier::Engram,
        context,
        tier2::rebuilt_vs_verbatim(context).await,
    ));
    lines.push(line(
        9,
        "I-9",
        Tier::Required,
        context,
        shutdown_check::nothing_left_running(context).await,
    ));
    lines.push(line(
        10,
        "I-10",
        Tier::Required,
        context,
        meta::a_planted_failure_fails_the_run(context),
    ));

    let mut report = Report::new(lines);
    if let Ok(driver) = context.driver() {
        report.set_cleanup(driver.drain().await);
    }
    report
}
