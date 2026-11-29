//! New node types and domain constants (WP-01).
//!
//! Kept separate from [`crate::types`] so that file stays about the original memory
//! model. These are containers and metadata, not memories: no reward, no decay.

use serde::{Deserialize, Serialize};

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

#[cfg(test)]
mod tests;
