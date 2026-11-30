#![recursion_limit = "256"]
//! `mnemos-contradiction`: hybrid contradiction detection pipeline.
//!
//! Pipeline per concept:
//! 1. **Embedding filter** (fast, free, local): fetch engrams recalling the
//!    concept, keep pairs whose cosine similarity exceeds [`SIMILARITY_THRESHOLD`]
//!    ([`ContradictionDetector::embedding_candidate`]). Emotional tone is not
//!    a gate — two positive statements can contradict as readily as any pair.
//! 2. **Decision** (one batched gateway call): `contradicts_candidate_*` asks
//!    whether the statements address the same question, `contradicts_*` gives
//!    the verified verdict. Without a gateway, the legacy LLM `verify_pair`
//!    path runs unchanged.
//! 3. **Prose** (LLM, accepted pairs only): an explanation is generated only
//!    when the verified probability is above `0.7`.
//! 4. **Write-back**: confirmed pairs get a `Contradicts` edge plus
//!    `contradiction_flag = true` on both engrams (CRR penalizes flagged
//!    engrams by `0.5x`). Pairs beyond `MAX_VERIFY_PAIRS_PER_SCAN` are
//!    deferred and reported, never silently dropped.
//!
//! # `HelixDB` grounding (verified against helix-db 3.0.0 / helix-ast 0.1.0)
//!
//! * `#[query]` is imported via `helix_db::dsl::prelude::*` (re-exported
//!   from `helix_ast::prelude` plus `helix_dsl_macros::query`).
//! * `g().n(NodeRef::param(..))` binds node ids by request-parameter name;
//!   `#[query]` params support `i64` but NOT `u64`, so ids cross the query
//!   boundary as `i64` (`i64::try_from` at the call site).
//! * Concept -> engrams traversal: ingestion writes `Recalls` edges
//!   engram -> concept, so recalling engrams are the concept's incoming
//!   `Recalls` neighbors (`in_(Some("Recalls"))`; the label is a static AST
//!   string). `value_map` projects `$id` / `episode_raw` /
//!   `emotional_charge` / `embedding` (the embedding lives directly on the
//!   node).
//! * `Client::query` signature (helix-db `src/lib.rs`):
//!   `pub fn query<R: for<'de> Deserialize<'de>>(&self, request: QueryRequest)`
//!   with `async fn send(self) -> Result<R, HelixError>`; responses are
//!   decoded as `serde_json::Value`.
//! * No `HelixDbSource`, `Client::open`, or embedded APIs are used: all DB
//!   access goes through [`mnemos_storage::Storage::client`].

mod decision;
mod queries;
mod scan;

use mnemos_core::{MnemosError, Result};
use mnemos_decision_gateway::Gateway;
use mnemos_llm_trait::LlmProvider;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Minimum cosine similarity for two engrams to count as "same topic".
pub const SIMILARITY_THRESHOLD: f64 = 0.70;

/// LLM verdict on whether two statements contradict each other.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContradictionVerdict {
    pub contradicts: bool,
    pub explanation: String,
}

/// Hybrid contradiction detector: embedding filter, batched decision, prose.
pub struct ContradictionDetector {
    llm: Box<dyn LlmProvider>,
    /// Absent means the legacy LLM verification path runs unchanged.
    gateway: Option<Arc<Gateway>>,
}

impl ContradictionDetector {
    /// Assemble the detector over an LLM provider.
    #[must_use]
    pub fn new(llm: Box<dyn LlmProvider>) -> Self {
        Self { llm, gateway: None }
    }

    /// Attach a decision gateway. Omitting it keeps today's per-pair LLM
    /// verification: no gateway call, no changed behaviour.
    #[must_use]
    pub fn with_gateway(mut self, gateway: Arc<Gateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }
}

/// Convert a `u64` node id to the `i64` query param the `#[query]` macro
/// accepts (the macro rejects `u64`; `HelixDB` ids always fit in `i64`).
pub(crate) fn node_param(id: u64) -> Result<i64> {
    i64::try_from(id).map_err(|_| MnemosError::Storage(format!("node id out of range: {id}")))
}

/// Deserialize the row array under `key` (tolerates a single object, missing,
/// or null bindings by yielding zero or one rows; unparseable rows are
/// skipped).
pub(crate) fn response_rows<T>(response: &serde_json::Value, key: &str) -> Vec<T>
where
    T: for<'de> Deserialize<'de>,
{
    match response.get(key) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|item| serde_json::from_value(item.clone()).ok())
            .collect(),
        Some(item) if item.is_object() => serde_json::from_value(item.clone())
            .ok()
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// Slice the first `{`…`}` span so prose-wrapped JSON still parses.
pub(crate) fn extract_json(raw: &str) -> &str {
    match raw.find('{').zip(raw.rfind('}')) {
        Some((start, end)) => &raw[start..=end],
        None => raw,
    }
}
