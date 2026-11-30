use crate::queries::{get_engram_activation, set_engram_activation};
use crate::thresholds::feedback_log_path;
use mnemos_core::{EngramId, ResonanceResult};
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
    /// Feature vectors of the surfaced engrams (online reranker fine-tuning).
    pub(crate) features: Vec<Vec<f64>>,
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
    /// Optional learned reranker (Option B). `None` = base CRR only.
    reranker: Option<mnemos_reranker::RerankerModel>,
    /// mtime of the loaded model file (hot-reload detection, no restart).
    reranker_mtime: Option<std::time::SystemTime>,
    /// Feature vectors of the latest recall's shown candidates (online tuning).
    pub(crate) last_features: Vec<Vec<f64>>,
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
        let (reranker, reranker_mtime) = match Self::load_reranker() {
            Some((model, mtime)) => (Some(model), Some(mtime)),
            None => (None, None),
        };
        Self {
            storage,
            stimulation,
            edge_weights: loaded,
            embedder,
            last_attributions: Vec::new(),
            last_engram_ids: Vec::new(),
            last_query_embedding: Vec::new(),
            reranker,
            reranker_mtime,
            last_features: Vec::new(),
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

    /// Path of the locally-trained reranker model (`MNEMOS_RERANKER_MODEL`).
    fn reranker_model_path() -> String {
        std::env::var("MNEMOS_RERANKER_MODEL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "./data/helix/reranker.json".to_string())
    }

    /// Path of the shipped seed model (`MNEMOS_RERANKER_SEED`), used until a
    /// local model exists. Also probed next to the binary.
    fn reranker_seed_paths() -> Vec<String> {
        let mut paths = Vec::new();
        if let Ok(p) = std::env::var("MNEMOS_RERANKER_SEED") {
            if !p.trim().is_empty() {
                paths.push(p);
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                paths.push(dir.join("models/reranker-seed.json").to_string_lossy().to_string());
            }
        }
        paths.push("./models/reranker-seed.json".to_string());
        paths
    }

    /// Load the local model, else the shipped seed. Returns the model plus the
    /// source file's mtime (for hot-reload detection).
    fn load_reranker() -> Option<(mnemos_reranker::RerankerModel, std::time::SystemTime)> {
        let local = Self::reranker_model_path();
        if let Some(model) = mnemos_reranker::RerankerModel::load(&local) {
            let mtime = std::fs::metadata(&local)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            return Some((model, mtime));
        }
        for seed in Self::reranker_seed_paths() {
            if let Some(model) = mnemos_reranker::RerankerModel::load(&seed) {
                let mtime = std::fs::metadata(&seed)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                return Some((model, mtime));
            }
        }
        None
    }

    /// Hot-reload the reranker when its file changes on disk (e.g. after a
    /// `train-reranker` run) — no daemon restart needed.
    pub(crate) fn maybe_reload_reranker(&mut self) {
        let current = std::fs::metadata(Self::reranker_model_path())
            .and_then(|m| m.modified())
            .ok();
        // Only reload when the local file exists and its mtime changed.
        if let Some(mtime) = current {
            if Some(mtime) != self.reranker_mtime {
                if let Some(model) = mnemos_reranker::RerankerModel::load(&Self::reranker_model_path()) {
                    self.reranker = Some(model);
                    self.reranker_mtime = Some(mtime);
                    mnemos_telemetry::global().record(
                        "mnemos-retrieval",
                        "reranker.reload",
                        true,
                        "model reloaded from disk",
                    );
                }
            }
        }
    }

    /// Online fine-tuning: nudge the reranker toward the reward for the
    /// features of the engrams this recall surfaced, then persist so the
    /// improvement survives restart. Gated by `MNEMOS_RERANKER_ONLINE`
    /// (default on); learning happens even in shadow (`alpha == 0`).
    pub(crate) fn online_reranker_update(&mut self, features: &[Vec<f64>], reward: f64) {
        if !Self::reranker_online_enabled() || features.is_empty() || reward == 0.0 {
            return;
        }
        let mut model = self.reranker.take().unwrap_or_else(mnemos_reranker::RerankerModel::seed);
        let lr = Self::reranker_online_lr();
        for f in features {
            model.online_update(f, reward, lr);
        }
        // One reward event per reward call (drives the auto-alpha ramp).
        model.record_reward();
        // Persist to the LOCAL path so the seed stays pristine.
        let _ = model.save(&Self::reranker_model_path());
        self.reranker = Some(model);
        self.reranker_mtime = std::fs::metadata(Self::reranker_model_path())
            .and_then(|m| m.modified())
            .ok();
    }

    /// Whether online reranker fine-tuning is enabled (`MNEMOS_RERANKER_ONLINE`,
    /// default `true`).
    fn reranker_online_enabled() -> bool {
        match std::env::var("MNEMOS_RERANKER_ONLINE").ok().as_deref().map(str::trim) {
            None | Some("") => true,
            Some(v) => !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        }
    }

    /// Online learning rate (`MNEMOS_RERANKER_LR`, default `0.02`).
    fn reranker_online_lr() -> f64 {
        std::env::var("MNEMOS_RERANKER_LR")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| *v > 0.0 && *v <= 1.0)
            .unwrap_or(0.02)
    }

    /// Resolve the blend alpha for a model with `reward_events` observations.
    ///
    /// Default mode is `auto`: it ramps `0.0 → max_alpha` as reward events
    /// accumulate (`MNEMOS_RERANKER_MIN_PAIRS`, default 500), so the agent
    /// never has to manage it. A numeric `MNEMOS_RERANKER_ALPHA` pins it.
    fn reranker_alpha_for(reward_events: u64) -> f64 {
        let raw = std::env::var("MNEMOS_RERANKER_ALPHA").ok();
        let min_pairs = std::env::var("MNEMOS_RERANKER_MIN_PAIRS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(500);
        let max_alpha = std::env::var("MNEMOS_RERANKER_MAX_ALPHA")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(0.5);
        mnemos_reranker::RerankerModel::resolve_alpha(
            raw.as_deref(),
            reward_events,
            min_pairs,
            max_alpha,
        )
    }

    /// Apply the learned reranker blend to scored results (in place).
    ///
    /// Neutral when no model is loaded or the resolved alpha is `0.0`, so base
    /// CRR is unaffected until enough feedback has accumulated.
    pub(crate) fn apply_reranker(&self, results: &mut [ResonanceResult]) {
        let Some(model) = &self.reranker else {
            return;
        };
        let alpha = Self::reranker_alpha_for(model.reward_events);
        if alpha <= 0.0 {
            return;
        }
        for (position, r) in results.iter_mut().enumerate() {
            let features = mnemos_reranker::features_from_result(r, position);
            let p = model.score(&features);
            r.resonance_score = mnemos_reranker::blend(r.resonance_score, p, alpha);
        }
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

    /// Log the candidates shown for one recall (features + position) so the
    /// reranker can be trained offline later. Best-effort.
    pub(crate) fn log_recall_candidates(recall_id: Option<u64>, results: &[ResonanceResult]) {
        let Some(recall_id) = recall_id else {
            return;
        };
        let rows: Vec<serde_json::Value> = results
            .iter()
            .enumerate()
            .map(|(position, r)| {
                serde_json::json!({
                    "engram_id": r.engram_id,
                    "position": position,
                    "semantic_sim": r.semantic_sim,
                    "recency_weight": r.recency_weight,
                    "emotional_charge": r.emotional_charge,
                    "importance_score": r.importance_score,
                    "identity_alignment": r.identity_alignment,
                    "reward_score": r.reward_score,
                    "reward_factor": r.reward_factor,
                    "resonance_score": r.resonance_score,
                })
            })
            .collect();
        Self::log_feedback(&serde_json::json!({
            "kind": "recall",
            "recall_id": recall_id,
            "ts": chrono::Utc::now().to_rfc3339(),
            "results": rows,
        }));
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
