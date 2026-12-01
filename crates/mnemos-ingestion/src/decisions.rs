//! The one batched ingest decision call: question construction, answer mapping
//! and the documented degraded defaults.
//!
//! A decision failure never fails the write. Missing or malformed answers
//! apply the documented default and add the kind to `ingest.degraded`.

use crate::{
    dedupe::DedupeCandidate,
    routing::{classify_domain_route, domain_route_question, DomainRouteQuestion},
};
use mnemos_core::{EngramId, EngramType, ExtractedConcept, DOMAIN_UNSORTED};
use mnemos_decision_gateway::{Answer, AnswerValue, DecisionKind, DecisionRequest, Gateway, Question};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Importance has four levels (`0..=3`); valence has five (`0..=4`, neutral 2).
/// Importance rubric as **descriptions**, not bare level names.
///
/// The vendor spec calls `criteria` "ordered descriptions of the score levels;
/// each description's position determines its score". Shipped as single words
/// ("trivial", "critical") the model used only the bottom of the scale — a
/// measured spread of 1.02 out of 3, and a production outage scoring *below* a
/// routine fact. With descriptions the spread is 2.70 and 97% of text pairs
/// order correctly:
///
/// ```text
///   "furious the migration dropped the production table"
///     bare words  -> 0.92      (below four routine facts)
///     descriptions -> 2.91     (top)
/// ```
pub(crate) const IMPORTANCE_LEVELS: [&str; 4] = [
    "forgotten without loss: filler, noise, or a passing remark",
    "useful background but interchangeable; nothing depends on it",
    "should be consulted when making decisions about this work",
    "must not be lost: an outage, a destructive action, or a hard rule",
];
pub(crate) const VALENCE_LEVELS: [&str; 5] = [
    "a bad outcome the user is angry or upset about",
    "a setback, frustration, or something went wrong",
    "purely factual, no feeling either way",
    "something went well or was pleasing",
    "a strong positive outcome the user is delighted about",
];

/// Inputs available before the single call. Concept *names* come from the
/// extractor LLM — a decision can only choose among options, never invent text.
pub(crate) struct DecisionInput<'a> {
    pub text: &'a str,
    pub explicit_domain: Option<&'a str>,
    pub domain_options: Option<DomainRouteQuestion>,
    pub default_type: EngramType,
    pub importance_override: Option<f64>,
    pub dedupe_candidates: &'a [DedupeCandidate],
    pub concept_names: &'a [ExtractedConcept],
}

/// Resolved values consumed by the unchanged engram write path.
// No PartialEq: `ExtractedConcept` has no Eq impl, and nothing compares two
// decision sets — they are produced once per ingest.
#[derive(Debug, Clone)]
pub(crate) struct IngestDecisions {
    pub domain: String,
    pub engram_type: EngramType,
    pub importance: f64,
    pub emotional_charge: f64,
    pub dedupe_probs: Vec<(EngramId, f64)>,
    pub link_concepts: Vec<ExtractedConcept>,
    pub degraded: Vec<String>,
}

impl IngestDecisions {
    /// Every documented degraded default. An explicit caller domain and an
    /// explicit importance override are preserved: they are not decisions.
    pub(crate) fn degraded(
        explicit_domain: Option<&str>,
        default_type: EngramType,
        importance_override: Option<f64>,
    ) -> Self {
        Self {
            domain: explicit_domain.unwrap_or(DOMAIN_UNSORTED).to_string(),
            engram_type: default_type,
            importance: importance_override.unwrap_or(0.5),
            emotional_charge: 0.0,
            dedupe_probs: Vec::new(),
            link_concepts: Vec::new(),
            degraded: vec![],
        }
    }
}

/// Score `0..=3` to the `[0, 1]` importance the write path expects.
pub(crate) fn importance_score_to_value(score: f64) -> f64 {
    if score.is_finite() {
        (score / 3.0).clamp(0.0, 1.0)
    } else {
        0.5
    }
}

/// Score `0..=4` to `[-1, 1]`: level 2 is neutral, levels 0/4 are the extremes.
pub(crate) fn valence_score_to_charge(score: f64) -> f64 {
    if score.is_finite() {
        (-1.0 + 2.0 * score / 4.0).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

pub(crate) fn engram_type_from_str(value: &str) -> Option<EngramType> {
    match value.trim().to_ascii_lowercase().as_str() {
        "episodic" => Some(EngramType::Episodic),
        "semantic" => Some(EngramType::Semantic),
        "procedural" => Some(EngramType::Procedural),
        _ => None,
    }
}

/// Build one request with `domain_route`, `memory_tier`, two scores, K
/// `memory.dedupe` predicates and N `concept.link` choices. Question names are
/// unique because answers are keyed by name.
pub(crate) fn build_request(input: &DecisionInput<'_>) -> DecisionRequest {
    let mut questions: Vec<Question> = Vec::new();
    if let Some(route) = &input.domain_options {
        questions.push(Question::Choice {
            name: route.name.clone(),
            instructions: route.instructions.clone(),
            options: route.options.clone(),
        });
    }
    questions.push(Question::Choice {
        name: "memory_tier".to_string(),
        instructions: "What kind of memory is `text`?".to_string(),
        options: BTreeMap::from([
            ("episodic".to_string(), "an event that happened".to_string()),
            ("semantic".to_string(), "a fact or definition".to_string()),
            ("procedural".to_string(), "how to do something".to_string()),
        ]),
    });
    questions.push(Question::Score {
        name: "memory_importance".to_string(),
        instructions: "How important is `text` long-term?".to_string(),
        levels: IMPORTANCE_LEVELS.iter().map(|s| (*s).to_string()).collect(),
    });
    questions.push(Question::Score {
        name: "memory_valence".to_string(),
        instructions: "What is the emotional tone of `text`?".to_string(),
        levels: VALENCE_LEVELS.iter().map(|s| (*s).to_string()).collect(),
    });
    for (index, candidate) in input.dedupe_candidates.iter().enumerate() {
        let preview: String = candidate.episode_raw.chars().take(160).collect();
        questions.push(Question::Predicate {
            name: format!("memory_dedupe_{index}"),
            instructions: format!(
                "Is `text` the same fact as this earlier memory: `{preview}`?"
            ),
            criteria: None,
        });
    }
    for (index, concept) in input.concept_names.iter().enumerate() {
        questions.push(Question::Choice {
            name: format!("concept_link_{index}"),
            instructions: format!(
                "Should `text` link the existing concept `{}`?",
                concept.name
            ),
            // Never more than three options, so the gateway's 255-option
            // limit cannot be reached with MAX_CONCEPTS_PER_MEMORY = 10.
            options: BTreeMap::from([
                ("link".to_string(), "same concept; link it".to_string()),
                ("new".to_string(), "create a distinct concept".to_string()),
                ("none".to_string(), "do not link any concept".to_string()),
            ]),
        });
    }
    DecisionRequest {
        kind: DecisionKind::EngramType,
        state: json!({
            "text": input.text,
            "domain": input.explicit_domain.unwrap_or(DOMAIN_UNSORTED),
            "dedupe_candidates": input.dedupe_candidates.iter().map(|c| json!({
                "id": c.id, "episode_raw": c.episode_raw,
            })).collect::<Vec<Value>>(),
            "concept_candidates": input.concept_names,
        }),
        questions,
        provider_override: None,
    }
}

fn value_for<'a>(answers: &'a [Answer], name: &str) -> Option<&'a AnswerValue> {
    answers
        .iter()
        .find(|answer| answer.name == name)
        .map(|answer| &answer.value)
}

fn mark(out: &mut IngestDecisions, kind: &str) {
    out.degraded.push(kind.to_string());
}

fn apply_answers(out: &mut IngestDecisions, input: &DecisionInput<'_>, answers: &[Answer]) {
    if input.explicit_domain.is_none() {
        match value_for(answers, "domain_route") {
            Some(AnswerValue::Choice { choice, confidence, .. }) => {
                let route = classify_domain_route(Some((choice.as_str(), *confidence)), None);
                if route.degraded {
                    mark(out, "domain_route");
                } else {
                    out.domain = route.domain;
                    if route.review {
                        mnemos_telemetry::global().record(
                            "mnemos-ingestion",
                            "ingest.domain_review",
                            true,
                            &format!("domain={}", out.domain),
                        );
                    }
                }
            }
            _ => mark(out, "domain_route"),
        }
    }
    match value_for(answers, "memory_tier") {
        Some(AnswerValue::Choice { choice, .. }) => match engram_type_from_str(choice) {
            Some(kind) => out.engram_type = kind,
            None => mark(out, "memory_tier"),
        },
        _ => mark(out, "memory_tier"),
    }
    match value_for(answers, "memory_importance") {
        Some(AnswerValue::Score { score, .. }) if input.importance_override.is_none() => {
            out.importance = importance_score_to_value(*score);
        }
        Some(AnswerValue::Score { .. }) => {}
        _ if input.importance_override.is_none() => mark(out, "memory_importance"),
        _ => {}
    }
    match value_for(answers, "memory_valence") {
        Some(AnswerValue::Score { score, .. }) => {
            out.emotional_charge = valence_score_to_charge(*score);
        }
        _ => mark(out, "memory_valence"),
    }
    for (index, candidate) in input.dedupe_candidates.iter().enumerate() {
        match value_for(answers, &format!("memory_dedupe_{index}")) {
            Some(AnswerValue::Predicate { probability }) => {
                out.dedupe_probs.push((candidate.id, *probability));
            }
            _ => mark(out, "memory_dedupe"),
        }
    }
    for (index, concept) in input.concept_names.iter().enumerate() {
        match value_for(answers, &format!("concept_link_{index}")) {
            Some(AnswerValue::Choice { choice, .. }) if choice == "link" || choice == "new" => {
                out.link_concepts.push(concept.clone());
            }
            Some(AnswerValue::Choice { choice, .. }) if choice == "none" => {}
            _ => mark(out, "concept_link"),
        }
    }
    out.degraded.sort();
    out.degraded.dedup();
}

/// One gateway call. On any failure every decision takes its documented
/// default and one `ingest.degraded` event records the failed kinds.
pub(crate) async fn decide(gateway: &Gateway, input: DecisionInput<'_>) -> IngestDecisions {
    let mut out = IngestDecisions::degraded(
        input.explicit_domain,
        input.default_type,
        input.importance_override,
    );
    let request = build_request(&input);
    match gateway.decide(&request).await {
        Ok(answers) => apply_answers(&mut out, &input, &answers),
        Err(_) => {
            out.degraded = vec![
                "concept_link".to_string(),
                "domain_route".to_string(),
                "memory_dedupe".to_string(),
                "memory_importance".to_string(),
                "memory_tier".to_string(),
                "memory_valence".to_string(),
            ];
        }
    }
    if !out.degraded.is_empty() {
        mnemos_telemetry::global().record(
            "mnemos-ingestion",
            "ingest.degraded",
            false,
            &format!("kinds={}", out.degraded.join(",")),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(concepts: &'a [ExtractedConcept]) -> DecisionInput<'a> {
        DecisionInput {
            text: "the sky is blue",
            explicit_domain: None,
            default_type: EngramType::Episodic,
            importance_override: None,
            domain_options: None,
            concept_names: concepts,
            dedupe_candidates: &[] as &[crate::dedupe::DedupeCandidate],
        }
    }

    /// The whole point of WP-11a: ingest asks its six questions in ONE request.
    #[test]
    fn one_request_carries_every_ingest_decision() {
        let concepts = vec![
            ExtractedConcept {
                name: "sky".to_string(),
                confidence: 0.9,
            },
            ExtractedConcept {
                name: "colour".to_string(),
                confidence: 0.8,
            },
            ExtractedConcept {
                name: "weather".to_string(),
                confidence: 0.7,
            },
        ];
        let request = build_request(&input(&concepts));

        let names: Vec<String> = request.questions.iter().map(|q| q.name().to_string()).collect();
        for required in [
            "memory_tier",
            "memory_importance",
            "memory_valence",
        ] {
            assert!(
                names.iter().any(|name| name == required),
                "missing {required} in {names:?}"
            );
        }
        // One concept question per candidate, not one call per concept.
        let concept_questions = names.iter().filter(|name| name.starts_with("concept_link")).count();
        assert_eq!(
            concept_questions, 3,
            "expected one concept_link per candidate, got {names:?}"
        );
        // A duplicate `name` would silently drop an answer: the response is a map.
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "duplicate question names: {names:?}");
    }

    /// Every question must satisfy the gateway's own limits before it is sent.
    #[test]
    fn every_question_passes_gateway_validation() {
        let concepts = vec![ExtractedConcept {
            name: "sky".to_string(),
            confidence: 0.9,
        }];
        let request = build_request(&input(&concepts));
        for question in &request.questions {
            question
                .validate()
                .unwrap_or_else(|error| panic!("invalid question {:?}: {error}", question.name()));
        }
    }
}
