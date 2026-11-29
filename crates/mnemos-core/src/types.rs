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
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<DocumentRef>,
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
    pub compressed: u64,
    pub promoted: u64,
    pub contradictions_linked: u64,
}

/// Embedding dimension used everywhere (`OpenAI` text-embedding-3-small).
pub const EMBEDDING_DIM: usize = 1536;

// ---------------------------------------------------------------------------
// New node types (docs/documents-artifacts-and-feed, docs/multi-domain-*)
// ---------------------------------------------------------------------------

/// Logical container with a fixed reading order. NOT a memory: no embedding,
/// no reward, no decay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: Option<u64>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "shared_domain")]
    pub domain: String,
    /// File this came from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_artifact: Option<u64>,
    /// Maintained counter (cheap, avoids a scan in status/feed).
    #[serde(default)]
    pub chunk_count: i64,
    /// Next append position; `document info` returns it for crash resume.
    #[serde(default)]
    pub next_ord: i64,
    /// Last chunk id, so append is one point read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_id: Option<u64>,
    pub created_at: String,
    pub updated_at: String,
}

/// File metadata. Bytes live on disk (CAS), never here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub id: Option<u64>,
    /// Content hash: CAS key + dedupe key. Immutable.
    pub sha256: String,
    /// "cas" | "file" | "url"
    pub storage: String,
    /// Derived from sha256 (cas) or an allow-listed path / URL.
    pub locator: String,
    pub size_bytes: i64,
    pub mime: String,
    /// "document" | "code" | "image" | "data" | "archive" | "other"
    pub kind: String,
    pub title: String,
    /// The searchable text. BM25 indexes this property.
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    #[serde(default = "shared_domain")]
    pub domain: String,
    /// ONE vector: embed(title + description + tags).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    pub created_at: String,
    #[serde(default)]
    pub source_uri: String,
}

/// Logical domain. One per namespace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Domain {
    pub id: Option<u64>,
    /// Stable slug: "medicine", "code.rust", "cooking".
    pub name: String,
    /// Fed to the router as the option description.
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Centroid of member engrams (routing hint only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    /// true => excluded from default recall/find.
    #[serde(default)]
    pub quarantine: bool,
    pub created_at: String,
}

/// Per-domain calibrated thresholds + counters (decision doc Part E).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomainPolicy {
    pub id: Option<u64>,
    pub domain: String,
    pub tau_relevance: f64,
    pub tau_abstain: f64,
    pub tau_route_in: f64,
    pub tau_route_out: f64,
    /// Samples behind the current thresholds; 0 = still at defaults.
    #[serde(default)]
    pub sample_count: i64,
    #[serde(default)]
    pub rewarded: i64,
    #[serde(default)]
    pub unrewarded: i64,
    pub updated_at: String,
}

/// Cross-domain canonical entity (decision doc A6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalEntity {
    pub id: Option<u64>,
    pub name: String,
    #[serde(rename = "type", default)]
    pub entity_type: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    pub created_at: String,
}

/// One file attached to a surfaced engram, with the edge's own caption.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub artifact_id: u64,
    /// From the `AttachedTo` edge, not the Artifact node: the same file can carry
    /// different captions in different places (§B3a).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub caption: String,
    #[serde(default)]
    pub ord: i64,
    pub kind: String,
    pub title: String,
    pub mime: String,
    pub size_bytes: i64,
    /// Ready-to-fetch path: "/artifact/<id>".
    pub url: String,
}

/// One document this engram sits in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentRef {
    pub document_id: u64,
    pub title: String,
    pub chunk_ord: i64,
}

/// Default domain for legacy/unrouted rows.
#[must_use]
pub fn shared_domain() -> String {
    "shared".to_string()
}

/// Reserved quarantine domain for low-confidence routing.
pub const DOMAIN_SHARED: &str = "shared";
pub const DOMAIN_UNSORTED: &str = "unsorted";

/// Compute cosine similarity in f64 precision.
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for i in 0..a.len() {
        let x = f64::from(a[i]);
        let y = f64::from(b[i]);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = (na * nb).sqrt();
    if denom < 1e-10 {
        0.0
    } else {
        dot / denom
    }
}

/// Mean-pool embeddings into a centroid.
#[must_use]
pub fn compute_centroid(embeddings: &[Vec<f32>]) -> Vec<f32> {
    if embeddings.is_empty() {
        return vec![0.0; EMBEDDING_DIM];
    }
    let dim = embeddings[0].len();
    let mut out = vec![0.0f32; dim];
    for emb in embeddings {
        for (i, v) in emb.iter().enumerate().take(dim) {
            out[i] += *v;
        }
    }
    let n = embeddings.len() as f32;
    for v in &mut out {
        *v /= n;
    }
    out
}

/// Parse RFC 3339 timestamp to unix seconds; 0.0 on failure.
#[must_use]
pub fn parse_timestamp_rfc3339(ts: &str) -> f64 {
    DateTime::parse_from_rfc3339(ts)
        .map_or(0.0, |dt| dt.timestamp() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_identical_is_one() {
        let v = vec![1.0, 0.0, 0.5];
        assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn centroid_averages() {
        let c = compute_centroid(&[vec![1.0, 3.0], vec![3.0, 1.0]]);
        assert!((c[0] - 2.0).abs() < 1e-6);
        assert!((c[1] - 2.0).abs() < 1e-6);
    }

    // Guards WP-01's only real invariant: a store written before the new
    // fields existed must still parse. If any future field lands without
    // #[serde(default)], this fails before it can break a live database.
    #[test]
    fn legacy_engram_json_deserializes_with_new_fields_none() {
        let json = r#"{
            "id": 1,
            "episode_raw": "legacy memory",
            "emotional_charge": 0.25,
            "importance_score": 0.75,
            "decay_rate": 0.1,
            "activation_count": 2,
            "timestamp": "2024-01-01T00:00:00Z",
            "engram_type": "episodic",
            "compression_level": 0,
            "contradiction_flag": false
        }"#;
        let engram: Engram = serde_json::from_str(json).expect("legacy fixture must parse");
        assert_eq!(engram.seq_head, None);
        assert_eq!(engram.seq_pos, None);
        assert_eq!(engram.seq_ord, None);
        assert_eq!(engram.document_id, None);
        assert_eq!(engram.chunk_ord, None);
        assert_eq!(engram.domain, None);
    }

    // A duplicated label silently merges two edge types in the graph.
    // Cheap to check, expensive to debug.
    #[test]
    fn edge_labels_are_unique() {
        use std::collections::HashSet;
        let labels = [
            crate::edges::RECALLS,
            crate::edges::ABSTRACTS_TO,
            crate::edges::REINFORCES,
            crate::edges::CONTRADICTS,
            crate::edges::DEFINES,
            crate::edges::SPAWNED_FROM,
            crate::edges::TEMPORAL_SEQUENCE,
            crate::edges::HAS_CHUNK,
            crate::edges::CHUNK_OF,
            crate::edges::REFERENCES,
            crate::edges::ATTACHED_TO,
            crate::edges::MENTIONS,
            crate::edges::IN_DOMAIN,
            crate::edges::DERIVED_FROM,
            crate::edges::RELATED_TO,
            crate::edges::SUPERSEDES,
            crate::edges::SAME_AS,
            crate::edges::RELATED_ACROSS,
        ];
        let unique: HashSet<&str> = labels.iter().copied().collect();
        assert_eq!(unique.len(), labels.len());
    }
}
