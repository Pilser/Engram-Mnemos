use crate::queries::{get_engram_activation, set_engram_activation};
use crate::thresholds::feedback_log_path;
use mnemos_core::EngramId;
use mnemos_decision_gateway::Gateway;
use mnemos_edge_weights::EdgeWeights;
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_stimulation::StimulationEngine;
use mnemos_storage::Storage;
use std::sync::Arc;

/// One recall's ledger entry: edge attributions plus the engrams it surfaced.
///
/// `engram_ids` is what makes reward learning per-memory: on reward each
/// surfaced engram's `reward_score` moves toward the reward sign, and CRR
/// uses `reward_score` as a factor, so rewarded memories rank higher next time.
#[derive(Debug, Clone)]
pub(crate) struct RecallLedger {
    pub(crate) attributions: Vec<f64>,
    pub(crate) engram_ids: Vec<EngramId>,
    /// Query embedding of that recall (reward context for gating).
    pub(crate) query_embedding: Vec<f32>,
}

/// Single-pass CRR recall pipeline with reward-driven edge-weight learning.
pub struct RetrievalPipeline {
    pub(crate) storage: Storage,
    pub(crate) stimulation: StimulationEngine,
    pub(crate) edge_weights: EdgeWeights,
    pub(crate) embedder: Box<dyn EmbeddingProvider>,
    /// Seed contributions from the latest [`Self::recall`], folded uniformly
    /// into the `IDX_RECALLS` slot (seeds arrive via vector search over
    /// `Engram.embedding`, i.e. the Recalls pathway). Used as the fallback
    /// attribution source by [`Self::reward`].
    pub(crate) last_attributions: Vec<f64>,
    /// Engrams surfaced by the latest recall (fallback per-engram reward target).
    pub(crate) last_engram_ids: Vec<EngramId>,
    /// Query embedding of the latest recall (reward context for gating).
    pub(crate) last_query_embedding: Vec<f32>,
    /// Recall ledger for parallel-safe reward (always on).
    /// `recall_id → RecallLedger` isolated per recall; `next_recall_id` is
    /// monotonic. Replaces the old single `last_attributions` fallback.
    pub(crate) ledger: std::collections::HashMap<u64, RecallLedger>,
    pub(crate) next_recall_id: u64,
    /// Absent means CRR-only recall: no decision call, today's behaviour.
    pub(crate) gateway: Option<Arc<Gateway>>,
    /// Whether the last recall had to skip decisions after a gateway failure.
    pub(crate) last_recall_degraded: bool,
}

impl RetrievalPipeline {
    /// Assemble the pipeline. The stimulation engine is stored opaquely;
    /// only its documented 4-method surface is ever called.
    #[must_use]
    pub fn new(
        storage: Storage,
        stimulation: StimulationEngine,
        edge_weights: EdgeWeights,
        embedder: Box<dyn EmbeddingProvider>,
    ) -> Self {
        let mut loaded = edge_weights;
        // Opt-in persistence: load weights file if present (atomic writes on reward).
        if Self::ledger_enabled() {
            if let Some(path) = Self::weights_file_path() {
                if let Ok(data) = std::fs::read_to_string(&path) {
                    if let Ok(w) = serde_json::from_str::<EdgeWeights>(&data) {
                        loaded = w;
                    }
                }
            }
        }
        // CRITICAL: the stimulation engine owns its own `EdgeWeights`, and the
        // wave loop reads weights through `stimulation.transfer`. Push the
        // persisted/loaded weights into the engine so learning is not dead code.
        let mut stimulation = stimulation;
        *stimulation.weights_mut() = loaded.clone();
        Self {
            storage,
            stimulation,
            edge_weights: loaded,
            embedder,
            last_attributions: Vec::new(),
            last_engram_ids: Vec::new(),
            last_query_embedding: Vec::new(),
            ledger: std::collections::HashMap::new(),
            next_recall_id: 1,
            gateway: None,
            last_recall_degraded: false,
        }
    }

    /// Attach a decision gateway. Omitting it keeps CRR-only recall: no
    /// gateway call and no change to surfaced ordering.
    #[must_use]
    pub fn with_gateway(mut self, gateway: Arc<Gateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }

    /// Whether the recall ledger is enabled — always on (parallel-safe by default).
    pub(crate) fn ledger_enabled() -> bool {
        true
    }

    fn weights_file_path() -> Option<String> {
        let p = std::env::var("MNEMOS_WEIGHTS_FILE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "./data/helix/mnemos-weights.json".to_string());
        Some(p)
    }

    pub(crate) fn persist_weights(&self) {
        if !Self::ledger_enabled() {
            return;
        }
        let Some(path) = Self::weights_file_path() else {
            return;
        };
        if let Ok(json) = serde_json::to_string_pretty(&self.edge_weights) {
            if let Some(parent) = std::path::Path::new(&path).parent() {
                let _ = std::fs::create_dir_all(parent);
                let tmp = format!("{path}.tmp");
                if std::fs::write(&tmp, json).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
    }

    /// Push the pipeline's authoritative weights into the stimulation engine
    /// so the wave loop (`stimulation.transfer`) uses learned values, not the
    /// stale defaults it was constructed with.
    pub(crate) fn sync_weights(&mut self) {
        *self.stimulation.weights_mut() = self.edge_weights.clone();
    }

    /// Append one JSONL feedback record (best-effort, never fails recall).
    pub(crate) fn log_feedback(value: &serde_json::Value) {
        let path = feedback_log_path();
        if let Some(parent) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(line) = serde_json::to_string(value) else {
            return;
        };
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    /// Read-modify-write `activation_count + 1`. All failures are swallowed
    /// by design (recall must not fail because activation bookkeeping did).
    pub(crate) async fn bump_activation(&self, engram_id: EngramId) {
        let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
        let Ok(read_req) = get_engram_activation(node_param) else {
            return;
        };
        let Ok(current) = self
            .storage
            .client()
            .query::<serde_json::Value>(read_req)
            .send()
            .await
        else {
            return;
        };
        let count = current
            .get("engram")
            .and_then(|v| v.get(0))
            .and_then(|r| r.get("activation_count"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        let Ok(write_req) = set_engram_activation(node_param, count.saturating_add(1)) else {
            return;
        };
        let _ = self
            .storage
            .client()
            .query::<serde_json::Value>(write_req)
            .send()
            .await;
    }
}
