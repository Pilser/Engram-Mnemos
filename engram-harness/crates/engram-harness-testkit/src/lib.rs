//! WP-H07 — the verification harness.
//!
//! Ten checks, one per invariant, and a runner whose exit code is the verdict.
//! The design constraint that shapes every file here: **a check that did not run
//! is not a pass**. Setup failure is a `FAIL` for each check that depends on it,
//! and the only permitted skip is a Tier-2 check whose Engram image is absent —
//! and that skip is reported as a skip, never folded into a pass count.
//!
//! Tiering (the honest split, see `deploy/test/README.md`):
//!
//! * **Tier 1** — really runs here, against the real Docker daemon or against
//!   pure code: checks 1-7, 9, 10.
//! * **Tier 2** — needs a live Engram instance behind a portal (`--portal`):
//!   check 8.
//!
//! There is no fake `docker` binary and no stub HTTP server standing in for
//! Engram. Container claims come from containers; relay claims come from a live
//! harness.

mod checks;
mod driver;
mod report;
mod support;

pub use checks::{run_all, Context, CHECK_NAMES};
pub use driver::{engram_image, test_image, Driver};
pub use report::{Line, Outcome, Report, Tier};
pub use support::{
    credential_violations, env_pairs, missing_keys, top_level_keys, unique_id, TempDir,
};
