use crate::alignment::identity_alignment_for;
use crate::pipeline::{RecallLedger, RetrievalPipeline};
use crate::queries::{get_engram_full, search_engrams_full};
use crate::scope::{domain_reward_allowed, in_scope, recall_domain_for, RecallScope};
use crate::score::{compute_resonance_with_alignment, reward_context_gate, reward_decay};
use crate::sequence::normalize_order_row;
use crate::thresholds::apply_relevance_floor;
use mnemos_core::{EngramCandidate, EngramId, MnemosError, ResonanceResult, Result};
use mnemos_edge_weights::{IDX_CONTRADICTS, IDX_RECALLS, IDX_REINFORCES, IDX_TEMPORAL_SEQ};
use mnemos_stimulation::StimulationEngine;
use std::collections::HashMap;

impl RetrievalPipeline {
    /// Recall top-`limit` memories for `query`.
    ///
    /// Embeds the query, runs `search_engrams_full`, fetches per-candidate
    /// identity alignment via [`identity_alignment_for`], scores with
    /// [`compute_resonance_with_alignment`] (`semantic = 1 - distance`),
    /// sorts descending,
    /// truncates, bumps `activation_count` on recalled engrams (best-effort:
    /// per-item failures are ignored), and records seed attributions for
    /// [`Self::reward`].
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, query building, the vector
    /// search, or candidate decoding fails.
    pub async fn recall(&mut self, query: &str, limit: usize) -> Result<Vec<ResonanceResult>> {
        self.recall_scoped(query, limit, &RecallScope::default()).await
    }

    /// Domain-scoped recall. This is the enforcement path: the vector search
    /// cannot take a predicate, so we over-fetch `limit * 4` candidates, drop
    /// out-of-scope rows BEFORE scoring, then truncate to `limit`. The cost is
    /// recorded as `recall.oversample` telemetry.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, query building, the vector
    /// search, or candidate decoding fails.
    pub async fn recall_scoped(
        &mut self,
        query: &str,
        limit: usize,
        scope: &RecallScope,
    ) -> Result<Vec<ResonanceResult>> {
        // Pick up a retrained model without restarting the daemon.
        self.maybe_reload_reranker();
        // Step 1: embed the query client-side (no server-side Embed()).
        //
        // A failure here used to return `Err`, so an unreachable embedding
        // provider failed the whole recall. That contradicts the documented
        // contract ("Never fail a recall because an API is down") in four
        // places, and matches what the test rig observed:
        //
        //     recall -> {"error": "http: unix socket ... Connection refused"}
        //
        // There is no cheaper path: without a query embedding no similarity can
        // be computed, and `Engram` has no text index to fall back to. Returning
        // the newest memories instead would present *irrelevant* rows as
        // results, which is worse than nothing. So degrade honestly: empty
        // results, flagged, and let the caller answer "I don't know" from a
        // state it can actually see -- instead of an error that looks like
        // Engram is broken.
        self.last_recall_degraded = false;
        let query_embedding = match self.embedder.embed(query).await {
            Ok(v) => v,
            Err(e) => {
                mnemos_telemetry::global().record(
                    "mnemos-retrieval",
                    "recall",
                    false,
                    &format!("embed: {e}; recall degraded to empty"),
                );
                self.last_recall_degraded = true;
                return Ok(Vec::new());
            }
        };

        // Remember the query embedding: it is the reward context (gating) and
        // the feedback-log feature for later reranker training.
        self.last_query_embedding.clone_from(&query_embedding);

        // Step 2: vector search returns Engram nodes directly. No predicate
        // can be pushed into the vector index, so oversample and filter below.
        let oversampled = limit.saturating_mul(4);
        let fetch = i64::try_from(oversampled).unwrap_or(i64::MAX).max(0);
        let request = match search_engrams_full(query_embedding.clone(), fetch) {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("build search_engrams_full: {e}");
                mnemos_telemetry::global().record("mnemos-retrieval", "recall", false, &msg);
                return Err(MnemosError::Storage(msg));
            }
        };
        let response: serde_json::Value = match self
            .storage
            .client()
            .query(request)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("search_engrams_full: {e}");
                mnemos_telemetry::global().record("mnemos-retrieval", "recall", false, &msg);
                return Err(MnemosError::Storage(msg));
            }
        };

        // Step 3: deserialize candidates. Sentinels become `None` before
        // serde sees them (-1 cannot be coerced into `Option<u64>`).
        let mut candidate_rows = response
            .get("candidates")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        if let Some(rows) = candidate_rows.as_array_mut() {
            for row in rows {
                normalize_order_row(row);
            }
        }
        let candidates: Vec<EngramCandidate> = match serde_json::from_value(candidate_rows) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("decode candidates: {e}");
                mnemos_telemetry::global().record("mnemos-retrieval", "recall", false, &msg);
                return Err(MnemosError::Storage(msg));
            }
        };

        // Step 4 (domain isolation): filter BEFORE scoring and BEFORE
        // truncation. A foreign domain in the oversampled top-k must not
        // consume any of the caller's `limit` slots.
        let fetched = candidates.len();
        let candidates: Vec<EngramCandidate> = candidates
            .into_iter()
            .filter(|c| in_scope(c.domain.as_deref(), scope))
            .collect();
        mnemos_telemetry::global().record(
            "mnemos-retrieval",
            "recall.oversample",
            true,
            &format!(
                "requested={limit} fetched={fetched} in_scope={} factor=4",
                candidates.len()
            ),
        );

        // Step 5: semantic similarities (1.0 - cosine distance).
        let semantic_sims: Vec<f64> =
            candidates.iter().map(|c| 1.0 - c.distance).collect();

        // Step 6: per-candidate identity alignment (graph-derived via the
        // cognitive chain; best-effort neutral on failure) + resonance
        // scoring. Candidates are bounded by the seed limit (~30), so
        // sequential awaits are fine.
        let now_unix_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let mut alignments = Vec::with_capacity(candidates.len());
        for c in &candidates {
            alignments.push(identity_alignment_for(&self.storage, c.id).await);
        }
        let mut results = compute_resonance_with_alignment(
            &candidates,
            &semantic_sims,
            now_unix_secs,
            &alignments,
            &query_embedding,
            recall_domain_for(scope),
        );

        // Step 6: one batched relevance decision replaces the linear reranker.
        // The confidence gate can skip the API; a gateway failure leaves CRR
        // ordering untouched. Then the deterministic floor, sort, take top N.
        self.apply_recall_decisions(query, &mut results).await;
        apply_relevance_floor(&mut results);
        results.sort_by(|a, b| {
            b.resonance_score
                .partial_cmp(&a.resonance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results.truncate(limit);

        // Step 7: activate recalled engrams (best-effort).
        for r in &results {
            self.bump_activation(r.engram_id).await;
        }

        // Step 8: record seed contributions — uniform per recalled engram
        // (each seed contributed equally to this recall wave), strength from
        // `StimulationEngine::initial_activation`, averaged into IDX_RECALLS.
        let mut total = 0.0;
        let mut count = 0.0;
        for r in &results {
            total += self.stimulation.initial_activation(
                r.semantic_sim,
                r.recency_weight,
                r.emotional_charge,
            );
            count += 1.0;
        }
        let mut attr = vec![0.0; 8];
        if count > 0.0 {
            attr[IDX_RECALLS] = total / count;
        }
        let engram_ids: Vec<EngramId> = results.iter().map(|r| r.engram_id).collect();
        let features: Vec<Vec<f64>> = results
            .iter()
            .enumerate()
            .map(|(i, r)| mnemos_reranker::features_from_result(r, i))
            .collect();
        self.last_attributions.clone_from(&attr);
        self.last_engram_ids.clone_from(&engram_ids);
        self.last_features.clone_from(&features);
        // Opt-in ledger: isolate per-recall attributions + surfaced engrams
        // for parallel-safe, per-memory reward.
        if Self::ledger_enabled() {
            let id = self.next_recall_id;
            self.next_recall_id = self.next_recall_id.wrapping_add(1);
            self.ledger.insert(
                id,
                RecallLedger {
                    attributions: attr,
                    engram_ids,
                    query_embedding: self.last_query_embedding.clone(),
                    features: features.clone(),
                },
            );
            // Keep ledger bounded (evict oldest when > 1024).
            if self.ledger.len() > 1024 {
                if let Some(k) = self.ledger.keys().next().copied() {
                    self.ledger.remove(&k);
                }
            }
            // Telemetry hint for the agent.
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "recall.ledger",
                true,
                &format!("recall_id={id} consider rewarding this recall"),
            );
            // Feedback log: candidates shown (reranker training data).
            Self::log_recall_candidates(Some(id), &results);
        }

        mnemos_telemetry::global().record(
            "mnemos-retrieval",
            "recall",
            true,
            &format!("results={}", results.len()),
        );
        Ok(results)
    }
}

#[cfg(test)]
mod tests;
