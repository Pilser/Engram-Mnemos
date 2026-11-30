#![recursion_limit = "256"]
//! `mnemos-retrieval`: single-pass Cognitive Resonance Retrieval (CRR).
//!
//! Pipeline: embed query -> vector search (`search_engrams_full`) ->
//! [`compute_resonance`] -> sort desc -> truncate -> bump
//! `activation_count` (best-effort) -> stash seed attributions for
//! [`RetrievalPipeline::reward`].
//!
//! # CRR formula
//!
//! ```text
//! resonance = semantic_sim
//!     * recency_weight
//!     * (1 + |emotional_charge|)
//!     * identity_alignment (Engram -> Recalls -> Concepts -> Defines ->
//!       Identity traits; 1.0 when unlinked)
//!     * (contradiction_flag ? 0.5 : 1.0)
//! ```
//!
//! `recency_weight = exp(-decay_rate * days_elapsed).max(0.01)` with
//! `days_elapsed = (now - timestamp) / 86400`, using the candidate's own
//! per-engram `decay_rate` (doc 06), reimplemented locally via
//! [`mnemos_core::parse_timestamp_rfc3339`]. [`compute_resonance`] never
//! touches stimulation internals.
//!
//! # `HelixDB` grounding (verified against helix-db 3.0.0 / helix-ast 0.1.0)
//!
//! * `#[query]` is imported via `helix_db::dsl::prelude::*` (re-exported
//!   from `helix_ast::prelude` plus `helix_dsl_macros::query`).
//! * Grep of `helix-ast-0.1.0/src/traversal.rs` shows `vector_search_with`
//!   exists only as a mid-stream ranker on `Traversal<OnNodes>` /
//!   `Traversal<OnEdges>`; it is NOT a source op on `Traversal<Empty>`, so
//!   the reference doc's `g().vector_search_with("Engram", ...)` does not
//!   compile. Substitution: the source-stage equivalent
//!   `vector_search_nodes_with(label, property, query_vector:
//!   impl Into<PropertyInput>, k: impl Into<StreamBound>, tenant_value:
//!   Option<PropertyInput>) -> Traversal<OnNodes>`, which likewise returns
//!   `Engram` nodes directly (embedding lives on the node, no `HasVector`
//!   traversal). `Vec<f32>: Into<PropertyInput>` (via `PropertyValue::F32Array`)
//!   and `i64: Into<StreamBound>` are both implemented.
//! * `Client::query` signature (helix-db `src/lib.rs`):
//!   `pub fn query<R: for<'de> Deserialize<'de>>(&self, request: QueryRequest)
//!   -> QueryExecutionRequest<'_, 'static, R>` with
//!   `async fn send(self) -> Result<R, HelixError>`; responses are decoded
//!   as `serde_json::Value` and `candidates` extracted per the reference doc.
//! * No `HelixDbSource`, `Client::open*`, or embedded APIs are used: all DB
//!   access goes through [`mnemos_storage::Storage::client`].
//! * `#[query]` params support `Vec<f32>` / `i64` but NOT `u64`, so node ids
//!   cross the query boundary as `i64` (`i64::try_from` at the call site).
//!
//! # Stimulation contract (sibling crate may still be in flight)
//!
//! Only this surface of `mnemos_stimulation::StimulationEngine` is used:
//! `new(config, weights)`, `initial_activation(sem, rec, emo)`,
//! `transfer(idx, act) -> f64`, `neighbors(&self, storage, node_id, label)`.
//! Assumed shapes: `new(StimulationConfig, EdgeWeights)`, and
//! `initial_activation` callable as a method on the stored engine. `recall`
//! is single-pass CRR, so `transfer`/`neighbors` (multi-hop spreading) are
//! intentionally unused here and reserved for a future wave loop.

mod alignment;
#[cfg(test)]
mod invariant_tests;
mod pipeline;
mod queries;
mod recall;
mod recall_stimulated;
mod relevance;
mod reward;
mod scope;
mod score;
mod sequence;
mod sequence_api;
mod thresholds;

pub use alignment::identity_alignment_for;
pub use pipeline::RetrievalPipeline;
pub use scope::{in_scope, RecallScope};
pub use score::{compute_resonance, compute_resonance_with_alignment};
pub use sequence::{SequenceInfo, SequenceLevel, SequenceWalk};
pub use thresholds::{feedback_log_path, recall_min_score, recall_min_similarity};
