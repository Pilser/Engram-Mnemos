//! `recall.relevance` predicates replace the linear reranker call.
//!
//! One request carries N `relevant_{i}` predicates plus one `answerable`
//! predicate, so abstention is a decision rather than a fixed `0.70` floor.
//! A wide top-score margin skips the API entirely (the fast path). Any
//! gateway failure falls back to CRR-only ordering — a recall never fails
//! because a provider is down.

use crate::pipeline::RetrievalPipeline;
use mnemos_core::ResonanceResult;
use mnemos_decision_gateway::{
    Answer, AnswerValue, DecisionKind, DecisionRequest, Gateway, Question,
};
use serde_json::{json, Value};

/// Default top-score margin that makes the decision call unnecessary.
const DEFAULT_DECISION_MARGIN: f64 = 0.20;
/// Predicate probability at or above which a candidate is kept.
const RELEVANT_THRESHOLD: f64 = 0.5;

/// Override the margin with `MNEMOS_RECALL_DECISION_MARGIN`.
#[must_use]
pub(crate) fn decision_margin() -> f64 {
    std::env::var("MNEMOS_RECALL_DECISION_MARGIN")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| *v >= 0.0)
        .unwrap_or(DEFAULT_DECISION_MARGIN)
}

/// Confidence gate: a clear winner (or a single result) needs no API call.
///
/// Scores are scanned rather than indexed: CRR results are not necessarily
/// sorted when this runs (both recall paths sort *after* this step).
#[must_use]
pub(crate) fn confidence_gate_skips_decision(results: &[ResonanceResult]) -> bool {
    if results.len() < 2 {
        return true;
    }
    let mut top = f64::NEG_INFINITY;
    let mut second = f64::NEG_INFINITY;
    for result in results {
        let score = result.resonance_score;
        if score > top {
            second = top;
            top = score;
        } else if score > second {
            second = score;
        }
    }
    (top - second) >= decision_margin()
}

/// One request with N relevance predicates and one abstention predicate.
/// Question names are unique because gateway answers are keyed by name.
pub(crate) fn build_request(query: &str, results: &[ResonanceResult]) -> DecisionRequest {
    let mut state = serde_json::Map::new();
    state.insert("query".to_string(), json!(query));
    let mut questions = Vec::with_capacity(results.len() + 1);
    for (index, result) in results.iter().enumerate() {
        let key = format!("candidate_{index}");
        let preview: String = result.episode_raw.chars().take(160).collect();
        state.insert(key.clone(), json!(preview));
        questions.push(Question::Predicate {
            name: format!("relevant_{index}"),
            instructions: format!("Does `{key}` help answer `query`?"),
            criteria: None,
        });
    }
    questions.push(Question::Predicate {
        name: "answerable".to_string(),
        instructions: "Can `query` be answered from these candidate memories?".to_string(),
        criteria: None,
    });
    DecisionRequest {
        kind: DecisionKind::RecallRelevance,
        state: Value::Object(state),
        questions,
        provider_override: None,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RecallDecision {
    /// One entry per input candidate; `true` keeps the row.
    pub keep: Vec<bool>,
    pub answerable: bool,
    /// Degraded means CRR-only: the caller changes no ordering and drops no row.
    pub degraded: bool,
}

impl RecallDecision {
    pub(crate) fn degraded(len: usize) -> Self {
        Self {
            keep: vec![true; len],
            answerable: true,
            degraded: true,
        }
    }
}

fn value_for<'a>(answers: &'a [Answer], name: &str) -> Option<&'a AnswerValue> {
    answers.iter().find(|answer| answer.name == name).map(|answer| &answer.value)
}

/// Resolve every candidate in ONE gateway call.
pub(crate) async fn decide(
    gateway: &Gateway,
    query: &str,
    results: &[ResonanceResult],
) -> RecallDecision {
    let request = build_request(query, results);
    let answers = match gateway.decide(&request).await {
        Ok(answers) => answers,
        Err(_) => return RecallDecision::degraded(results.len()),
    };
    let mut keep = Vec::with_capacity(results.len());
    for index in 0..results.len() {
        match value_for(&answers, &format!("relevant_{index}")) {
            Some(AnswerValue::Predicate { probability }) => {
                keep.push(*probability >= RELEVANT_THRESHOLD);
            }
            _ => return RecallDecision::degraded(results.len()),
        }
    }
    let answerable = match value_for(&answers, "answerable") {
        Some(AnswerValue::Predicate { probability }) => *probability >= RELEVANT_THRESHOLD,
        _ => return RecallDecision::degraded(results.len()),
    };
    RecallDecision {
        keep,
        answerable,
        degraded: false,
    }
}

/// Apply the decision to already-CRR-sorted results. A degraded decision is
/// a deliberate no-op so the CRR ordering is byte-for-byte unchanged.
pub(crate) fn apply(results: &mut Vec<ResonanceResult>, decision: &RecallDecision) {
    if decision.degraded {
        return;
    }
    if !decision.answerable {
        results.clear();
        return;
    }
    let mut index = 0;
    results.retain(|_| {
        let keep = decision.keep.get(index).copied().unwrap_or(true);
        index += 1;
        keep
    });
}

impl RetrievalPipeline {
    /// Replace `apply_reranker` at both recall call sites. Best-effort: any
    /// failure leaves CRR-only ordering and records `recall.degraded`.
    pub(crate) async fn apply_recall_decisions(
        &mut self,
        query: &str,
        results: &mut Vec<ResonanceResult>,
    ) {
        self.last_recall_degraded = false;
        let Some(gateway) = self.gateway.clone() else {
            return;
        };
        if confidence_gate_skips_decision(results) {
            return;
        }
        let decision = decide(&gateway, query, results).await;
        self.last_recall_degraded = decision.degraded;
        if decision.degraded {
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "recall.degraded",
                false,
                "gateway unavailable; CRR-only ordering",
            );
        }
        apply(results, &decision);
    }

    /// Whether the most recent recall had to fall back to CRR-only.
    #[must_use]
    pub fn last_recall_degraded(&self) -> bool {
        self.last_recall_degraded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_core::DecisionsConfig;
    use mnemos_decision_gateway::{Answer, MockProvider};
    use std::sync::Arc;

    fn result(id: u64, score: f64) -> ResonanceResult {
        ResonanceResult {
            engram_id: id,
            resonance_score: score,
            episode_raw: format!("memory {id}"),
            emotional_charge: 0.0,
            importance_score: 0.5,
            identity_alignment: 1.0,
            semantic_sim: 0.9,
            recency_weight: 1.0,
            reward_score: 0.0,
            reward_factor: 1.0,
            seq_head: None,
            seq_pos: None,
            document_id: None,
            chunk_ord: None,
            domain: None,
            artifacts: Vec::new(),
            documents: Vec::new(),
        }
    }

    fn predicate(name: &str, probability: f64) -> Answer {
        Answer {
            name: name.to_string(),
            value: AnswerValue::Predicate { probability },
            model_version: "mock".to_string(),
        }
    }

    /// A large top-score margin skips the gateway entirely.
    #[test]
    fn confidence_gate_skips_obvious_winner() {
        let margin = decision_margin();
        assert!(confidence_gate_skips_decision(&[result(1, 0.9), result(2, 0.9 - margin - 0.01)]));
        if margin > 0.0 {
            assert!(!confidence_gate_skips_decision(&[result(1, 0.9), result(2, 0.9 - margin / 2.0)]));
        }
        assert!(confidence_gate_skips_decision(&[result(1, 0.9)]));
    }

    /// 20 candidates → 21 questions in ONE request, never 20 calls.
    #[test]
    fn twenty_candidates_are_one_request() {
        let results: Vec<ResonanceResult> = (0..20).map(|i| result(i as u64, 0.9)).collect();
        let request = build_request("what is remote work?", &results);
        assert_eq!(request.questions.len(), 21);
        assert_eq!(request.questions[20].name(), "answerable");
        assert_eq!(request.state["candidate_19"], serde_json::json!("memory 19"));
        request.validate().expect("request validates");
        let names: Vec<&str> = request.questions.iter().map(|q| q.name()).collect();
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "duplicate question names");
    }

    #[tokio::test]
    async fn twenty_candidate_recall_makes_exactly_one_gateway_call() {
        let provider = Arc::new(MockProvider::new("mock"));
        let mut answers: Vec<Answer> =
            (0..20).map(|i| predicate(&format!("relevant_{i}"), 0.9)).collect();
        answers.push(predicate("answerable", 0.9));
        provider.script(answers);
        let config = DecisionsConfig {
            cache_path: String::new(),
            ..DecisionsConfig::default()
        };
        let gateway = Gateway::new(&config, Box::new(provider.clone())).expect("gateway");
        let results: Vec<ResonanceResult> = (0..20).map(|i| result(i as u64, 0.9)).collect();
        let decision = decide(&gateway, "query", &results).await;
        assert!(!decision.degraded);
        assert_eq!(decision.keep.len(), 20);
        assert!(decision.answerable);
        assert_eq!(provider.calls(), 1, "one batched call for the whole recall");
    }

    /// Degraded ordering is exactly the CRR order: no reorder, no dropping.
    #[test]
    fn degraded_path_is_crr_identical() {
        let mut results = vec![result(7, 0.95), result(3, 0.80), result(11, 0.70)];
        let before: Vec<u64> = results.iter().map(|r| r.engram_id).collect();
        // Compute the length first: `degraded(&mut results)` would borrow both
        // mutably and immutably in one expression.
        let len = results.len();
        apply(&mut results, &RecallDecision::degraded(len));
        let after: Vec<u64> = results.iter().map(|r| r.engram_id).collect();
        assert_eq!(after, before);
        assert_eq!(results[0].resonance_score, 0.95);
    }

    #[test]
    fn abstention_clears_results() {
        let mut results = vec![result(1, 0.9), result(2, 0.8)];
        apply(
            &mut results,
            &RecallDecision {
                keep: vec![true, true],
                answerable: false,
                degraded: false,
            },
        );
        assert!(results.is_empty());
    }
}
