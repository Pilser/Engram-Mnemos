use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{GatewayError, Result};

/// Named decision, used as the cache kind and for telemetry. Values match the
/// route keys of the architecture spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    DomainRoute,
    EngramType,
    MemoryImportance,
    MemoryValence,
    MemoryDedupe,
    ConceptLink,
    RecallRelevance,
    RecallAnswerable,
    MemoryContradicts,
    MemoryKeep,
    ConceptSplit,
    ArtifactKind,
    ArtifactLink,
}

impl DecisionKind {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DomainRoute => "domain_route",
            Self::EngramType => "engram_type",
            Self::MemoryImportance => "memory_importance",
            Self::MemoryValence => "memory_valence",
            Self::MemoryDedupe => "memory_dedupe",
            Self::ConceptLink => "concept_link",
            Self::RecallRelevance => "recall_relevance",
            Self::RecallAnswerable => "recall_answerable",
            Self::MemoryContradicts => "memory_contradicts",
            Self::MemoryKeep => "memory_keep",
            Self::ConceptSplit => "concept_split",
            Self::ArtifactKind => "artifact_kind",
            Self::ArtifactLink => "artifact_link",
        }
    }
}

impl fmt::Display for DecisionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wire-agnostic question. It never contains a provider field name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    Predicate {
        name: String,
        instructions: String,
        criteria: Option<CriteriaText>,
    },
    Choice {
        name: String,
        instructions: String,
        options: BTreeMap<String, String>,
    },
    Score {
        name: String,
        instructions: String,
        levels: Vec<String>,
    },
}

impl Question {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Predicate { name, .. }
            | Self::Choice { name, .. }
            | Self::Score { name, .. } => name,
        }
    }

    /// Enforce the provider's documented limits **before** any network call.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError::Invalid`] for an empty name, more than 255
    /// choice options, or zero/more than ten score levels. Nothing is
    /// truncated: the caller must pre-filter or split an over-sized question.
    pub fn validate(&self) -> Result<()> {
        if self.name().trim().is_empty() {
            return Err(GatewayError::Invalid(
                "question name is required".to_string(),
            ));
        }
        match self {
            Self::Choice { options, .. } if options.len() > 255 => Err(GatewayError::Invalid(
                format!(
                    "choice '{}' has {} options; limit is 255 — pre-filter candidates before deciding",
                    self.name(),
                    options.len()
                ),
            )),
            Self::Score { levels, .. } if levels.is_empty() || levels.len() > 10 => {
                Err(GatewayError::Invalid(format!(
                    "score '{}' needs 1..=10 levels, got {}",
                    self.name(),
                    levels.len()
                )))
            }
            _ => Ok(()),
        }
    }
}

/// Optional clarification of what counts as true / false for a `noul` question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CriteriaText {
    pub r#true: Option<String>,
    pub r#false: Option<String>,
}

/// Wire-agnostic answer value. `Predicate` deliberately has no confidence
/// slot: the System One `noul` answer does not provide one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnswerValue {
    Predicate {
        probability: f64,
    },
    Choice {
        choice: String,
        confidence: f64,
        probabilities: BTreeMap<String, f64>,
    },
    Score {
        score: f64,
        confidence: f64,
        probabilities: BTreeMap<String, f64>,
    },
}

/// One answer, keyed by the request's question name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub name: String,
    pub value: AnswerValue,
    /// Response `model`, which may differ from the requested alias: this is the
    /// version that actually answered.
    pub model_version: String,
}

/// A batch of decisions over one shared state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRequest {
    pub kind: DecisionKind,
    pub state: Value,
    pub questions: Vec<Question>,
    pub provider_override: Option<String>,
}

impl DecisionRequest {
    /// Validate every question and reject duplicate names: responses are maps
    /// keyed by name, so a duplicate would silently drop one answer.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError::Invalid`] when the batch is empty, a question
    /// violates a limit, or two questions share a name.
    pub fn validate(&self) -> Result<()> {
        if self.questions.is_empty() {
            return Err(GatewayError::Invalid(
                "a decision request needs at least one question".to_string(),
            ));
        }
        let mut names = BTreeSet::new();
        for question in &self.questions {
            question.validate()?;
            if !names.insert(question.name()) {
                return Err(GatewayError::Invalid(format!(
                    "duplicate question name '{}'; responses are keyed by name",
                    question.name()
                )));
            }
        }
        Ok(())
    }
}

/// A provider that answers a batch of canonical questions.
#[async_trait]
pub trait DecisionProvider: Send + Sync {
    fn id(&self) -> &str;
    async fn decide(&self, req: &DecisionRequest) -> Result<Vec<Answer>>;
}

#[async_trait]
impl<T: DecisionProvider + ?Sized> DecisionProvider for Arc<T> {
    fn id(&self) -> &str {
        (**self).id()
    }

    async fn decide(&self, req: &DecisionRequest) -> Result<Vec<Answer>> {
        (**self).decide(req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn predicate(name: &str) -> Question {
        Question::Predicate {
            name: name.to_string(),
            instructions: "Is this statement true?".to_string(),
            criteria: None,
        }
    }

    fn request(questions: Vec<Question>) -> DecisionRequest {
        DecisionRequest {
            kind: DecisionKind::DomainRoute,
            state: json!({"text": "the sky is blue"}),
            questions,
            provider_override: None,
        }
    }

    #[test]
    fn validation_rejects_limits_empty_names_and_duplicates() {
        let mut options = BTreeMap::new();
        for index in 0..256 {
            options.insert(format!("option_{index}"), String::new());
        }
        let choice = Question::Choice {
            name: "choice".to_string(),
            instructions: String::new(),
            options,
        };
        let err = choice.validate().expect_err("256 options must be rejected");
        assert!(err.to_string().contains("255"));
        assert!(err.to_string().contains("pre-filter"));

        let mut small = BTreeMap::new();
        small.insert("only".to_string(), String::new());
        assert!(Question::Choice {
            name: "choice".to_string(),
            instructions: String::new(),
            options: small,
        }
        .validate()
        .is_ok());

        for levels in [Vec::new(), (0..11).map(|i| i.to_string()).collect()] {
            let score = Question::Score {
                name: "score".to_string(),
                instructions: String::new(),
                levels,
            };
            assert!(score.validate().is_err());
        }
        assert!(Question::Score {
            name: "score".to_string(),
            instructions: String::new(),
            levels: vec!["low".to_string(), "high".to_string()],
        }
        .validate()
        .is_ok());

        let blank = Question::Predicate {
            name: "   ".to_string(),
            instructions: String::new(),
            criteria: None,
        };
        assert!(blank.validate().is_err());

        let duplicate = request(vec![predicate("same"), predicate("same")]);
        assert!(duplicate.validate().is_err());
        let mut empty = request(Vec::new());
        empty.questions.clear();
        assert!(empty.validate().is_err());
    }
}
