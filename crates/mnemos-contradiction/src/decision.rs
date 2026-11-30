//! One batched gateway call decides which candidate pairs contradict.
//!
//! The embedding prefilter stays local arithmetic. Two predicates are asked
//! per candidate pair in a *single* request: `contradicts_candidate_*` decides
//! whether the statements are about the same question, and `contradicts_*` is
//! the verified verdict. Prose is the only LLM work left, and it runs only
//! for pairs whose verified probability clears [`EXPLAIN_THRESHOLD`].

use mnemos_decision_gateway::{
    Answer, AnswerValue, CriteriaText, DecisionKind, DecisionRequest, Gateway, Question,
};

/// Verified probability above which the LLM is asked to write an explanation.
pub(crate) const EXPLAIN_THRESHOLD: f64 = 0.7;
/// Candidate probability required before a pair is verified.
const CANDIDATE_THRESHOLD: f64 = 0.5;

/// A pair whose verified probability cleared the decision threshold.
#[derive(Debug, Clone)]
pub(crate) struct VerifiedPair {
    pub index: usize,
    pub probability: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct ContradictionDecisions {
    pub verified: Vec<VerifiedPair>,
    /// Missing answers or a provider failure. The caller falls back to the
    /// legacy `verify_pair` LLM path, which is today's behaviour.
    pub degraded: bool,
}

fn criteria() -> CriteriaText {
    CriteriaText {
        r#true: Some("they address the same question".to_string()),
        r#false: Some("they address different aspects".to_string()),
    }
}

fn value_for<'a>(answers: &'a [Answer], name: &str) -> Option<&'a AnswerValue> {
    answers.iter().find(|answer| answer.name == name).map(|answer| &answer.value)
}

/// Build one request carrying both predicates for every candidate pair.
pub(crate) fn build_request(pairs: &[(&str, &str)]) -> DecisionRequest {
    let mut questions = Vec::with_capacity(pairs.len().saturating_mul(2));
    for index in 0..pairs.len() {
        questions.push(Question::Predicate {
            name: format!("contradicts_candidate_{index}"),
            instructions: "Could these two statements conflict about the same specific topic?"
                .to_string(),
            criteria: Some(criteria()),
        });
        questions.push(Question::Predicate {
            name: format!("contradicts_{index}"),
            instructions:
                "Do these two statements contradict each other about the same specific topic?"
                    .to_string(),
            criteria: Some(criteria()),
        });
    }
    let states = pairs
        .iter()
        .enumerate()
        .map(|(index, (a, b))| {
            serde_json::json!({
                "index": index,
                "statement_a": a,
                "statement_b": b,
            })
        })
        .collect::<Vec<serde_json::Value>>();
    DecisionRequest {
        kind: DecisionKind::MemoryContradicts,
        state: serde_json::json!({ "pairs": states }),
        questions,
        provider_override: None,
    }
}

/// Resolve all candidate pairs in one gateway call. A degraded result carries
/// no verified pairs so the caller takes the legacy path unchanged.
pub(crate) async fn decide(gateway: &Gateway, pairs: &[(&str, &str)]) -> ContradictionDecisions {
    let request = build_request(pairs);
    let answers = match gateway.decide(&request).await {
        Ok(answers) => answers,
        Err(_) => {
            return ContradictionDecisions {
                verified: Vec::new(),
                degraded: true,
            }
        }
    };
    let mut verified = Vec::new();
    let mut degraded = false;
    for index in 0..pairs.len() {
        let is_candidate = match value_for(&answers, &format!("contradicts_candidate_{index}")) {
            Some(AnswerValue::Predicate { probability }) => *probability >= CANDIDATE_THRESHOLD,
            _ => {
                degraded = true;
                false
            }
        };
        if !is_candidate {
            continue;
        }
        match value_for(&answers, &format!("contradicts_{index}")) {
            Some(AnswerValue::Predicate { probability }) if *probability > EXPLAIN_THRESHOLD => {
                verified.push(VerifiedPair {
                    index,
                    probability: *probability,
                });
            }
            Some(AnswerValue::Predicate { .. }) => {}
            _ => degraded = true,
        }
    }
    ContradictionDecisions { verified, degraded }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_core::DecisionsConfig;
    use mnemos_decision_gateway::{Answer, Gateway, MockProvider};
    use std::sync::Arc;

    fn predicate_answer(name: &str, probability: f64) -> Answer {
        Answer {
            name: name.to_string(),
            value: AnswerValue::Predicate { probability },
            model_version: "mock".to_string(),
        }
    }

    #[test]
    fn one_request_carries_both_predicates_for_every_pair() {
        let request = build_request(&[("a", "b"), ("c", "d")]);
        assert_eq!(request.questions.len(), 4);
        let names: Vec<&str> = request.questions.iter().map(|q| q.name()).collect();
        assert_eq!(
            names,
            vec![
                "contradicts_candidate_0",
                "contradicts_0",
                "contradicts_candidate_1",
                "contradicts_1",
            ]
        );
        request.validate().expect("request validates");
        for question in &request.questions {
            question.validate().expect("question validates");
        }
    }

    #[tokio::test]
    async fn one_gateway_call_decides_every_pair() {
        let provider = Arc::new(MockProvider::new("mock"));
        provider.script(vec![vec![
            predicate_answer("contradicts_candidate_0", 0.9),
            predicate_answer("contradicts_0", 0.8),
            // Second pair fails the cheap candidate predicate.
            predicate_answer("contradicts_candidate_1", 0.2),
            predicate_answer("contradicts_1", 0.9),
        ]]);
        let config = DecisionsConfig {
            cache_path: String::new(),
            ..DecisionsConfig::default()
        };
        let gateway = Gateway::new(&config, Box::new(provider.clone())).expect("gateway");
        let decisions = decide(&gateway, &[("a", "b"), ("c", "d")]).await;
        assert!(!decisions.degraded);
        assert_eq!(decisions.verified.len(), 1);
        assert_eq!(decisions.verified[0].index, 0);
        assert_eq!(provider.calls(), 1, "all pairs share ONE gateway call");
    }

    #[tokio::test]
    async fn gateway_failure_is_degraded_without_inventing_a_verdict() {
        let provider = Arc::new(MockProvider::new("mock"));
        // No scripted response: the mock refuses to invent answers.
        let config = DecisionsConfig {
            cache_path: String::new(),
            ..DecisionsConfig::default()
        };
        let gateway = Gateway::new(&config, Box::new(provider.clone())).expect("gateway");
        let decisions = decide(&gateway, &[("a", "b")]).await;
        assert!(decisions.degraded);
        assert!(decisions.verified.is_empty());
        assert_eq!(provider.calls(), 1);
    }
}
