#![recursion_limit = "256"]
//! mnemos-mitosis: HDBSCAN-driven concept splitting with a typed decision.
//!
//! When a `Concept` accumulates too many recalling engrams, [`MitosisSplitter`]
//! clusters their embeddings via HDBSCAN, asks ONE `concept_split` decision
//! how to organise the clusters (`split` / `merge` / `keep`), and for accepted
//! children only names them via LLM and creates child `Concept` nodes with
//! `SpawnedFrom` edges. Noise engrams stay with the parent.
//!
//! ## Grounding (helix-db 3.0.0 / helix-ast 0.1.0, grep-verified)
//!
//! * `#[query]` from `helix_db::dsl::prelude::*`; params are `i64`, never `u64`
//!   (node ids cross as `i64` via `i64::try_from`).
//! * Edge-drop ops verified in `helix-ast/src/traversal.rs`:
//!   `drop_edge_labeled(to, label)` and `drop_edge_by_id(EdgeRef::id(...))`.
//! * Edge traversal: `out_e(Some("Recalls"))` / `in_e(Some(...))` land on
//!   edges; `value_map` projects `$id` (edge id) and other props.
//! * `Hdbscan::new(&data, hyper_params)` + `.cluster()` → `Vec<i32>` where
//!   `-1` = noise, `0..n-1` = cluster ids (`hdbscan` 0.12.0, `src/hdbscan.rs`).

mod cluster;
mod decision;
mod naming;
mod queries;
mod split;

use mnemos_decision_gateway::Gateway;
use mnemos_llm_trait::LlmProvider;
use std::sync::Arc;

pub use split::MitosisReport;

/// HDBSCAN-driven concept splitter.
///
/// Clusters overloaded concepts' engram embeddings, lets a decision choose
/// the organisation, names only the accepted children via LLM, and creates
/// child `Concept` nodes with `SpawnedFrom` edges.
pub struct MitosisSplitter {
    llm: Box<dyn LlmProvider>,
    /// Absent means the legacy size/rank heuristic runs unchanged.
    gateway: Option<Arc<Gateway>>,
}

impl MitosisSplitter {
    /// Build a splitter backed by `llm`.
    #[must_use]
    pub fn new(llm: Box<dyn LlmProvider>) -> Self {
        Self { llm, gateway: None }
    }

    /// Attach a decision gateway. Omitting it keeps today's size/rank split
    /// behaviour: no gateway call, no changed children.
    #[must_use]
    pub fn with_gateway(mut self, gateway: Arc<Gateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }
}
