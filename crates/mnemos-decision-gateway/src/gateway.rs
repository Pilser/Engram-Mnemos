use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use mnemos_core::DecisionsConfig;

use crate::cache::{cache_key, DecisionCache};
use crate::routing::RouteTable;
use crate::{Answer, DecisionProvider, DecisionRequest, GatewayError, Registry, Result};

/// Cheap, non-blocking view of a gateway for `status` (no provider probe).
#[derive(Debug, Clone)]
pub struct GatewayStatus {
    pub provider: String,
    pub model: String,
    pub transport: String,
    pub cache_hits: u64,
    pub cache_misses: u64,
    /// True when the most recent provider call failed; agents branch on this.
    pub degraded: bool,
    /// One line naming the most recent failure, never a log or raw input.
    pub last_error: Option<String>,
    /// Decision kinds affected by that failure (empty when healthy).
    pub degraded_kinds: Vec<String>,
}

/// One registry provider, with its configured model and base URL (for status).
pub(crate) struct GatewayProvider {
    pub(crate) id: String,
    pub(crate) model: String,
    pub(crate) base_url: String,
    pub(crate) provider: Box<dyn DecisionProvider>,
}

/// Validates, checks the cache, routes, calls a provider and stores the answers.
pub struct Gateway {
    providers: BTreeMap<String, Box<dyn DecisionProvider>>,
    models: BTreeMap<String, String>,
    routes: RouteTable,
    default_provider: String,
    model: String,
    transport: String,
    cache: Option<DecisionCache>,
    hits: AtomicU64,
    misses: AtomicU64,
    last_error: Mutex<Option<String>>,
    degraded_kinds: Mutex<Vec<String>>,
}

impl Gateway {
    /// Build with decisions config and one provider (the env-only path).
    /// An empty `cache_path` disables file caching (no accidental writes to an
    /// unconfigured location).
    pub fn new(config: &DecisionsConfig, provider: Box<dyn DecisionProvider>) -> Result<Self> {
        let id = provider.id().to_string();
        let models = BTreeMap::from([(id.clone(), config.model.clone())]);
        let providers = BTreeMap::from([(id.clone(), provider)]);
        let routes = RouteTable::new(id.clone(), BTreeMap::new());
        Self::with_providers(config, providers, models, routes, id)
    }

    /// Build from a validated provider registry. Each provider owns its own
    /// transport, retry and circuit state; only routing is shared here.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError::Config`] if a provider cannot be built.
    pub fn from_registry(config: &DecisionsConfig, registry: &Registry) -> Result<Self> {
        let merged = registry.decisions_config(config);
        let entries = registry.build_providers(&merged)?;
        let default_provider = registry.default_provider().to_string();
        let default = entries
            .iter()
            .find(|entry| entry.id == default_provider)
            .ok_or_else(|| {
                GatewayError::Config(format!(
                    "gateway.default_provider '{default_provider}' has no [[provider]] with that id"
                ))
            })?;
        let default_base = default.base_url.clone();
        let default_model = default.model.clone();
        let mut models = BTreeMap::new();
        let mut providers = BTreeMap::new();
        for entry in entries {
            models.insert(entry.id.clone(), entry.model);
            providers.insert(entry.id, entry.provider);
        }
        let mut gateway_config = merged;
        gateway_config.base_url = default_base;
        gateway_config.model = default_model;
        let routes = RouteTable::new(default_provider.clone(), registry.routes().clone());
        Self::with_providers(
            &gateway_config,
            providers,
            models,
            routes,
            default_provider,
        )
    }

    pub(crate) fn with_providers(
        config: &DecisionsConfig,
        providers: BTreeMap<String, Box<dyn DecisionProvider>>,
        models: BTreeMap<String, String>,
        routes: RouteTable,
        default_provider: String,
    ) -> Result<Self> {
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
            providers,
            models,
            routes,
            default_provider,
            model: config.model.clone(),
            transport: transport_label(&config.base_url),
            cache,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            last_error: Mutex::new(None),
            degraded_kinds: Mutex::new(Vec::new()),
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
        let ids = self.routes.ids(req.kind);
        let mut counted_miss = false;
        let mut last_failure: Option<GatewayError> = None;

        for provider_id in ids {
            let provider = self.providers.get(provider_id).ok_or_else(|| {
                GatewayError::Config(format!(
                    "route for kind '{}' names provider '{}' but no [[provider]] with that id exists",
                    req.kind, provider_id
                ))
            })?;
            let model = self
                .models
                .get(provider_id)
                .map_or(self.model.as_str(), String::as_str);
            let key = self
                .cache
                .as_ref()
                .map(|_| cache_key(req.kind.as_str(), provider_id, model, req));
            if let (Some(cache), Some(key)) = (self.cache.as_ref(), key.as_ref()) {
                if let Some(answers) = cache.get(key, req) {
                    self.hits.fetch_add(1, Ordering::SeqCst);
                    mnemos_telemetry::global().record_with_latency(
                        "mnemos-decision-gateway",
                        "cache_hit",
                        true,
                        &format!("kind={} provider={}", req.kind, provider_id),
                        elapsed_ms(started),
                    );
                    mnemos_telemetry::global().incr("decision.cache_hit", 1);
                    return Ok(answers);
                }
            }
            if !counted_miss {
                self.misses.fetch_add(1, Ordering::SeqCst);
                counted_miss = true;
            }

            match provider.decide(req).await {
                Ok(answers) => {
                    if let (Some(cache), Some(key)) = (self.cache.as_ref(), key) {
                        // The cache stores the model that actually answered, not
                        // the request alias used in the key.
                        let answered_by = answers
                            .first()
                            .map_or(model, |answer| answer.model_version.as_str());
                        // Best-effort persistence: a cache write failure must not
                        // discard answers the provider already returned.
                        let _ = cache.put(&key, req.kind.as_str(), answered_by, &answers);
                    }
                    mnemos_telemetry::global().record_with_latency(
                        "mnemos-decision-gateway",
                        "cache_miss",
                        true,
                        &format!(
                            "kind={} provider={} model={}",
                            req.kind,
                            provider_id,
                            answers.first().map_or("", |a| a.model_version.as_str())
                        ),
                        elapsed_ms(started),
                    );
                    // A fresh provider answer clears the last cached degradation.
                    if let Ok(mut guard) = self.last_error.lock() {
                        *guard = None;
                    }
                    if let Ok(mut guard) = self.degraded_kinds.lock() {
                        *guard = Vec::new();
                    }
                    mnemos_telemetry::global().incr("decision.call", 1);
                    return Ok(answers);
                }
                Err(err) => {
                    mnemos_telemetry::global().record_with_latency(
                        "mnemos-decision-gateway",
                        "decide",
                        false,
                        &format!("kind={} provider={} failure={err}", req.kind, provider_id),
                        elapsed_ms(started),
                    );
                    last_failure = Some(err);
                }
            }
        }

        // Every candidate failed: cached state for `status` is one short line,
        // no raw input and no provider response body.
        if let Some(err) = last_failure {
            if let Ok(mut guard) = self.last_error.lock() {
                *guard = Some(brief_error(&err));
            }
        }
        if let Ok(mut guard) = self.degraded_kinds.lock() {
            *guard = vec![req.kind.to_string()];
        }
        mnemos_telemetry::global().incr("decision.degraded", 1);
        Err(GatewayError::Degraded {
            kinds: vec![req.kind],
        })
    }

    #[must_use]
    pub fn provider_id(&self) -> &str {
        &self.default_provider
    }

    #[must_use]
    pub fn cache_hits(&self) -> u64 {
        self.hits.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn cache_misses(&self) -> u64 {
        self.misses.load(Ordering::SeqCst)
    }

    /// Cheap status snapshot. Reads atomics and in-memory state only — never
    /// pings the provider, so `status` cannot block on a slow vendor.
    #[must_use]
    pub fn status(&self) -> GatewayStatus {
        let last_error = self.last_error.lock().ok().and_then(|guard| guard.clone());
        let degraded_kinds = self
            .degraded_kinds
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        GatewayStatus {
            provider: self.default_provider.clone(),
            model: self.model.clone(),
            transport: self.transport.clone(),
            cache_hits: self.cache_hits(),
            cache_misses: self.cache_misses(),
            degraded: last_error.is_some(),
            last_error,
            degraded_kinds,
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Endpoint label for status. Never includes credentials, query strings or
/// question text — only scheme, host/port, or the local socket path.
fn transport_label(base_url: &str) -> String {
    let base = base_url.trim();
    if base.is_empty() {
        return "none".to_string();
    }
    if let Some(rest) = base
        .strip_prefix("http+unix://")
        .or_else(|| base.strip_prefix("unix:"))
    {
        let socket = rest.split('?').next().unwrap_or(rest).trim_end_matches('/');
        return format!("unix:{socket}");
    }
    if base.starts_with("http://") || base.starts_with("https://") {
        if let Ok(url) = reqwest::Url::parse(base) {
            if let Some(host) = url.host_str() {
                let host = host.to_string();
                let authority = url.port_or_known_default().map_or_else(
                    || host.clone(),
                    |port| format!("{host}:{port}"),
                );
                return format!("{}://{authority}", url.scheme());
            }
        }
        return "tcp".to_string();
    }
    "unknown".to_string()
}

/// One-line failure label for `status.last_error`. Provider response bodies
/// are deliberately dropped: they are not stable and may echo input.
fn brief_error(err: &GatewayError) -> String {
    let text = match err {
        GatewayError::Invalid(msg) => format!("invalid request: {msg}"),
        GatewayError::Config(msg) => format!("config: {msg}"),
        GatewayError::Http { provider, status, .. } => {
            format!("provider {provider}: HTTP {status}")
        }
        GatewayError::Transport { provider, .. } => {
            format!("provider {provider}: transport failure")
        }
        GatewayError::Wire { provider, .. } => format!("provider {provider}: wire failure"),
        GatewayError::CircuitOpen { provider, .. } => {
            format!("provider {provider}: circuit open")
        }
        GatewayError::Cache(_) => "decision cache failure".to_string(),
        GatewayError::Degraded { .. } => "no provider answered".to_string(),
        GatewayError::Internal(_) => "internal gateway failure".to_string(),
    };
    crate::systemone::truncate(text.lines().next().unwrap_or("gateway failure"), 160)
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

    #[tokio::test]
    async fn status_reports_cache_counters_and_transport() {
        let path = temp_cache_path("status");
        let _ = std::fs::remove_file(&path);
        let mut config = DecisionsConfig::default();
        config.cache_path = path.to_string_lossy().into_owned();
        config.model = "jev-test".to_string();
        config.base_url = "unix:/run/wrap/llm.sock".to_string();

        let mock = Arc::new(MockProvider::new("mock"));
        mock.script(vec![answer("p", 0.9)]);
        let gateway = Gateway::new(&config, Box::new(mock)).expect("gateway");
        let req = request(vec![predicate("p")]);
        let _ = gateway.decide(&req).await.expect("first");
        let _ = gateway.decide(&req).await.expect("second");

        let status = gateway.status();
        assert_eq!(status.cache_hits, 1);
        assert_eq!(status.cache_misses, 1);
        assert!(!status.degraded);
        assert!(status.last_error.is_none());
        assert!(status.degraded_kinds.is_empty());
        assert_eq!(status.provider, "mock");
        assert_eq!(status.model, "jev-test");
        assert_eq!(status.transport, "unix:/run/wrap/llm.sock");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn status_reports_degradation_on_provider_failure() {
        let mut config = DecisionsConfig::default();
        config.model = "jev-test".to_string();
        // No cache, so every request goes to the provider; empty script fails.
        let gateway = Gateway::new(&config, Box::new(MockProvider::new("down"))).expect("gateway");
        let err = match gateway.decide(&request(vec![predicate("p")])).await {
            Ok(_) => panic!("empty script must not invent answers"),
            Err(err) => err,
        };
        assert!(matches!(err, GatewayError::Degraded { .. }));

        let status = gateway.status();
        assert!(status.degraded);
        assert_eq!(status.degraded_kinds, vec!["domain_route"]);
        let line = status.last_error.expect("last error");
        assert!(!line.contains('\n'));
        assert!(line.starts_with("provider down:"), "{line}");
    }
}
