use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use mnemos_core::DecisionsConfig;

use crate::cache::{cache_key, DecisionCache};
use crate::{Answer, DecisionProvider, DecisionRequest, GatewayError, Result};

/// Validates, checks the cache, calls the provider and stores the answers.
pub struct Gateway {
    provider: Box<dyn DecisionProvider>,
    model: String,
    cache: Option<DecisionCache>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl Gateway {
    /// Build with decisions config. An empty `cache_path` disables file caching
    /// (no accidental writes to an unconfigured location).
    pub fn new(config: &DecisionsConfig, provider: Box<dyn DecisionProvider>) -> Result<Self> {
        let cache = if config.cache_path.trim().is_empty() {
            None
        } else {
            Some(DecisionCache::new(
                PathBuf::from(&config.cache_path),
                config.cache_ttl_secs,
                config.cache_max_entries,
            ))
        };
        Ok(Self {
            provider,
            model: config.model.clone(),
            cache,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        })
    }

    /// Resolve one batch of decisions.
    ///
    /// # Errors
    ///
    /// Validation errors are returned directly; provider failure becomes
    /// [`GatewayError::Degraded`] so callers can apply a documented default.
    pub async fn decide(&self, req: &DecisionRequest) -> Result<Vec<Answer>> {
        req.validate()?;
        let started = Instant::now();
        let key = self.cache.as_ref().map(|_| {
            cache_key(req.kind.as_str(), self.provider.id(), &self.model, req)
        });
        if let (Some(cache), Some(key)) = (self.cache.as_ref(), key.as_ref()) {
            if let Some(answers) = cache.get(key, req) {
                self.hits.fetch_add(1, Ordering::SeqCst);
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-decision-gateway",
                    "cache_hit",
                    true,
                    &format!("kind={} provider={}", req.kind, self.provider.id()),
                    elapsed_ms(started),
                );
                return Ok(answers);
            }
        }
        self.misses.fetch_add(1, Ordering::SeqCst);

        let answers = match self.provider.decide(req).await {
            Ok(answers) => answers,
            Err(err) => {
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-decision-gateway",
                    "decide",
                    false,
                    &format!("kind={} provider={} failure={err}", req.kind, self.provider.id()),
                    elapsed_ms(started),
                );
                return Err(GatewayError::Degraded {
                    kinds: vec![req.kind],
                });
            }
        };
        if let (Some(cache), Some(key)) = (self.cache.as_ref(), key) {
            // The cache stores the model that actually answered, not the
            // request alias used in the key.
            let answered_by = answers
                .first()
                .map_or_else(|| self.model.as_str(), |answer| answer.model_version.as_str());
            // Best-effort persistence: a cache write failure must not discard
            // answers the provider already returned.
            let _ = cache.put(&key, req.kind.as_str(), answered_by, &answers);
        }
        mnemos_telemetry::global().record_with_latency(
            "mnemos-decision-gateway",
            "cache_miss",
            true,
            &format!(
                "kind={} provider={} model={}",
                req.kind,
                self.provider.id(),
                answers.first().map_or("", |a| a.model_version.as_str())
            ),
            elapsed_ms(started),
        );
        Ok(answers)
    }

    #[must_use]
    pub fn provider_id(&self) -> &str {
        self.provider.id()
    }

    #[must_use]
    pub fn cache_hits(&self) -> u64 {
        self.hits.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn cache_misses(&self) -> u64 {
        self.misses.load(Ordering::SeqCst)
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AnswerValue, DecisionKind, MockProvider, Question};
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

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

    fn answer(name: &str, probability: f64) -> Answer {
        Answer {
            name: name.to_string(),
            value: AnswerValue::Predicate {
                probability,
            },
            model_version: "jev-1.14.0".to_string(),
        }
    }

    static CACHE_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_cache_path(tag: &str) -> PathBuf {
        let seq = CACHE_SEQ.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "mnemos-decision-cache-{tag}-{}-{seq}.jsonl",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn cache_dedupes_identical_requests_and_validates_first() {
        let path = temp_cache_path("dedupe");
        let _ = std::fs::remove_file(&path);
        let mut config = DecisionsConfig::default();
        config.cache_path = path.to_string_lossy().into_owned();
        config.model = "test-model".to_string();

        let mock = Arc::new(MockProvider::new("mock"));
        mock.script(vec![answer("p", 0.9)]);
        mock.script(vec![answer("p", 0.8)]);
        let gateway = Gateway::new(&config, Box::new(mock.clone())).expect("gateway");
        let req = request(vec![predicate("p")]);
        let first = gateway.decide(&req).await.expect("first");
        let second = gateway.decide(&req).await.expect("second");
        assert_eq!(first, second);
        assert_eq!(mock.calls(), 1);
        assert_eq!(gateway.cache_hits(), 1);
        assert_eq!(gateway.cache_misses(), 1);
        assert_eq!(gateway.provider_id(), "mock");

        let other = DecisionRequest {
            state: json!({"text": "different"}),
            ..req.clone()
        };
        let third = gateway.decide(&other).await.expect("third");
        assert_eq!(
            third[0].value,
            AnswerValue::Predicate { probability: 0.8 }
        );
        assert_eq!(mock.calls(), 2);

        let invalid = request(vec![predicate("dup"), predicate("dup")]);
        assert!(gateway.decide(&invalid).await.is_err());
        assert_eq!(mock.calls(), 2, "validation must precede the provider call");
        let _ = std::fs::remove_file(&path);
    }
}
