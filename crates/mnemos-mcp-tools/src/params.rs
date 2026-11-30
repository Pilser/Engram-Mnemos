//! Parameter structs for the `mnemos_*` tools.
//!
//! Kept apart from the tool implementations so the schema types are easy to
//! review (and unit-test) on their own.

use schemars::JsonSchema;
use serde::Deserialize;

/// Default `limit` for `engram_recall` when the caller omits it.
pub const DEFAULT_RECALL_LIMIT: usize = 10;

/// Resolve the serde default for [`RecallParams::limit`].
fn default_recall_limit() -> usize {
    DEFAULT_RECALL_LIMIT
}

/// Params for `engram_ingest`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct IngestParams {
    /// Raw episode text to ingest into memory.
    pub text: String,
    /// Previous engram id for sequential chain (`TemporalSequence`).
    #[serde(default)]
    pub prev_id: Option<u64>,
    /// Position number for sequential edge (`pos` property, fan-out at same level).
    #[serde(default)]
    pub seq_pos: Option<i64>,
}

/// Params for `engram_recall`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct RecallParams {
    /// Natural-language query to resonate against.
    pub query: String,
    /// Max results; defaults to [`DEFAULT_RECALL_LIMIT`] when omitted.
    #[serde(default = "default_recall_limit")]
    pub limit: usize,
    /// Follow sequential chain from this engram id (`TemporalSequence` walk).
    #[serde(default)]
    pub follow_seq: Option<u64>,
    /// Depth for follow-seq walk (default 10).
    #[serde(default)]
    pub seq_depth: Option<usize>,
    /// Direction for follow-seq walk: up|down|both (default down).
    #[serde(default)]
    pub seq_dir: Option<String>,
}

impl RecallParams {
    /// Effective result limit (the deserialized `limit`, default 10).
    #[must_use]
    pub fn effective_limit(&self) -> usize {
        self.limit
    }
}

/// Params for `engram_reward`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct RewardParams {
    /// Per-engram attribution weights.
    #[serde(default)]
    pub attributions: Vec<f64>,
    /// Scalar reward signal.
    pub score: f64,
    /// Optional ledger recall id from a prior `engram_recall` (parallel-safe reward).
    #[serde(default)]
    pub recall_id: Option<u64>,
}

/// Params for `engram_attach`. Exactly one source (`path`, `bytes`,
/// `link_url`, `link_path`) should be set; the registry validates that.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct AttachParams {
    /// Local file path to stage into the CAS.
    #[serde(default)]
    pub path: Option<String>,
    /// Raw bytes as a JSON array of integers.
    #[serde(default)]
    pub bytes: Option<Vec<u8>>,
    /// Remote URL to register as a link-only artifact.
    #[serde(default)]
    pub link_url: Option<String>,
    /// Canonical local path to register as an external file link.
    #[serde(default)]
    pub link_path: Option<String>,
    /// Why this artifact was attached.
    pub description: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Engram ids to attach the artifact to.
    #[serde(default)]
    pub attach_engram: Vec<u64>,
    #[serde(default)]
    pub supersedes: Option<u64>,
    #[serde(default)]
    pub caption: Option<String>,
}

/// Params for `engram_find`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct FindParams {
    /// Text query; optional when `sha256` is given.
    #[serde(default)]
    pub query: Option<String>,
    /// Exact digest lookup; short-circuits every other signal.
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub domain: Vec<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub tag: Vec<String>,
    #[serde(default)]
    pub cross_domain: bool,
    /// Caller-supplied query embedding. Never produced by this tool.
    #[serde(default)]
    pub embedding: Option<Vec<f32>>,
}

/// Params for the `help` tool.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct HelpParams {
    /// Tool name to get detailed usage for. Omit for a full tool list.
    #[serde(default)]
    pub tool: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recall_limit_defaults_to_ten_when_omitted() {
        assert_eq!(default_recall_limit(), 10);
        assert_eq!(DEFAULT_RECALL_LIMIT, 10);
        let params: RecallParams = serde_json::from_value(json!({ "query": "redwood" }))
            .expect("query-only params must deserialize");
        assert_eq!(params.limit, DEFAULT_RECALL_LIMIT);
        assert_eq!(params.effective_limit(), 10);
    }

    #[test]
    fn recall_explicit_limit_is_preserved() {
        let params: RecallParams =
            serde_json::from_value(json!({ "query": "redwood", "limit": 3 }))
                .expect("explicit limit must deserialize");
        assert_eq!(params.limit, 3);
        assert_eq!(params.effective_limit(), 3);
    }

    #[test]
    fn help_params_default_tool_to_none() {
        let params: HelpParams =
            serde_json::from_value(json!({})).expect("empty params must deserialize");
        assert_eq!(params.tool, None);
    }

    #[test]
    fn help_params_accepts_tool_name() {
        let params: HelpParams = serde_json::from_value(json!({ "tool": "engram_recall" }))
            .expect("tool param must deserialize");
        assert_eq!(params.tool.as_deref(), Some("engram_recall"));
    }

    #[test]
    fn find_params_keep_caller_embedding_and_default_lists() {
        let params: FindParams = serde_json::from_value(json!({
            "query": "spec",
            "embedding": [0.25, -0.5],
            "domain": ["medicine"]
        }))
        .expect("find params must deserialize");
        assert_eq!(params.embedding, Some(vec![0.25, -0.5]));
        assert_eq!(params.limit, None);
        assert_eq!(params.domain, vec!["medicine".to_string()]);
        assert!(params.tag.is_empty());
        assert!(!params.cross_domain);
    }

    #[test]
    fn attach_params_default_optional_fields() {
        let params: AttachParams =
            serde_json::from_value(json!({"description": "figure", "path": "/tmp/fig.png"}))
                .expect("attach params must deserialize");
        assert_eq!(params.description, "figure");
        assert_eq!(params.path.as_deref(), Some("/tmp/fig.png"));
        assert!(params.tags.is_empty());
        assert!(params.attach_engram.is_empty());
        assert_eq!(params.bytes, None);
    }
}
