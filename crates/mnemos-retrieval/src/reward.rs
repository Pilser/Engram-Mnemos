use crate::pipeline::RetrievalPipeline;
use crate::queries::{get_engram_reward, set_engram_reward};
use crate::score::reward_decay;
use mnemos_core::{EngramId, MnemosError, Result};

impl RetrievalPipeline {
    /// Apply a scalar `reward` to edge weights via Adam.
    ///
    /// An empty `attributions` slice falls back to the seed contributions
    /// recorded by the latest [`Self::recall`]; otherwise the given slice is
    /// used (and stored for future fallback calls).
    ///
    /// # Errors
    ///
    /// Currently infallible (returns `Result` for forward compatibility with
    /// fallible weight stores).
    pub async fn reward(&mut self, attributions: &[f64], reward: f64) -> Result<()> {
        if attributions.is_empty() {
            let last = self.last_attributions.clone();
            self.edge_weights.adam_update(&last, reward);
        } else {
            self.edge_weights.adam_update(attributions, reward);
            self.last_attributions.clone_from(&attributions.to_vec());
        }
        self.sync_weights();
        self.persist_weights();
        // Per-memory learning: move each surfaced engram's reward_score.
        let targets = self.last_engram_ids.clone();
        let context = self.last_query_embedding.clone();
        self.apply_engram_reward(&targets, reward, &context).await;
        // Online reranker fine-tuning (works even in shadow).
        let features = self.last_features.clone();
        self.online_reranker_update(&features, reward);
        Self::log_feedback(&serde_json::json!({
            "kind": "reward",
            "recall_id": self.last_recall_id(),
            "reward": reward,
            "ts": chrono::Utc::now().to_rfc3339(),
        }));
        mnemos_telemetry::global().record_weights(serde_json::to_value(&self.edge_weights).unwrap_or_default());
        Ok(())
    }

    /// Move each surfaced engram's learned `reward_score` toward the reward
    /// sign, storing the reward *context* (current query embedding) and the
    /// update time. Uses an exponential moving average (not an unbounded
    /// accumulator) so the score means "recent fraction of times relevant",
    /// and decays stale feedback. Best-effort: failures are swallowed.
    async fn apply_engram_reward(
        &self,
        engram_ids: &[EngramId],
        reward: f64,
        context: &[f32],
    ) {
        /// EMA weight for the newest observation.
        const EMA_ALPHA: f64 = 0.3;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let now_rfc3339 = chrono::Utc::now().to_rfc3339();
        for id in engram_ids {
            let node_param = i64::try_from(*id).unwrap_or(i64::MAX);
            let Ok(read_req) = get_engram_reward(node_param) else {
                continue;
            };
            let Ok(current) = self
                .storage
                .client()
                .query::<serde_json::Value>(read_req)
                .send()
                .await
            else {
                continue;
            };
            let row = current.get("engram").and_then(|v| v.get(0));
            let cur_score = row
                .and_then(|r| r.get("reward_score"))
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0);
            let cur_updated = row
                .and_then(|r| r.get("reward_updated_at"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            // Decay the old belief, then blend in the new observation.
            let decayed = cur_score * reward_decay(cur_updated, now_unix);
            let next = (decayed * (1.0 - EMA_ALPHA) + reward * EMA_ALPHA).clamp(-1.0, 1.0);
            let Ok(write_req) =
                set_engram_reward(node_param, next, context.to_vec(), now_rfc3339.clone())
            else {
                continue;
            };
            let _ = self
                .storage
                .client()
                .query::<serde_json::Value>(write_req)
                .send()
                .await;
        }
    }

    /// Parallel-safe reward: `recall_id` must be from a prior `recall`.
    /// Falls back to `reward([], score)` when the id is missing (telemetry records the miss).
    pub async fn reward_with_id(&mut self, recall_id: u64, score: f64) -> Result<()> {
        if !Self::ledger_enabled() {
            return Err(MnemosError::NotFound(
                "this process has no recall ledger; reward with attributions instead".to_string(),
            ));
        }
        let Some(entry) = self.ledger.remove(&recall_id) else {
            // This used to fall through to `reward(&[], score)`, which applies
            // to whatever `last_engram_ids` happens to hold -- so a stale or
            // mistyped id silently rewarded an unrelated, more recent recall.
            // An unknown id is a caller error: say so.
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "reward.ledger_miss",
                false,
                &format!("recall_id={recall_id} not found (expired or already rewarded)"),
            );
            return Err(MnemosError::NotFound(format!(
                "recall_id {recall_id} is not in this process's ledger: it expired, was already \
                 rewarded, or belongs to another caller. Recall again to get a fresh id."
            )));
        };
        self.edge_weights.adam_update(&entry.attributions, score);
        self.last_attributions.clone_from(&entry.attributions);
        self.sync_weights();
        self.persist_weights();
        // Per-memory learning for exactly the engrams this recall surfaced,
        // gated by that recall's own query context.
        self.apply_engram_reward(&entry.engram_ids, score, &entry.query_embedding)
            .await;
        // Online reranker fine-tuning on this recall's feature vectors.
        self.online_reranker_update(&entry.features, score);
        Self::log_feedback(&serde_json::json!({
            "kind": "reward",
            "recall_id": recall_id,
            "reward": score,
            "ts": chrono::Utc::now().to_rfc3339(),
        }));
        mnemos_telemetry::global().record_weights(serde_json::to_value(&self.edge_weights).unwrap_or_default());
        mnemos_telemetry::global().record(
            "mnemos-retrieval",
            "reward.ledger_hit",
            true,
            &format!("recall_id={recall_id} score={score}"),
        );
        Ok(())
    }

    /// Last ledger recall id, if ledger is enabled and at least one recall ran.
    #[must_use]
    pub fn last_recall_id(&self) -> Option<u64> {
        if !Self::ledger_enabled() || self.ledger.is_empty() {
            return None;
        }
        // next_recall_id is one past the last inserted, so last is next-1 if present.
        let candidate = self.next_recall_id.wrapping_sub(1);
        if self.ledger.contains_key(&candidate) {
            Some(candidate)
        } else {
            self.ledger.keys().next().copied()
        }
    }
}
