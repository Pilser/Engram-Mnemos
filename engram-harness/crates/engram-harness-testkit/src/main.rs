//! `engram-harness-testkit` — the verification runner.
//!
//! ```text
//! engram-harness-testkit [--portal <url>] [--break <check-name>] [--json]
//!
//!   --portal <url>    drive a live harness for the Tier-2 checks; without it
//!                     they report SKIP with a reason and never a pass
//!   --break <name>    plant a failure in one check, so you can watch it go red
//!   --json            emit the report as one JSON object instead of lines
//! ```
//!
//! Exit codes:
//!
//! * `0` — every required check ran and passed (Tier-2 skips permitted);
//! * `1` — a check failed, or a required check did not run;
//! * `2` — usage error.
//!
//! There is no path from a setup failure to a green run: a check whose
//! precondition is missing reports `FAIL` with that reason, and the exit code
//! follows.

use std::process::ExitCode;

use engram_harness_testkit::{run_all, Context, CHECK_NAMES};

/// The usage text. Angle brackets rather than quotes inside the string: a `...`
/// inside a literal parses as a range operator.
const USAGE: &str = "\
engram-harness-testkit — prove the harness invariants against a real daemon

USAGE:
    engram-harness-testkit [--portal URL] [--break CHECK] [--json]

FLAGS:
    --portal URL    drive a live harness for the Tier-2 checks
    --break CHECK   plant a failure in one check (see CHECK below)
    --json          print one JSON report object
    --help          print this text

CHECKS:
    i-1   I-1   invalid external id is 422, Docker never invoked
    i-2   I-2   one id derives one container name
    i-3   I-3   duplicate create is 409 and the live row is unchanged
    i-4   I-4   a second writer on a live data root is refused
    i-5   I-5   a boot death reports Died with its exit code
    i-6   I-6   no provider key is readable inside a container
    i-7   I-7   a refusing socket is never up:true
    i-8   I-8   status is rebuilt, opaque routes are verbatim (needs --portal)
    i-9   I-9   shutdown leaves no container and no socket
    i-10  I-10  a planted failure makes the run exit non-zero

EXIT:
    0  every required check ran and passed
    1  a check failed, or a required check did not run
    2  usage error
";

/// What the command line asked for.
enum Command {
    /// Run the checks.
    Run {
        /// `--portal <url>`.
        portal: Option<String>,
        /// `--break <check>`.
        broken: Option<String>,
        /// `--json`.
        json: bool,
    },
    /// Print usage and exit zero.
    Help,
    /// Print a message and usage, then exit two.
    Invalid(String),
}

/// Parse the arguments. No clap: three flags do not justify a dependency.
fn parse_args(args: &[String]) -> Command {
    let mut portal = None;
    let mut broken = None;
    let mut json = false;
    let mut rest = args.iter().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-h" | "--help" => return Command::Help,
            "--json" => json = true,
            "--portal" => match rest.next() {
                Some(value) => portal = Some(value.trim_end_matches('/').to_owned()),
                None => return Command::Invalid("--portal needs a URL".to_owned()),
            },
            "--break" => match rest.next() {
                Some(value) => {
                    if !CHECK_NAMES.contains(&value.as_str()) {
                        return Command::Invalid(format!(
                            "--break {value:?} is not one of {}",
                            CHECK_NAMES.join(", ")
                        ));
                    }
                    broken = Some(value.clone());
                }
                None => {
                    return Command::Invalid(format!(
                        "--break needs a check name: {}",
                        CHECK_NAMES.join(", ")
                    ))
                }
            },
            other => return Command::Invalid(format!("unknown argument {other:?}")),
        }
    }
    Command::Run {
        portal,
        broken,
        json,
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let (portal, broken, json) = match parse_args(&args) {
        Command::Help => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Command::Invalid(message) => {
            eprintln!("engram-harness-testkit: error: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
        Command::Run {
            portal,
            broken,
            json,
        } => (portal, broken, json),
    };

    let context = Context::prepare(portal, broken).await;
    let report = run_all(&context).await;

    if json {
        match serde_json::to_string_pretty(&report.to_json()) {
            Ok(rendered) => println!("{rendered}"),
            Err(error) => eprintln!("engram-harness-testkit: cannot render JSON: {error}"),
        }
    } else {
        print!("{}", report.render());
    }

    ExitCode::from(report.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(values: &[&str]) -> Vec<String> {
        std::iter::once("engram-harness-testkit")
            .chain(values.iter().copied())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn defaults_to_a_plain_run() {
        match parse_args(&argv(&[])) {
            Command::Run {
                portal,
                broken,
                json,
            } => {
                assert!(portal.is_none());
                assert!(broken.is_none());
                assert!(!json);
            }
            _ => panic!("expected a run"),
        }
    }

    #[test]
    fn accepts_all_three_flags() {
        match parse_args(&argv(&["--portal", "http://127.0.0.1:8787/", "--break", "i-5", "--json"])) {
            Command::Run {
                portal,
                broken,
                json,
            } => {
                assert_eq!(portal.as_deref(), Some("http://127.0.0.1:8787"));
                assert_eq!(broken.as_deref(), Some("i-5"));
                assert!(json);
            }
            _ => panic!("expected a run"),
        }
    }

    // invariant: I-10 — an unknown --break name is a usage error, not a silent
    // green run with nothing broken.
    #[test]
    fn refuses_an_unknown_break_name() {
        assert!(matches!(
            parse_args(&argv(&["--break", "i-99"])),
            Command::Invalid(_)
        ));
        assert!(matches!(
            parse_args(&argv(&["--break"])),
            Command::Invalid(_)
        ));
    }

    #[test]
    fn every_check_name_is_breakable() {
        // The runner's `--break` list and the checks must not drift.
        for name in CHECK_NAMES {
            assert!(matches!(
                parse_args(&argv(&["--break", name])),
                Command::Run { broken: Some(_), .. }
            ));
        }
    }
}
