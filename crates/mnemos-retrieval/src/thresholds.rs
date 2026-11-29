use mnemos_core::ResonanceResult;

/// Minimum semantic similarity for a recall hit to count as relevant.
///
/// Below this the memory is treated as "not known" and the caller answers
/// `I don't know` instead of returning an off-topic match. Override with
/// `MNEMOS_RECALL_MIN_SIM` (default `0.70`; `0.0` disables the floor).
#[must_use]
pub fn recall_min_similarity() -> f64 {
    std::env::var("MNEMOS_RECALL_MIN_SIM")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| (0.0..=1.0).contains(v))
        .unwrap_or(0.70)
}

/// Minimum resonance score for a recall hit (secondary floor).
///
/// Override with `MNEMOS_RECALL_MIN_SCORE` (default `0.0` = disabled).
#[must_use]
pub fn recall_min_score() -> f64 {
    std::env::var("MNEMOS_RECALL_MIN_SCORE")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| *v >= 0.0)
        .unwrap_or(0.0)
}

/// Keep only hits that clear the relevance floors.
///
/// The similarity floor is applied to *effective* relevance
/// (`semantic_sim * reward_factor`), so a memory strongly marked irrelevant in
/// a similar context can actually be withheld instead of merely down-ranked.
pub(crate) fn apply_relevance_floor(results: &mut Vec<ResonanceResult>) {
    let min_sim = recall_min_similarity();
    let min_score = recall_min_score();
    results.retain(|r| {
        let effective = r.semantic_sim * r.reward_factor;
        effective >= min_sim && r.resonance_score >= min_score
    });
}

/// Path of the JSONL feedback log (reranker training data).
///
/// Override with `MNEMOS_FEEDBACK_LOG`; empty disables logging.
#[must_use]
pub fn feedback_log_path() -> String {
    std::env::var("MNEMOS_FEEDBACK_LOG")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/feedback.jsonl".to_string())
}
