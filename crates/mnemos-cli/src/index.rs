use helix_db::dsl::prelude::*;
use mnemos_core::{MnemosError, Result};
use mnemos_storage::Storage;

use crate::types::{IndexReport, INDEX_VERSION};
use crate::Cli;

/// Current UTC time in RFC 3339 form.
///
/// Lives here because `chrono` is already a dependency of this crate; keeping
/// the stamp writer in `mnemos-app` dependency-free avoids adding a new dep.
#[must_use]
pub fn rfc3339_now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Build one index-creation request in plain Rust.
///
/// The `#[query]` macro is deliberately NOT used here: its codegen only
/// accepts `bool/i64/f64/String/Vec` params and has no `IndexSpec` /
/// `NonZeroUsize` conversion, while the index dimension is a runtime value
/// from env (`LlmConfig::embedding_dim`). `QueryRequest::write` +
/// `set_query_name` produce the identical request shape. Idempotent
/// server-side (`create_index_if_not_exists`).
pub(crate) fn create_index_request(spec: IndexSpec, name: &'static str) -> helix_db::QueryRequest {
    let batch = write_batch()
        .var_as("index", g().create_index_if_not_exists(spec))
        .returning(["index"]);
    let mut request = helix_db::QueryRequest::write(batch);
    request.set_query_name(name);
    request
}

/// Every index the engine needs, in the documented order.
///
/// `Concept.name` and `Concept.domain` are deliberately two single-property
/// equality indexes: this SDK has no composite index.
pub(crate) fn index_specs(dim: std::num::NonZeroUsize) -> Vec<(IndexSpec, &'static str)> {
    vec![
        (
            IndexSpec::node_vector(
                "Engram",
                "embedding",
                dim,
                VectorDistanceMetric::Cosine,
                None::<&str>,
            ),
            "Engram.embedding",
        ),
        (
            IndexSpec::node_equality("Engram", "domain"),
            "Engram.domain",
        ),
        (
            IndexSpec::node_equality("Engram", "document_id"),
            "Engram.document_id",
        ),
        (
            IndexSpec::node_equality("Engram", "seq_ord"),
            "Engram.seq_ord",
        ),
        (
            IndexSpec::node_vector(
                "Artifact",
                "embedding",
                dim,
                VectorDistanceMetric::Cosine,
                None::<&str>,
            ),
            "Artifact.embedding",
        ),
        (
            IndexSpec::node_text("Artifact", "description", None::<&str>),
            "Artifact.description",
        ),
        (
            IndexSpec::node_equality("Artifact", "sha256"),
            "Artifact.sha256",
        ),
        (
            IndexSpec::node_equality("Artifact", "domain"),
            "Artifact.domain",
        ),
        (IndexSpec::node_equality("Concept", "name"), "Concept.name"),
        (
            IndexSpec::node_equality("Concept", "domain"),
            "Concept.domain",
        ),
    ]
}

/// Whether one index call converged on an index that was already active.
///
/// Unknown response shapes are counted as `created`: the call succeeded and
/// this only affects the human-readable report, never correctness.
pub(crate) fn index_was_present(response: &serde_json::Value) -> bool {
    let receipt = response.get("index").unwrap_or(response);
    let receipt = match receipt {
        serde_json::Value::Array(items) => items.first().unwrap_or(receipt),
        other => other,
    };
    match serde_json::from_value::<helix_db::IndexDdlReceipt>(receipt.clone()) {
        Ok(helix_db::IndexDdlReceipt::AlreadyActive { .. }) => true,
        Ok(_) => false,
        Err(_) => receipt
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind == "already_active"),
    }
}

/// Names of every index in [`index_specs`], in setup order.
///
/// Exposed so the hermetic test harness can assert index completeness against
/// the same list production uses, not a copy that can drift.
#[must_use]
pub fn index_names() -> Vec<&'static str> {
    let dim = std::num::NonZeroUsize::new(1).expect("1 is nonzero");
    index_specs(dim)
        .into_iter()
        .map(|(_, name)| name)
        .collect()
}

/// How long one index build may take before setup reports failure.
///
/// Matches the upstream contract tests: an in-memory build of an empty store is
/// immediate, so a build that has not activated in this window is stuck rather
/// than slow.
const INDEX_ACTIVATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The operation ID a CREATE request was accepted under, if it was accepted.
///
/// `create_index_if_not_exists` is **asynchronous**: a fresh index comes back as
/// `{"kind":"accepted","operation_id":…}` and is not queryable until a
/// background lifecycle worker finishes building it. Treating `accepted` as
/// "ready" is a race — the first read of that index fails with
/// `index_not_found`. Only `already_active` means the index can be used now.
///
/// `existing_operation` (a converged request against a build already in flight)
/// needs the same wait; it is not evidence that the index is live.
fn pending_operation_id(response: &serde_json::Value) -> Option<String> {
    let receipt = response.get("index").unwrap_or(response);
    let receipt = match receipt {
        serde_json::Value::Array(items) => items.first().unwrap_or(receipt),
        other => other,
    };
    match receipt.get("kind").and_then(serde_json::Value::as_str) {
        Some("accepted" | "existing_operation") => receipt
            .get("operation_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        _ => None,
    }
}

/// Block until one accepted index operation has activated.
///
/// Polls `get_index_operation`, the same surface Helix's own contract tests use.
/// Returns `Err` when the build reaches a terminal non-success state or stops
/// making progress, so a caller never proceeds against a half-built index.
async fn await_index_activated(storage: &Storage, operation_id: &str, name: &str) -> Result<()> {
    let deadline = std::time::Instant::now() + INDEX_ACTIVATION_TIMEOUT;
    // Back off from a yield to 10 ms. A tight 2 ms poll for ten indexes means
    // thousands of status round-trips against the same engine the builder is
    // using, which slows the build we are waiting on.
    let mut wait = std::time::Duration::from_millis(1);
    loop {
        let request = helix_db::QueryRequest::read(
            read_batch()
                .var_as("status", g().get_index_operation(operation_id))
                .returning(["status"]),
        );
        let response: serde_json::Value = storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(format!("{name}: index status: {e}")))?;
        // The bound name carries one row; tolerate a one-element list in case
        // the terminal is not folded by this engine build.
        let row = match response.get("status") {
            Some(serde_json::Value::Array(items)) => items.first().cloned(),
            Some(other) => Some(other.clone()),
            None => None,
        };
        let row = row.unwrap_or(serde_json::Value::Null);
        let state = row
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        match state {
            "succeeded" => return Ok(()),
            "queued" | "running" => {}
            "blocked" | "aborted" => {
                let detail = row
                    .get("blocker_code")
                    .or_else(|| row.get("message"))
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                return Err(MnemosError::Storage(format!(
                    "{name}: index build {state} ({detail})"
                )));
            }
            other => {
                return Err(MnemosError::Storage(format!(
                    "{name}: unexpected index operation state {other:?}"
                )));
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(MnemosError::Storage(format!(
                "{name}: index did not activate within {INDEX_ACTIVATION_TIMEOUT:?}"
            )));
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(std::time::Duration::from_millis(10));
    }
}

/// Create all ten indexes on `storage` (one-time / upgrade setup).
///
/// This is the storage-only setup path shared by [`Cli::ensure_indexes`] and
/// `mnemos-testkit`: a test store gets the same indexes as production.
///
/// # Errors
///
/// Returns [`MnemosError::Storage`] naming the failed index when a vector
/// index fails, or listing every non-vector index that failed.
pub async fn ensure_indexes(storage: &Storage, dim: std::num::NonZeroUsize) -> Result<IndexReport> {
    let start = std::time::Instant::now();
    let mut report = IndexReport {
        version: INDEX_VERSION,
        created: Vec::new(),
        present: Vec::new(),
    };
    let mut failures: Vec<String> = Vec::new();

    for (spec, name) in index_specs(dim) {
        let is_vector = matches!(&spec, IndexSpec::NodeVector { .. });
        let request = create_index_request(spec, name);
        let response: serde_json::Value = match storage.client().query(request).send().await {
            Ok(response) => response,
            Err(error) => {
                let detail = format!("{name}: {error}");
                if is_vector {
                    let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                    mnemos_telemetry::global().record_with_latency(
                        "mnemos-cli",
                        "ensure_indexes",
                        false,
                        &detail,
                        ms,
                    );
                    return Err(MnemosError::Storage(format!(
                        "index setup failed for {detail}; recall cannot work without the vector index"
                    )));
                }
                failures.push(detail);
                continue;
            }
        };
        if index_was_present(&response) {
            report.present.push(name.to_string());
            continue;
        }
        // Accepted is not created: wait for the lifecycle worker to activate it,
        // or the first read of this index races the build.
        if let Some(operation_id) = pending_operation_id(&response) {
            await_index_activated(storage, &operation_id, name).await?;
        }
        report.created.push(name.to_string());
    }

    let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    if failures.is_empty() {
        mnemos_telemetry::global().record_with_latency(
            "mnemos-cli",
            "ensure_indexes",
            true,
            &format!("dim={dim}"),
            ms,
        );
        Ok(report)
    } else {
        let detail = failures.join("; ");
        mnemos_telemetry::global().record_with_latency(
            "mnemos-cli",
            "ensure_indexes",
            false,
            &detail,
            ms,
        );
        Err(MnemosError::Storage(format!(
            "index setup failed for: {detail}"
        )))
    }
}

impl Cli {
    /// Create all ten indexes the engine needs (one-time / upgrade setup).
    ///
    /// Idempotent server-side (`create_index_if_not_exists`). Requests are
    /// sent sequentially because this SDK has no batch-wide index call. A
    /// vector-index failure is fatal — recall cannot work without it — while
    /// other failures are collected so the remaining indexes still get a
    /// chance to be created.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] naming the failed index when a vector
    /// index fails, or listing every non-vector index that failed.
    pub async fn ensure_indexes(&self, dim: std::num::NonZeroUsize) -> Result<IndexReport> {
        crate::index::ensure_indexes(&self.storage, dim).await
    }

    /// Thin wrapper around [`Cli::ensure_indexes`], kept for the `/setup`
    /// HTTP route and the `engram setup` command.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when `dimension` is 0 or index setup
    /// fails.
    pub async fn setup_vector_index(&self, dimension: usize) -> Result<String> {
        let start = std::time::Instant::now();
        let dim = match std::num::NonZeroUsize::new(dimension) {
            Some(dim) => dim,
            None => {
                let error = format!("dimension must be > 0: {dimension}");
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-cli",
                    "setup_vector_index",
                    false,
                    &error,
                    0,
                );
                return Err(MnemosError::Storage(error));
            }
        };
        match self.ensure_indexes(dim).await {
            Ok(report) => {
                let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-cli",
                    "setup_vector_index",
                    true,
                    &format!("dimension={dimension}"),
                    ms,
                );
                Ok(format!(
                    "indexes v{} (dim {dimension}): created=[{}] present=[{}]",
                    report.version,
                    report.created.join(", "),
                    report.present.join(", "),
                ))
            }
            Err(error) => {
                let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-cli",
                    "setup_vector_index",
                    false,
                    &error.to_string(),
                    ms,
                );
                Err(error)
            }
        }
    }
}
