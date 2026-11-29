use crate::scope::domain_reward_allowed;
use mnemos_core::{EngramCandidate, ResonanceResult};

/// Context gate in `[0, 1]` for a learned reward: cosine between the current
/// query and the context the reward was recorded in.
///
/// `1.0` when the memory has no stored context (ungated / legacy) or the query
/// embedding is unavailable, so a negative on one topic only suppresses the
/// memory for *similar* queries and not for every future query.
pub(crate) fn reward_context_gate(query_embedding: &[f32], reward_context: &[f32]) -> f64 {
    if reward_context.is_empty() || query_embedding.is_empty() {
        return 1.0;
    }
    let cos = mnemos_core::cosine_similarity(query_embedding, reward_context);
    cos.clamp(0.0, 1.0)
}

/// Time decay for a learned reward: `exp(-0.01 * days_since_update)`.
///
/// Stale feedback fades so the memory is not permanently buried.
pub(crate) fn reward_decay(reward_updated_at: &str, now_unix_secs: f64) -> f64 {
    if reward_updated_at.is_empty() {
        return 1.0;
    }
    let ts = mnemos_core::parse_timestamp_rfc3339(reward_updated_at);
    let days = (now_unix_secs - ts) / 86400.0;
    (-0.01 * days).exp().clamp(0.0, 1.0)
}

/// Six-factor CRR scoring over vector-search candidates.
///
/// * `semantic_sims[i]` should be `1.0 - candidates[i].distance`; a missing
///   entry defaults to `0.5` (neutral).
/// * `alignments[i]` is the graph-derived identity alignment for
///   `candidates[i]` (see [`identity_alignment_for`]); a missing entry
///   defaults to `1.0` (neutral).
/// * `query_embedding` gates the learned per-engram reward by context
///   similarity (see [`reward_context_gate`]); pass `&[]` to disable gating.
/// * `recall_domain` is the requested reward frame: a candidate learned in a
///   different domain gets a neutral reward gate (`0.0`), so a negative
///   reward in `medicine` cannot bury a memory in `cooking`. `None` keeps the
///   legacy (ungated-by-domain) behaviour.
/// * `contradiction_flag` halves the score (`* 0.5`), otherwise `* 1.0`.
#[must_use]
pub fn compute_resonance_with_alignment(
    candidates: &[EngramCandidate],
    semantic_sims: &[f64],
    now_unix_secs: f64,
    alignments: &[f64],
    query_embedding: &[f32],
    recall_domain: Option<&str>,
) -> Vec<ResonanceResult> {
    let mut results: Vec<ResonanceResult> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            // Factor 1: semantic similarity (from vector search).
            let semantic = semantic_sims.get(i).copied().unwrap_or(0.5);

            // Factor 2: recency — per-engram Ebbinghaus weight
            // (doc 06: exp(-decay_rate * days), floored; same decay_rate
            // the consolidation loop thresholds on).
            let engram_ts = mnemos_core::parse_timestamp_rfc3339(&c.timestamp);
            let days_elapsed = (now_unix_secs - engram_ts) / 86400.0;
            let recency = (-c.decay_rate * days_elapsed).exp().max(0.01);

            // Factor 3: emotional charge amplification.
            let emotional_boost = 1.0 + c.emotional_charge.abs();

            // Factor 4: identity alignment (graph-derived; neutral when absent).
            let identity_alignment = alignments.get(i).copied().unwrap_or(1.0);

            // Factor 5: contradiction penalty.
            let contradiction_factor = if c.contradiction_flag { 0.5 } else { 1.0 };

            // Factor 6: learned per-engram reward, gated by context similarity
            // and decayed over time. Neutral at 0.0; bounded so one memory can
            // neither dominate nor be erased.
            let same_domain = domain_reward_allowed(c.domain.as_deref(), recall_domain);
            let gate = if same_domain {
                reward_context_gate(query_embedding, &c.reward_context)
            } else {
                0.0
            };
            let decay = reward_decay(&c.reward_updated_at, now_unix_secs);
            let gated_reward = c.reward_score * gate * decay;
            let reward_factor = (1.0 + gated_reward).clamp(0.25, 4.0);

            let resonance = semantic
                * recency
                * emotional_boost
                * identity_alignment
                * contradiction_factor
                * reward_factor;

            ResonanceResult {
                engram_id: c.id,
                resonance_score: resonance,
                episode_raw: c.episode_raw.clone(),
                emotional_charge: c.emotional_charge,
                importance_score: c.importance_score,
                identity_alignment,
                semantic_sim: semantic,
                recency_weight: recency,
                reward_score: c.reward_score,
                reward_factor,
                seq_head: c.seq_head,
                seq_pos: c.seq_pos,
                document_id: c.document_id,
                chunk_ord: c.chunk_ord,
                domain: c.domain.clone(),
                artifacts: Vec::new(),
                documents: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    // Doc Step 4: highest resonance first (NaN-safe; recall() re-sorts anyway).
    results.sort_by(|a, b| {
        b.resonance_score
            .partial_cmp(&a.resonance_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    results
}

/// Five-factor CRR scoring with neutral identity alignment.
///
/// Backward-compatible wrapper over [`compute_resonance_with_alignment`]
/// (all-`1.0` alignments); prefer the `_with_alignment` form once the
/// identity graph is reachable.
#[must_use]
pub fn compute_resonance(
    candidates: &[EngramCandidate],
    semantic_sims: &[f64],
    now_unix_secs: f64,
) -> Vec<ResonanceResult> {
    let neutral = vec![1.0; candidates.len()];
    compute_resonance_with_alignment(candidates, semantic_sims, now_unix_secs, &neutral, &[], None)
}

#[cfg(test)]
mod tests;
