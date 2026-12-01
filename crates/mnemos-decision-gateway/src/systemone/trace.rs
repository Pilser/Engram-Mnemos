//! Provider call tracing: what was asked, what came back.
//!
//! Split out of `systemone.rs` when that file crossed the 500-line cap.
//!
//! The purpose is drift detection. A decision model that keeps answering, but
//! starts answering *differently*, is invisible in a latency counter and in a
//! ranking score — the only way to see it is to record the question names and
//! the probabilities that came back, so two runs can be compared.
//!
//! Recorded: the requested model alias, the alias the provider said answered
//! (they can differ, and the answer is the version), question names and types,
//! each answer's value, token usage, latency.
//!
//! **Not** recorded: `state`, `instructions`, or any free text. The decision
//! state carries the caller's memory content, and telemetry is a file an
//! operator reads and shares. Names and numbers separate "said 0.94" from "said
//! 0.12"; the text does not add to that and does add exposure.

use std::collections::HashMap;

use serde_json::Value;

use crate::{Answer, AnswerValue, DecisionRequest, ProviderOptions, Result};

use super::WireUsage;

/// Record one decision round-trip for drift inspection.
pub(crate) fn record_decision_trace(
    options: &ProviderOptions,
    req: &DecisionRequest,
    body: &Value,
    outcome: &Result<(Vec<Answer>, WireUsage)>,
    elapsed_ms: u64,
) {
    let mut meta: HashMap<String, String> = HashMap::new();
    meta.insert("kind".to_string(), req.kind.to_string());
    meta.insert("model_requested".to_string(), options.model.clone());
    if let Some(questions) = body.get("questions").and_then(Value::as_object) {
        meta.insert(
            "questions".to_string(),
            questions
                .iter()
                .map(|(name, spec)| {
                    let kind = spec
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    format!("{name}:{kind}")
                })
                .collect::<Vec<_>>()
                .join(","),
        );
        meta.insert("question_count".to_string(), questions.len().to_string());
    }

    let (ok, detail) = match outcome {
        Ok((answers, usage)) => {
            meta.insert(
                "model_answered".to_string(),
                answers
                    .first()
                    .map(|answer| answer.model_version.clone())
                    .unwrap_or_default(),
            );
            meta.insert("input_tokens".to_string(), usage.input_tokens.to_string());
            meta.insert("output_tokens".to_string(), usage.output_tokens.to_string());
            meta.insert(
                "answers".to_string(),
                answers
                    .iter()
                    .map(|answer| match &answer.value {
                        AnswerValue::Predicate { probability } => {
                            format!("{}={probability:.3}", answer.name)
                        }
                        AnswerValue::Choice {
                            choice,
                            confidence,
                            ..
                        } => format!("{}={choice}({confidence:.2})", answer.name),
                        AnswerValue::Score {
                            score,
                            confidence,
                            ..
                        } => format!("{}={score:.2}({confidence:.2})", answer.name),
                    })
                    .collect::<Vec<_>>()
                    .join(","),
            );
            (
                true,
                format!(
                    "kind={} n={} model={}",
                    req.kind,
                    answers.len(),
                    answers
                        .first()
                        .map_or("-", |answer| answer.model_version.as_str())
                ),
            )
        }
        Err(error) => (false, format!("kind={} failure={error}", req.kind)),
    };

    mnemos_telemetry::global().record_with_meta(
        "mnemos-decision-gateway",
        "decide.trace",
        ok,
        &detail,
        elapsed_ms,
        "",
        meta,
    );
}
