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
        let query_embedding = match self.embedder.embed(query).await {
            Ok(v) => v,
            Err(e) => {
                mnemos_telemetry::global().record(
                    "mnemos-retrieval",
                    "recall",
                    false,
                    &format!("embed: {e}"),
                );
                return Err(e);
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

        // Step 6: optional learned reranker (shadow unless alpha > 0), then
        // drop off-topic hits (relevance floor), sort, take top N.
        self.apply_reranker(&mut results);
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

    /// Recall with spreading activation (Stimulation Layer wave loop).
    ///
    /// 1. Seed via single-pass [`Self::recall`] (without bumping activation twice).
    /// 2. Spread `max_iterations` waves: for each surfaced engram above `tau`,
    ///    fetch neighbors via `Reinforces` / `TemporalSequence` / `Contradicts`,
    ///    transfer activation via `stimulation.transfer`, decay by `gamma`,
    ///    and surface new engrams. This is the doc 07 wave loop in minimal form.
    /// 3. Merge wave-discovered engrams (attenuated) with seed results, resort.
    ///
    /// Best-effort: neighbor fetch failures are skipped via telemetry.
    pub async fn recall_stimulated(&mut self, query: &str, limit: usize) -> Result<Vec<ResonanceResult>> {
        self.recall_stimulated_scoped(query, limit, &RecallScope::default())
            .await
    }

    /// Domain-scoped spreading-activation recall. Wave-discovered engrams
    /// must clear the same scope as seeds, otherwise an edge from a seed into
    /// a foreign domain reintroduces the leakage this WP removes.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when the seed recall fails.
    pub async fn recall_stimulated_scoped(
        &mut self,
        query: &str,
        limit: usize,
        scope: &RecallScope,
    ) -> Result<Vec<ResonanceResult>> {
        // Pick up a retrained model without restarting the daemon.
        self.maybe_reload_reranker();
        // Seed phase: reuse scoped recall but avoid double activation bump.
        let mut seed_results = self.recall_scoped(query, limit, scope).await?;
        if seed_results.is_empty() || self.stimulation.config().max_iterations == 0 {
            return Ok(seed_results);
        }
        let tau = self.stimulation.config().tau_threshold;
        let gamma = self.stimulation.config().gamma_decay;
        let mut seen: HashMap<u64, f64> = seed_results
            .iter()
            .map(|r| (r.engram_id, r.resonance_score))
            .collect();
        let mut wave_ids: Vec<u64> = seed_results
            .iter()
            .filter(|r| r.resonance_score > tau)
            .map(|r| r.engram_id)
            .collect();

        // Per-edge-label credit: how much activation each traversed label
        // actually contributed. Fed back to `reward` so those weights learn
        // (previously only IDX_RECALLS ever received attribution).
        let mut label_credit: HashMap<usize, (f64, usize)> = HashMap::new();

        for _ in 0..self.stimulation.config().max_iterations {
            let mut next_wave: Vec<(u64, f64)> = Vec::new();
            for &engram_id in &wave_ids {
                let base_act = seen.get(&engram_id).copied().unwrap_or(0.0);
                if base_act <= tau {
                    continue;
                }
                // Spread via engram->engram edges (Reinforces, TemporalSequence, Contradicts).
                for (label, idx) in [
                    ("Reinforces", IDX_REINFORCES),
                    ("TemporalSequence", IDX_TEMPORAL_SEQ),
                    ("Contradicts", IDX_CONTRADICTS),
                ] {
                    let neighbors = match self
                        .stimulation
                        .neighbors(&self.storage, engram_id, label)
                        .await
                    {
                        Ok(ids) => ids,
                        Err(e) => {
                            mnemos_telemetry::global().record(
                                "mnemos-retrieval",
                                "recall_stimulated.neighbors",
                                false,
                                &e.to_string(),
                            );
                            Vec::new()
                        }
                    };
                    for nid in neighbors {
                        if seen.contains_key(&nid) {
                            continue;
                        }
                        let transferred = self.stimulation.transfer(idx, base_act);
                        let decayed = StimulationEngine::apply_decay(transferred, gamma);
                        if decayed > tau {
                            // Record this label's contribution for learning.
                            let entry = label_credit.entry(idx).or_insert((0.0, 0));
                            entry.0 += decayed.abs();
                            entry.1 += 1;
                            next_wave.push((nid, decayed));
                        }
                    }
                }
            }
            if next_wave.is_empty() {
                break;
            }
            // Insert wave results into seen and prepare next iteration.
            let mut next_ids = Vec::new();
            for (id, act) in next_wave {
                seen.insert(id, act);
                next_ids.push(id);
            }
            wave_ids = next_ids;
        }
        // Merge: wave-discovered engrams NOT in seed get real rows fetched
        // (episode text + metadata) and honest resonance from transferred
        // activation × identity alignment × contradiction penalty. Nodes that
        // fail to fetch are skipped (best-effort) and counted in telemetry.
        let now_unix_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let mut wave_added = 0_usize;
        let mut wave_skipped = 0_usize;
        for (id, act) in &seen {
            if seed_results.iter().any(|r| &r.engram_id == id) {
                continue;
            }
            let node_param = i64::try_from(*id).unwrap_or(i64::MAX);
            let Ok(read_req) = get_engram_full(node_param) else {
                wave_skipped += 1;
                continue;
            };
            let Ok(row_resp) = self
                .storage
                .client()
                .query::<serde_json::Value>(read_req)
                .send()
                .await
            else {
                wave_skipped += 1;
                continue;
            };
            let Some(row) = row_resp.get("engram").and_then(|v| v.get(0)) else {
                wave_skipped += 1;
                continue;
            };
            let mut wave_row = row.clone();
            normalize_order_row(&mut wave_row);
            let Ok(candidate) = serde_json::from_value::<EngramCandidate>(wave_row) else {
                wave_skipped += 1;
                continue;
            };
            if !in_scope(candidate.domain.as_deref(), scope) {
                wave_skipped += 1;
                continue;
            }
            let identity_alignment = identity_alignment_for(&self.storage, *id).await;
            let contradiction_factor = if candidate.contradiction_flag {
                0.5
            } else {
                1.0
            };
            let engram_ts = mnemos_core::parse_timestamp_rfc3339(&candidate.timestamp);
            let days_elapsed = (now_unix_secs - engram_ts) / 86400.0;
            let recency = (-candidate.decay_rate * days_elapsed).exp().max(0.01);
            let same_domain =
                domain_reward_allowed(candidate.domain.as_deref(), recall_domain_for(scope));
            let gate = if same_domain {
                reward_context_gate(&self.last_query_embedding, &candidate.reward_context)
            } else {
                0.0
            };
            let decay = reward_decay(&candidate.reward_updated_at, now_unix_secs);
            let reward_factor =
                (1.0 + candidate.reward_score * gate * decay).clamp(0.25, 4.0);
            seed_results.push(ResonanceResult {
                engram_id: *id,
                // Transferred activation already encodes the path
                // (seed semantic × edge weights × decay); identity,
                // contradiction and learned reward shape it like CRR factors.
                resonance_score: act
                    * identity_alignment
                    * contradiction_factor
                    * reward_factor,
                episode_raw: candidate.episode_raw,
                emotional_charge: candidate.emotional_charge,
                importance_score: candidate.importance_score,
                identity_alignment,
                semantic_sim: 1.0 - candidate.distance,
                recency_weight: recency,
                reward_score: candidate.reward_score,
                reward_factor,
                seq_head: candidate.seq_head,
                seq_pos: candidate.seq_pos,
                document_id: candidate.document_id,
                chunk_ord: candidate.chunk_ord,
                domain: candidate.domain.clone(),
                artifacts: Vec::new(),
                documents: Vec::new(),
            });
            wave_added += 1;
        }
        mnemos_telemetry::global().record(
            "mnemos-retrieval",
            "recall_stimulated.wave",
            true,
            &format!("added={wave_added} skipped={wave_skipped}"),
        );

        // Fold per-label wave credit into the seed attributions, then rewrite
        // the ledger entry for this recall so `reward` updates EVERY edge type
        // the recall actually traversed (not just IDX_RECALLS).
        let mut combined = self.last_attributions.clone();
        if combined.len() < 8 {
            combined.resize(8, 0.0);
        }
        for (idx, (sum, count)) in &label_credit {
            if *idx < combined.len() && *count > 0 {
                combined[*idx] = sum / (*count as f64);
            }
        }
        self.last_attributions.clone_from(&combined);
        let engram_ids: Vec<EngramId> = seed_results.iter().map(|r| r.engram_id).collect();
        let features: Vec<Vec<f64>> = seed_results
            .iter()
            .enumerate()
            .map(|(i, r)| mnemos_reranker::features_from_result(r, i))
            .collect();
        self.last_engram_ids.clone_from(&engram_ids);
        self.last_features.clone_from(&features);
        if let Some(id) = self.last_recall_id() {
            self.ledger.insert(
                id,
                RecallLedger {
                    attributions: combined,
                    engram_ids,
                    query_embedding: self.last_query_embedding.clone(),
                    features,
                },
            );
        }

        // Optional learned reranker, relevance floor, resort, truncate.
        self.apply_reranker(&mut seed_results);
        apply_relevance_floor(&mut seed_results);
        seed_results.sort_by(|a, b| {
            b.resonance_score
                .partial_cmp(&a.resonance_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        seed_results.truncate(limit);
        Self::log_recall_candidates(self.last_recall_id(), &seed_results);
        Ok(seed_results)
    }
}

#[cfg(test)]
mod tests;
