use mnemos_artifacts::ArtifactRegistry;
use mnemos_consolidation::ConsolidationPipeline;
use mnemos_contradiction::ContradictionDetector;
use mnemos_core::{MnemosError, Result};
use mnemos_ingestion::IngestionPipeline;
use mnemos_mitosis::MitosisSplitter;
use mnemos_retrieval::RetrievalPipeline;
use mnemos_storage::Storage;
use tokio::sync::Mutex;

/// Unified CLI facade over all memory pipelines.
pub struct Cli {
    pub(crate) ingestion: IngestionPipeline,
    pub(crate) retrieval: Mutex<RetrievalPipeline>,
    pub(crate) consolidation: ConsolidationPipeline,
    pub(crate) storage: Storage,
    /// CAS root for `forget artifact --delete-bytes`; `None` until configured
    /// by the binary via [`Cli::with_artifact_dir`].
    pub(crate) artifact_dir: Option<std::path::PathBuf>,
    /// Optional contradiction detector for protocol flows.
    ///
    /// `None` by default; set via
    /// [`Cli::with_contradiction_detector`]. The detector is stored but not
    /// currently consulted by [`Cli`] itself: `contradiction_check` needs an
    /// embedder plus a detector plus storage-backed vector search, which
    /// [`Cli`] does not own (its embedder lives inside the ingestion and
    /// retrieval pipelines). That check is therefore implemented in the
    /// `mnemos-mcp-protocol` crate, which owns all three. This field exists
    /// so a detector handle can travel with the facade for future use.
    pub(crate) detector: Option<ContradictionDetector>,
    /// Artifact registry for `attach` / `find`; `None` until configured by
    /// the binary via [`Cli::with_artifact_registry`]. Calls made without it
    /// fail with a reason instead of pretending nothing was found.
    pub(crate) artifacts: Option<ArtifactRegistry>,
    /// Optional mitosis splitter for aggressive consolidation.
    pub(crate) mitosis: Option<MitosisSplitter>,
    /// Last-seen `source_count` per concept id. A concept whose count hasn't
    /// grown since the previous aggressive cycle is skipped (no new engrams →
    /// no new clusters, identities, or contradictions to find), so steady-state
    /// 24/7 cycles cost ~zero LLM calls. Lives only while the daemon lives.
    pub(crate) seen_source_counts: Mutex<std::collections::HashMap<u64, i64>>,
    /// Concept ids already crystallized into identities this daemon lifetime.
    /// Prevents duplicate `Identity` nodes when a concept stays overloaded
    /// across cycles (its count keeps growing but it needs only one trait).
    pub(crate) crystallized: Mutex<std::collections::HashSet<u64>>,
}

impl Cli {
    /// Assemble the facade from its pipelines and a stats [`Storage`]
    /// handle. `retrieval` is wrapped in an async [`Mutex`] because
    /// [`RetrievalPipeline::recall`] and [`RetrievalPipeline::reward`] take
    /// `&mut self`.
    #[must_use]
    pub fn new(
        ingestion: IngestionPipeline,
        retrieval: RetrievalPipeline,
        consolidation: ConsolidationPipeline,
        storage: Storage,
    ) -> Self {
        Self {
            ingestion,
            retrieval: Mutex::new(retrieval),
            consolidation,
            storage,
            artifact_dir: None,
            detector: None,
            artifacts: None,
            mitosis: None,
            seen_source_counts: Mutex::new(std::collections::HashMap::new()),
            crystallized: Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// Set the CAS root used by [`Cli::forget`] for `--delete-bytes`.
    ///
    /// The binary passes `config.artifacts.effective_dir(&config.storage)`,
    /// which honours a custom `MNEMOS_ARTIFACTS_DIR`. Without this builder,
    /// byte deletion refuses with a reason instead of guessing a path.
    #[must_use]
    pub fn with_artifact_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.artifact_dir = Some(dir);
        self
    }

    /// Attach a [`ContradictionDetector`] to the facade (builder style).
    ///
    /// Stored for future protocol flows; no existing method changes
    /// behaviour when it is present.
    #[must_use]
    pub fn with_contradiction_detector(mut self, d: ContradictionDetector) -> Self {
        self.detector = Some(d);
        self
    }

    /// Attach an [`ArtifactRegistry`] to the facade (builder style).
    ///
    /// Without it, [`Cli::attach`] and [`Cli::find_artifacts`] return a
    /// storage error naming the missing registry: an empty result would be a
    /// lie about an unconfigured process. No existing method changes
    /// behaviour when it is present.
    #[must_use]
    pub fn with_artifact_registry(mut self, registry: ArtifactRegistry) -> Self {
        self.artifacts = Some(registry);
        self
    }

    /// Attach a [`MitosisSplitter`] for aggressive consolidation.
    #[must_use]
    pub fn with_mitosis_splitter(mut self, splitter: MitosisSplitter) -> Self {
        self.mitosis = Some(splitter);
        self
    }

    /// Send one already-built query and return its raw JSON response.
    pub(crate) async fn send(&self, request: helix_db::QueryRequest) -> Result<serde_json::Value> {
        self.send_retrying(request, 0).await
    }

    /// Send, retrying a **transaction conflict** a bounded number of times.
    ///
    /// The embedded engine surfaces a write conflict as an error, and every
    /// caller turned that into a hard failure: a burst of 8 parallel ingests
    /// on a cold daemon lost 3 of 8 with `transaction conflict`, and the caller
    /// could not safely retry because a partially-applied write looks identical
    /// to a clean failure. A conflict means the request was *aborted*, so
    /// resending it unchanged is safe -- which is exactly what
    /// `HelixError::is_conflict` documents.
    ///
    /// Only conflicts are retried. A validation or uniqueness error fails the
    /// same way every time and must not be looped.
    async fn send_retrying(
        &self,
        request: helix_db::QueryRequest,
        attempt: u32,
    ) -> Result<serde_json::Value> {
        const MAX_CONFLICT_RETRIES: u32 = 5;
        let mut last: Option<MnemosError> = None;
        for attempt_no in attempt..=MAX_CONFLICT_RETRIES.max(attempt) {
            match self.storage.client().query(request.clone()).send().await {
                Ok(value) => return Ok(value),
                Err(error) => {
                    // Match the variant, not a string: `HelixError` has no
                    // `code()` accessor (that is `RemoteError`'s), and embedded
                    // mode carries its code as a field.
                    let conflict = match &error {
                        helix_db::HelixError::EmbeddedError { code, details } => {
                            code.contains("transaction_conflict")
                                || details.contains("transaction conflict")
                        }
                        other => other
                            .to_string()
                            .to_ascii_lowercase()
                            .contains("transaction conflict"),
                    };
                    if !conflict || attempt_no >= MAX_CONFLICT_RETRIES {
                        return Err(storage_error(&error));
                    }
                    mnemos_telemetry::global().record(
                        "mnemos-cli",
                        "storage.conflict_retry",
                        true,
                        &format!("attempt={attempt_no}"),
                    );
                    // Jittered backoff: conflicts are contention, and identical
                    // sleeps re-collide.
                    let base = 5u64 << attempt_no.min(4);
                    tokio::time::sleep(std::time::Duration::from_millis(base)).await;
                    last = Some(storage_error(&error));
                }
            }
        }
        Err(last.unwrap_or_else(|| MnemosError::Storage("retry exhausted".to_string())))
    }
}

/// Convert a public `u64` id to the `i64` the `#[query]` macro accepts.
pub(crate) fn to_i64(id: u64, what: &str) -> Result<i64> {
    i64::try_from(id).map_err(|_| MnemosError::Storage(format!("{what} overflow: {id}")))
}

pub(crate) fn storage_error<E: std::fmt::Display>(error: E) -> MnemosError {
    MnemosError::Storage(error.to_string())
}
