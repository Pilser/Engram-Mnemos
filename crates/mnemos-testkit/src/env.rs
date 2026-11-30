//! Process-wide test isolation: keep every optional file sink out of the repo.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Once;

static ENV_ONCE: Once = Once::new();
static PATH_SEQ: AtomicU64 = AtomicU64::new(0);

/// A unique name for a database, temp dir or feedback file.
pub(crate) fn unique_name(label: &str) -> String {
    format!(
        "mnemos-test-{}-{label}-{}",
        std::process::id(),
        PATH_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// Redirect the optional file sinks that default to `./data/helix`.
///
/// `mnemos-telemetry::global`, `RetrievalPipeline` and the recall feedback log
/// all read their paths from env. Set them once, before any of those globals
/// initialises, so an invariant test never writes into a developer's store.
pub(crate) fn isolate_env() {
    ENV_ONCE.call_once(|| {
        let root = std::env::temp_dir().join(unique_name("env"));
        if let Err(error) = std::fs::create_dir_all(&root) {
            panic!("cannot create test env dir {}: {error}", root.display());
        }
        std::env::set_var("MNEMOS_TELEMETRY", "0");
        std::env::set_var("MNEMOS_TELEMETRY_DIR", root.join("telemetry"));
        std::env::set_var("MNEMOS_FEEDBACK_LOG", root.join("feedback.jsonl"));
        std::env::set_var("MNEMOS_WEIGHTS_FILE", root.join("weights.json"));
        std::env::set_var("MNEMOS_RERANKER_MODEL", root.join("reranker.json"));
        std::env::set_var("MNEMOS_RERANKER_SEED", root.join("no-seed.json"));
        std::env::set_var("MNEMOS_DECISION_ENABLED", "0");
    });
}

/// A private directory under the OS temp dir, removed on drop.
pub struct TestDir(PathBuf);

impl TestDir {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Create a unique empty directory for one test's CAS or fixture files.
///
/// # Panics
///
/// Panics when the OS temp dir cannot be written.
#[must_use]
pub fn temp_dir(label: &str) -> TestDir {
    let path = std::env::temp_dir().join(unique_name(label));
    std::fs::create_dir_all(&path).unwrap_or_else(|error| {
        panic!("cannot create test dir {}: {error}", path.display())
    });
    TestDir(path)
}
