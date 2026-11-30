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
}
