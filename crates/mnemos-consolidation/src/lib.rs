#![recursion_limit = "256"]
//! mnemos-consolidation: background maintenance ("sleep" cycle).
//!
//! [`ConsolidationPipeline`] runs an Ebbinghaus decay pass over raw engrams
//! (prune / flag for compaction review / promote) and detects mitosis
//! candidates (concepts recalled by many engrams). The decay pass can be
//! scoped to one domain with [`ConsolidationPipeline::run_decay_scoped`];
//! [`ConsolidationPipeline::run_decay`] keeps sweeping every domain.
//!
//! Two concepts are deliberately not implemented here:
//! - summarisation: `compression_level = 1` is a review marker for old,
//!   low-importance engrams, not proof that `episode_raw` was compressed. The
//!   report's `compressed` field counts those flags (BUG-001). Summarising
//!   needs an LLM provider, which this background sweeper does not have.
//! - contradiction detection: it lives in `mnemos-contradiction`. This
//!   pipeline does not attempt it, so `contradictions_linked` stays at its
//!   default of zero (BUG-002).
//!
//! Concept splitting is likewise detection only:
//! [`ConsolidationPipeline::run_mitosis`] returns a candidate count.

mod decay;
mod keep;
mod mitosis;
mod queries;
mod report;

pub use decay::{domain_in_scope, retention};


use mnemos_core::{ConsolidationConfig, ConsolidationReport, MnemosError, Result};
use mnemos_decision_gateway::Gateway;
use mnemos_storage::Storage;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

/// Background maintenance pipeline: decay, flag for review, promote, mitosis.
pub struct ConsolidationPipeline {
    pub(crate) storage: Storage,
    pub(crate) config: ConsolidationConfig,
    /// Absent means today's deterministic Ebbinghaus policy for every row.
    pub(crate) gateway: Option<Arc<Gateway>>,
}

impl ConsolidationPipeline {
    /// Build a pipeline over `storage` with `config` thresholds.
    #[must_use]
    pub fn new(storage: Storage, config: ConsolidationConfig) -> Self {
        Self {
            storage,
            config,
            gateway: None,
        }
    }

    /// Attach a decision gateway. Only engrams in the ambiguous retention
    /// band are sent to it; clear cases keep the deterministic path.
    #[must_use]
    pub fn with_gateway(mut self, gateway: Arc<Gateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }

    /// Full sleep cycle: decay pass plus mitosis detection, merged into one
    /// report.
    ///
    /// Contradiction detection belongs to `mnemos-contradiction`; this
    /// pipeline never attempts it, so `contradictions_linked` is left at its
    /// default of zero rather than reporting a fabricated number (BUG-002).
    /// The contradiction pass in `mnemos-contradiction` owns that count.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when any `HelixDB` query fails.
    pub async fn consolidate(&self) -> Result<ConsolidationReport> {
        let report = self.run_decay().await?;
        // Detection only: candidates are counted, splitting is a later
        // enhancement, so the count has no report field yet.
        let _mitosis_candidates = self.run_mitosis().await?;
        Ok(report)
    }
}

/// Convert a u64 node id to the i64 query param the `#[query]` macro
/// accepts (the macro rejects `u64`; `HelixDB` ids always fit in `i64`).
pub(crate) fn node_param(id: u64) -> Result<i64> {
    i64::try_from(id).map_err(|_| MnemosError::Storage(format!("node id out of range: {id}")))
}

/// Deserialize the row array under `key` (tolerates a single object, missing,
/// or null bindings by yielding zero or one rows; unparseable rows are
/// skipped).
pub(crate) fn response_rows<T>(response: &Value, key: &str) -> Vec<T>
where
    T: for<'de> Deserialize<'de>,
{
    match response.get(key) {
        Some(Value::Array(items)) => items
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

/// Count the rows under `key` (array length; a single object counts as one;
/// missing or null counts as zero).
pub(crate) fn response_count(response: &Value, key: &str) -> u64 {
    match response.get(key) {
        Some(Value::Array(items)) => u64::try_from(items.len()).unwrap_or(0),
        Some(item) if item.is_object() => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_core::ConsolidationConfig;

    #[tokio::test]
    #[ignore = "requires live HelixDB at http://localhost:6969"]
    async fn live_consolidate_merges_report() {
        let storage =
            Storage::new("http://localhost:6969", "mnemos").expect("storage builds without I/O");
        let pipeline = ConsolidationPipeline::new(storage, ConsolidationConfig::default());
        let report = pipeline
            .consolidate()
            .await
            .expect("consolidate against live DB");
        assert_eq!(report.contradictions_linked, 0);
    }
}
