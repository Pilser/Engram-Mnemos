//! Canonical domain types. Field names mirror `HelixDB` property names
//! from `__reference/AGI-Memory-Research/helixdb-embedded-schema.md`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Unique id for an engram node (`HelixDB` `$id`).
pub type EngramId = u64;
/// Unique id for a concept node.
pub type ConceptId = u64;
/// Unique id for an identity node.
pub type IdentityId = u64;

/// Memory kind stored in `Engram.engram_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EngramType {
    #[default]
    Episodic,
    Semantic,
    Procedural,
}

impl EngramType {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Episodic => "episodic",
            Self::Semantic => "semantic",
            Self::Procedural => "procedural",
        }
    }
}

/// Core memory unit. Embedding lives directly on the node
/// (no separate vector node — see vector-direct-vs-separate-node doc).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Engram {
    pub id: Option<EngramId>,
    pub episode_raw: String,
    /// -1.0 (very negative) to +1.0 (very positive).
    pub emotional_charge: f64,
    /// 0.0 to 1.0.
    pub importance_score: f64,
    /// Ebbinghaus decay parameter.
    pub decay_rate: f64,
    pub activation_count: i64,
    pub timestamp: DateTime<Utc>,
    pub engram_type: EngramType,
    /// 0 = raw, 1 = compressed, 2 = crystallized.
    pub compression_level: i64,
    pub contradiction_flag: bool,
    /// 1536-dim embedding, stored directly on node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    // ---- order (§documents-artifacts-and-feed A2) ----
    /// First engram id of this sequential chain. None = not sequential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_head: Option<EngramId>,
    /// 0-based position in the chain. Fan-out siblings share a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_pos: Option<i64>,
    /// Global tie-break, monotonic with write order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_ord: Option<i64>,
    // ---- document membership (§05) ----
    /// Owning Document node id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    /// 0-based reading order inside the Document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_ord: Option<i64>,
    // ---- domains (§07) ----
    /// Domain slug; "shared" for legacy/unrouted rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// Knowledge concept linked from engrams via Recalls / `AbstractsTo`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Concept {
    pub id: Option<ConceptId>,
    pub name: String,
    pub confidence: f64,
    pub formation_date: DateTime<Utc>,
    pub source_count: i64,
    /// Optional centroid of recalling engrams' embeddings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    /// Domain slug. With domains enabled, identity is (domain, name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// Personality trait fed by Concept via Defines edges.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub id: Option<IdentityId>,
    #[serde(rename = "trait")]
    pub trait_name: String,
    pub value: f64,
    /// Resistance to change (0.0-1.0).
    pub stability: f64,
    pub last_updated: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
}

/// Concept extracted by LLM at ingestion time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedConcept {
    pub name: String,
    pub confidence: f64,
}

/// Candidate row returned from vector search, before CRR scoring.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngramCandidate {
    #[serde(rename = "$id")]
    pub id: EngramId,
    #[serde(default)]
    pub episode_raw: String,
    #[serde(default)]
    pub emotional_charge: f64,
    #[serde(default)]
    pub importance_score: f64,
    #[serde(default)]
    pub decay_rate: f64,
    #[serde(default)]
    pub activation_count: i64,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub engram_type: String,
    #[serde(default)]
    pub compression_level: i64,
    #[serde(default)]
    pub contradiction_flag: bool,
    /// Learned per-engram reward signal (updated by `reward`). Positive means
    /// the memory proved relevant when recalled; negative means it did not.
    /// This is an exponential moving average in `[-1, 1]`, decayed over time.
    #[serde(default)]
    pub reward_score: f64,
    /// Query embedding observed when `reward_score` was last updated. Used to
    /// gate the reward by context similarity, so a negative on one topic does
    /// not bury the memory for a different topic. Empty = ungated (global).
    #[serde(default)]
    pub reward_context: Vec<f32>,
    /// RFC3339 timestamp of the last reward update (for decay). Empty = none.
    #[serde(default)]
    pub reward_updated_at: String,
    #[serde(rename = "$distance", default)]
    pub distance: f64,
    #[serde(default)]
    pub seq_head: Option<EngramId>,
    #[serde(default)]
    pub seq_pos: Option<i64>,
    #[serde(default)]
    pub document_id: Option<u64>,
    #[serde(default)]
    pub chunk_ord: Option<i64>,
    #[serde(default)]
    pub domain: Option<String>,
}

/// Five-factor CRR scoring output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResonanceResult {
    pub engram_id: EngramId,
    pub resonance_score: f64,
    pub episode_raw: String,
    pub emotional_charge: f64,
    pub importance_score: f64,
    pub identity_alignment: f64,
    pub semantic_sim: f64,
    pub recency_weight: f64,
    /// Learned per-engram reward signal (raw, `[-1, 1]`).
    #[serde(default)]
    pub reward_score: f64,
    /// Applied reward factor after context gating + decay (neutral = 1.0).
    #[serde(default = "default_reward_factor")]
    pub reward_factor: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_head: Option<EngramId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_pos: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_ord: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<crate::nodes::ArtifactRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<crate::nodes::DocumentRef>,
}

/// Neutral reward factor (no learned effect).
fn default_reward_factor() -> f64 {
    1.0
}

/// Aggregate counts for CLI stats / MCP tools.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MemoryStats {
    pub total_engrams: u64,
    pub contradictions: u64,
    pub concepts: u64,
    pub identities: u64,
}

/// Outcome of one consolidation ("sleep") cycle.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConsolidationReport {
    pub pruned: u64,
    /// Engrams flagged for later compaction review. **Nothing is summarised**
    /// — this is a review marker, not completed compression (BUG-001).
    pub compressed: u64,
    pub promoted: u64,
    /// Populated by the contradiction pass in `mnemos-contradiction`. A `0`
    /// here means the decay sweeper did not attempt contradiction detection,
    /// not that none were found (BUG-002).
    pub contradictions_linked: u64,
    /// Per-domain attribution for the decay sweep, keyed by domain slug.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub by_domain: std::collections::BTreeMap<String, DomainCounters>,
}

/// Counts for one domain in a single decay sweep.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DomainCounters {
    pub pruned: u64,
    /// Engrams flagged for compaction review; see `ConsolidationReport::compressed`.
    pub compressed: u64,
    pub promoted: u64,
}

/// Embedding dimension used everywhere (`OpenAI` text-embedding-3-small).
pub const EMBEDDING_DIM: usize = 1536;
