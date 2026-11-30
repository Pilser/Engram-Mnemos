//! `memory_keep` is consulted only for the ambiguous retention band.
//!
//! Clear-cut rows keep the deterministic Ebbinghaus path. Applying this
//! predicate to every engram would make consolidation one API call per row.

use mnemos_core::ConsolidationConfig;
use mnemos_decision_gateway::{
    Answer, AnswerValue, DecisionKind, DecisionRequest, Gateway, Question,
};
use serde_json::{json, Value};

/// Probability at or below which an engram is not worth keeping.
const KEEP_THRESHOLD: f64 = 0.5;

#[derive(Debug, Clone)]
pub(crate) struct KeepCandidate<'a> {
    pub id: u64,
    pub retention: f64,
    pub importance: f64,
    pub episode_raw: &'a str,
}

/// Retention strictly between the prune and compress thresholds. Rows
/// outside this band are decided by the deterministic rules, as today.
#[must_use]
pub(crate) fn in_ambiguous_band(config: &ConsolidationConfig, retention: f64) -> bool {
    retention >= config.prune_retention && retention < config.compress_retention
}

/// One batched request over the ambiguous engrams only.
pub(crate) fn build_request(candidates: &[KeepCandidate<'_>]) -> DecisionRequest {
    let questions = candidates
        .iter()
        .enumerate()
        .map(|(index, _)| Question::Predicate {
            name: format!("memory_keep_{index}"),
            instructions: "Is `engram` still worth keeping?".to_string(),
            criteria: None,
        })
        .collect();
    let rows: Vec<Value> = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            let preview: String = candidate.episode_raw.chars().take(160).collect();
            json!({
                "index": index,
                "id": candidate.id,
                "retention": candidate.retention,
                "importance": candidate.importance,
                "episode_raw": preview,
            })
        })
        .collect();
    DecisionRequest {
        kind: DecisionKind::MemoryKeep,
        state: json!({ "engrams": rows }),
        questions,
        provider_override: None,
    }
}

/// Indices (into `candidates`) the gateway says to prune.
///
/// `None` means a gateway error or a missing answer: the caller applies
/// today's deterministic rules to the ambiguous rows instead.
pub(crate) async fn decide(
    gateway: &Gateway,
    candidates: &[KeepCandidate<'_>],
) -> Option<Vec<usize>> {
    let request = build_request(candidates);
    let answers = gateway.decide(&request).await.ok()?;
    let mut prune = Vec::new();
    for index in 0..candidates.len() {
        let name = format!("memory_keep_{index}");
        let value = answers
            .iter()
            .find(|answer| answer.name == name)
            .map(|answer| &answer.value);
        match value {
            Some(AnswerValue::Predicate { probability }) if *probability < KEEP_THRESHOLD => {
                prune.push(index);
            }
            Some(AnswerValue::Predicate { .. }) => {}
            _ => return None,
        }
    }
    Some(prune)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_core::DecisionsConfig;
    use mnemos_decision_gateway::{Answer, Gateway, MockProvider};
    use std::sync::Arc;

    fn config() -> ConsolidationConfig {
        ConsolidationConfig {
            prune_retention: 0.05,
            prune_importance: 0.1,
            compress_retention: 0.15,
            compress_importance: 0.3,
            promote_retention: 0.8,
            promote_min_activations: 20,
            mitosis_min_engrams: 10,
        }
    }

    /// A fixture with one clear prune row, one clear keep row and one row in
    /// the ambiguous middle: only the middle is sent to the gateway.
    #[test]
    fn only_ambiguous_rows_reach_the_request() {
        let cfg = config();
        assert!(!in_ambiguous_band(&cfg, 0.01)); // prune
        assert!(!in_ambiguous_band(&cfg, 0.90)); // promote/keep
        assert!(in_ambiguous_band(&cfg, 0.10)); // ambiguous middle

        let rows = [0.01_f64, 0.10, 0.90];
        let candidates: Vec<KeepCandidate<'_>> = rows
            .iter()
            .enumerate()
            .filter(|(_, retention)| in_ambiguous_band(&cfg, **retention))
            .map(|(index, retention)| KeepCandidate {
                id: index as u64 + 1,
                retention: *retention,
                importance: 0.2,
                episode_raw: "an engram in the middle",
            })
            .collect();
        assert_eq!(candidates.len(), 1);
        let request = build_request(&candidates);
        assert_eq!(request.questions.len(), 1);
        assert_eq!(request.questions[0].name(), "memory_keep_0");
        assert_eq!(request.state["engrams"][0]["id"], serde_json::json!(2));
        request.validate().expect("request validates");
    }

    #[tokio::test]
    async fn one_gateway_call_for_the_whole_batch() {
        let provider = Arc::new(MockProvider::new("mock"));
        provider.script(vec![vec![
            Answer {
                name: "memory_keep_0".to_string(),
                value: AnswerValue::Predicate { probability: 0.2 },
                model_version: "mock".to_string(),
            },
            Answer {
                name: "memory_keep_1".to_string(),
                value: AnswerValue::Predicate { probability: 0.9 },
                model_version: "mock".to_string(),
            },
        ]]);
        let decisions_config = DecisionsConfig {
            cache_path: String::new(),
            ..DecisionsConfig::default()
        };
        let gateway = Gateway::new(&decisions_config, Box::new(provider.clone())).expect("gateway");
        let candidates = vec![
            KeepCandidate {
                id: 1,
                retention: 0.10,
                importance: 0.2,
                episode_raw: "first",
            },
            KeepCandidate {
                id: 2,
                retention: 0.11,
                importance: 0.2,
                episode_raw: "second",
            },
        ];
        let prune = decide(&gateway, &candidates).await.expect("decision");
        assert_eq!(prune, vec![0]);
        assert_eq!(provider.calls(), 1, "all ambiguous rows share ONE call");
    }

    #[tokio::test]
    async fn gateway_failure_is_not_mistaken_for_a_keep_verdict() {
        let provider = Arc::new(MockProvider::new("mock"));
        // No scripted response → the gateway degrades.
        let decisions_config = DecisionsConfig {
            cache_path: String::new(),
            ..DecisionsConfig::default()
        };
        let gateway = Gateway::new(&decisions_config, Box::new(provider)).expect("gateway");
        let candidates = [KeepCandidate {
            id: 1,
            retention: 0.10,
            importance: 0.2,
            episode_raw: "first",
        }];
        assert!(decide(&gateway, &candidates).await.is_none());
    }
}
