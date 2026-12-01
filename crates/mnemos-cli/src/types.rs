use mnemos_core::EngramId;

/// One chunk of a document, in reading order.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FeedChunk {
    #[serde(rename = "$id")]
    pub engram_id: EngramId,
    #[serde(default)]
    pub episode_raw: String,
    pub chunk_ord: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_pos: Option<i64>,
}

/// One quarantined engram for `engram domain review`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DomainReview {
    pub engram_id: EngramId,
    /// No router answer was persisted when the gateway was unavailable; the
    /// string is present so a future routed store can fill it without a
    /// schema change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_guess: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    pub preview: String,
}

/// `engram document info` view, including the crash-resume fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DocumentInfo {
    pub document_id: u64,
    pub title: String,
    pub chunk_count: i64,
    /// Reconciled append position: never stale after a lost tail write.
    pub next_ord: i64,
    pub tail_id: Option<u64>,
    pub domain: String,
    /// Missing `chunk_ord` values in `0..next_ord`.
    pub ord_gaps: Vec<i64>,
}

/// One edge as seen from a node. Two `AttachedTo` edges between the same pair
/// of nodes are distinguishable only by `edge_id`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EdgeInfo {
    pub edge_id: u64,
    pub from: u64,
    pub to: u64,
    pub label: String,
}

/// Result of [`Cli::link`]. `already` is true when an identical edge existed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LinkOutcome {
    pub linked: bool,
    pub already: bool,
    pub edge_id: Option<u64>,
}

/// Result of [`Cli::update`]. `reembedded` is an honest cost signal: no
/// embedding call happens in this crate, but `true` means the changed fields
/// are part of the embedded text and the caller should re-embed once.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateOutcome {
    pub updated: bool,
    pub reembedded: bool,
}

/// Result of [`Cli::forget`]. A refusal never leaves a half-deleted CAS file:
/// `refused` explains why bytes were kept after the graph node was dropped.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForgetOutcome {
    pub deleted: bool,
    pub bytes_deleted: bool,
    pub refused: Option<String>,
}

/// Node an [`Cli::update`] patch applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateTarget {
    Artifact(u64),
    Document(u64),
    Engram(u64),
}

/// Fields an [`Cli::update`] patch may change. `None` means "leave alone".
#[derive(Debug, Clone, Default)]
pub struct UpdatePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub domain: Option<String>,
    pub tags: Option<Vec<String>>,
}

/// Node an [`Cli::forget`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgetTarget {
    Engram(u64),
    Document(u64),
    Artifact(u64),
}

/// Blast-radius switches for [`Cli::forget`]. `force` overrides refusals but
/// never turns a byte deletion on by itself — `delete_bytes` is the opt-in.
#[derive(Debug, Clone, Copy, Default)]
pub struct ForgetOptions {
    /// Document: also drop the `HasChunk` targets, not just the edges.
    ///
    /// Ignored for documents now: a soft forget that leaves the chunk engrams
    /// behind removes the container and leaves the text fully recallable, which
    /// is not forgetting. Kept so the flag's meaning cannot drift silently.
    pub hard: bool,
    /// Artifact: delete the CAS file when it is not shared.
    pub delete_bytes: bool,
    /// Override refusals (e.g. delete bytes even when the sha is shared).
    pub force: bool,
}

/// Schema version written into the index stamp by `mnemos-app`.
///
/// Bump when the index set in [`index_specs`] changes so first boot re-runs
/// setup (which is idempotent server-side).
pub const INDEX_VERSION: u32 = 2;

/// Outcome of [`Cli::ensure_indexes`], exposed so `setup`/`status` can show
/// what actually changed without querying the database.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexReport {
    /// Index schema version that was applied.
    pub version: u32,
    /// Names (`Label.property`) the server reported as newly created.
    pub created: Vec<String>,
    /// Names the server reported as already present.
    pub present: Vec<String>,
}
