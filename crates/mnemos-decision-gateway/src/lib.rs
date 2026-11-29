//! Provider-agnostic decision gateway (WP-07).
//!
//! The only verified wire format is TypeSafe System One: `POST {base_url}/v1/systemone`
//! with a question **map** and an answers **map** keyed by the question names.
//! URLs, models and credentials come from [`mnemos_core::DecisionsConfig`]; no
//! endpoint, model id or header name is baked into this crate.
//!
//! Flow: validate → cache lookup → provider call (with retry + circuit breaker)
//! → cache store → answers, in the order the questions were requested.
//! A total provider failure is a typed [`GatewayError::Degraded`]; the gateway
//! never invents an answer. Converting degradation into a documented default is
//! the caller's job (WP-11).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mnemos_core::{DecisionsConfig, MnemosError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, GatewayError>;

/// Typed failures. Never return a fabricated answer in place of one of these.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum GatewayError {
    #[error("invalid decision request: {0}")]
    Invalid(String),
    #[error("provider configuration: {0}")]
    Config(String),
    #[error("provider {provider}: HTTP {status}: {body}")]
    Http { provider: String, status: u16, body: String },
    #[error("provider {provider}: transport failure: {message}")]
    Transport { provider: String, message: String },
    #[error("provider {provider}: wire failure: {message}")]
    Wire { provider: String, message: String },
    #[error("circuit open for {provider}; retry after {retry_after_ms}ms")]
    CircuitOpen { provider: String, retry_after_ms: u64 },
    #[error("decision cache: {0}")]
    Cache(String),
    #[error("degraded: no provider answered {kinds:?}")]
    Degraded { kinds: Vec<DecisionKind> },
    #[error("internal: {0}")]
    Internal(String),
}

impl GatewayError {
    /// Only 429, 5xx and transport failures are worth retrying. In particular a
    /// 401 is a config/key problem: retrying it burns budget and hides the bug.
    fn is_retryable(&self) -> bool {
        match self {
            Self::Transport { .. } => true,
            Self::Http { status, .. } => *status == 429 || (500..600).contains(status),
            _ => false,
        }
    }

    fn with_provider(self, provider: &str) -> Self {
        match self {
            Self::Transport { message, .. } => Self::Transport {
                provider: provider.to_string(),
                message,
            },
            Self::Wire { message, .. } => Self::Wire {
                provider: provider.to_string(),
                message,
            },
            Self::Http { status, body, .. } => Self::Http {
                provider: provider.to_string(),
                status,
                body,
            },
            other => other,
        }
    }
}

impl From<serde_json::Error> for GatewayError {
    fn from(err: serde_json::Error) -> Self {
        Self::Wire {
            provider: String::new(),
            message: err.to_string(),
        }
    }
}

impl From<reqwest::Error> for GatewayError {
    fn from(err: reqwest::Error) -> Self {
        Self::Transport {
            provider: String::new(),
            message: err.to_string(),
        }
    }
}

impl From<std::io::Error> for GatewayError {
    fn from(err: std::io::Error) -> Self {
        Self::Cache(err.to_string())
    }
}

impl From<GatewayError> for MnemosError {
    fn from(err: GatewayError) -> Self {
        let text = err.to_string();
        match err {
            GatewayError::Invalid(msg) | GatewayError::Config(msg) => Self::Config(msg),
            GatewayError::Http { .. } | GatewayError::Transport { .. } => Self::Http(text),
            GatewayError::Wire { .. }
            | GatewayError::CircuitOpen { .. }
            | GatewayError::Cache(_)
            | GatewayError::Degraded { .. }
            | GatewayError::Internal(_) => Self::Internal(text),
        }
    }
}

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

/// Offline provider for tests and downstream callers. Every `decide` consumes
/// one scripted answer batch; an empty script is an error, never a default.
pub struct MockProvider {
    id: String,
    scripted: Mutex<VecDeque<Vec<Answer>>>,
    calls: AtomicUsize,
}

impl MockProvider {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            scripted: Mutex::new(VecDeque::new()),
            calls: AtomicUsize::new(0),
        }
    }

    /// Queue the answers returned by the next `decide` call.
    pub fn script(&self, answers: Vec<Answer>) {
        if let Ok(mut queue) = self.scripted.lock() {
            queue.push_back(answers);
        }
    }

    #[must_use]
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DecisionProvider for MockProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn decide(&self, req: &DecisionRequest) -> Result<Vec<Answer>> {
        let _ = &req;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut queue = self
            .scripted
            .lock()
            .map_err(|err| GatewayError::Internal(err.to_string()))?;
        queue.pop_front().ok_or_else(|| GatewayError::Wire {
            provider: self.id.clone(),
            message: "no scripted response; refusing to invent answers".to_string(),
        })
    }
}

/// Minimal raw HTTP seam so retries can be tested without a server.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub text: String,
}

/// Transport seam; `bearer` is `None` when no key is configured, so no header
/// name appears in this crate.
#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn post_json(
        &self,
        url: &str,
        bearer: Option<&str>,
        body: &Value,
    ) -> Result<HttpResponse>;
}

/// Real TCP transport. The timeout comes from config and lives on the client.
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// # Errors
    ///
    /// Returns [`GatewayError::Transport`] if the client cannot be built.
    pub fn new(timeout: Duration) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(GatewayError::from)?;
        Ok(Self { client })
    }
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn post_json(
        &self,
        url: &str,
        bearer: Option<&str>,
        body: &Value,
    ) -> Result<HttpResponse> {
        let mut request = self.client.post(url).json(body);
        if let Some(token) = bearer.filter(|token| !token.is_empty()) {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(GatewayError::from)?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(GatewayError::from)?;
        Ok(HttpResponse { status, text })
    }
}

/// Provider settings, derived from [`DecisionsConfig`]. `backoff_base` is
/// injectable so tests can use `Duration::ZERO` and never sleep.
#[derive(Debug, Clone)]
pub struct ProviderOptions {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub timeout_ms: u64,
    pub max_retries: u32,
    pub circuit_failures: u32,
    pub circuit_reset_ms: u64,
    pub backoff_base: Duration,
}

impl ProviderOptions {
    #[must_use]
    pub fn from_config(config: &DecisionsConfig) -> Self {
        Self {
            base_url: config.base_url.clone(),
            model: config.model.clone(),
            api_key: config.api_key.clone(),
            timeout_ms: config.timeout_ms,
            max_retries: config.max_retries,
            circuit_failures: config.circuit_failures,
            circuit_reset_ms: config.circuit_reset_ms,
            backoff_base: Duration::from_millis(100),
        }
    }

    /// Reject a provider that has no origin or model in config: there is no
    /// built-in default URL or model id.
    fn validate(&self) -> Result<()> {
        if self.base_url.trim().is_empty() {
            return Err(GatewayError::Config(
                "provider base_url is required (no built-in default)".to_string(),
            ));
        }
        if self.model.trim().is_empty() {
            return Err(GatewayError::Config(
                "provider model is required (no built-in default)".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct CircuitState {
    failures: u32,
    opened_at: Option<Instant>,
}

/// System One adapter. Owns retry and circuit state because it owns the
/// transport; translation and resilience stay together, the gateway orchestrates.
pub struct SystemOneProvider {
    id: String,
    options: ProviderOptions,
    transport: Arc<dyn HttpTransport>,
    circuit: Arc<Mutex<CircuitState>>,
}

impl SystemOneProvider {
    /// Build against the real HTTP transport from decisions config.
    ///
    /// # Errors
    ///
    /// Fails on a missing base URL/model or an invalid reqwest client config.
    pub fn from_config(config: &DecisionsConfig) -> Result<Self> {
        let options = ProviderOptions::from_config(config);
        options.validate()?;
        let transport = ReqwestTransport::new(Duration::from_millis(options.timeout_ms))?;
        Ok(Self::with_transport(
            "systemone",
            options,
            Arc::new(transport),
        )?)
    }

    /// Build against an injected transport (offline tests).
    ///
    /// # Errors
    ///
    /// Fails if base URL or model is empty.
    pub fn with_transport(
        id: impl Into<String>,
        options: ProviderOptions,
        transport: Arc<dyn HttpTransport>,
    ) -> Result<Self> {
        options.validate()?;
        Ok(Self {
            id: id.into(),
            options,
            transport,
            circuit: Arc::new(Mutex::new(CircuitState::default())),
        })
    }

    fn circuit_reset(&self) -> Duration {
        Duration::from_millis(self.options.circuit_reset_ms)
    }

    fn check_circuit(&self) -> Result<()> {
        let reset = self.circuit_reset();
        let mut state = self
            .circuit
            .lock()
            .map_err(|err| GatewayError::Internal(err.to_string()))?;
        if let Some(opened_at) = state.opened_at {
            let elapsed = opened_at.elapsed();
            if elapsed >= reset {
                state.opened_at = None;
                state.failures = 0;
            } else {
                let remaining = reset.saturating_sub(elapsed).as_millis();
                return Err(GatewayError::CircuitOpen {
                    provider: self.id.clone(),
                    retry_after_ms: u64::try_from(remaining).unwrap_or(u64::MAX),
                });
            }
        }
        Ok(())
    }

    fn record_success(&self) {
        if let Ok(mut state) = self.circuit.lock() {
            state.failures = 0;
            state.opened_at = None;
        }
    }

    fn record_failure(&self) {
        if let Ok(mut state) = self.circuit.lock() {
            state.failures = state.failures.saturating_add(1);
            let threshold = self.options.circuit_failures.max(1);
            if state.failures >= threshold {
                state.opened_at = Some(Instant::now());
            }
        }
    }

    async fn send_with_retries(
        &self,
        url: &str,
        bearer: Option<&str>,
        body: &Value,
        req: &DecisionRequest,
    ) -> Result<(Vec<Answer>, WireUsage)> {
        let mut last_error: Option<GatewayError> = None;
        for attempt in 0..=self.options.max_retries {
            match self.transport.post_json(url, bearer, body).await {
                Ok(response) if (200..300).contains(&response.status) => {
                    let parsed: Value = serde_json::from_str(&response.text)
                        .map_err(|err| GatewayError::from(err).with_provider(&self.id))?;
                    return parse_response(&parsed, req)
                        .map_err(|err| err.with_provider(&self.id));
                }
                Ok(response) => {
                    let err = GatewayError::Http {
                        provider: self.id.clone(),
                        status: response.status,
                        body: truncate(&response.text, 200),
                    };
                    if !err.is_retryable() {
                        return Err(err);
                    }
                    last_error = Some(err);
                }
                Err(err) => {
                    let err = err.with_provider(&self.id);
                    if !err.is_retryable() {
                        return Err(err);
                    }
                    last_error = Some(err);
                }
            }
            if attempt < self.options.max_retries {
                let shift = 2_u32.saturating_pow(attempt);
                let delay = self.options.backoff_base.saturating_mul(shift);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| GatewayError::Internal("retries exhausted".to_string())))
    }
}

#[async_trait]
impl DecisionProvider for SystemOneProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn decide(&self, req: &DecisionRequest) -> Result<Vec<Answer>> {
        req.validate()?;
        self.check_circuit()?;
        let started = Instant::now();
        let body = build_request_body(&self.options.model, req)?;
        let url = format!(
            "{}/v1/systemone",
            self.options.base_url.trim_end_matches('/')
        );
        let bearer = if self.options.api_key.is_empty() {
            None
        } else {
            Some(self.options.api_key.as_str())
        };
        let outcome = self.send_with_retries(&url, bearer, &body, req).await;
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match &outcome {
            Ok((answers, usage)) => {
                self.record_success();
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-decision-gateway",
                    "decide",
                    true,
                    &format!(
                        "kind={} provider={} model={} n={} input_tokens={} output_tokens={}",
                        req.kind,
                        self.id,
                        answers.first().map_or("", |a| a.model_version.as_str()),
                        answers.len(),
                        usage.input_tokens,
                        usage.output_tokens
                    ),
                    elapsed_ms,
                );
            }
            Err(err) => {
                self.record_failure();
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-decision-gateway",
                    "decide",
                    false,
                    &format!("kind={} provider={} failure={}", req.kind, self.id, err),
                    elapsed_ms,
                );
            }
        }
        outcome.map(|(answers, _)| answers)
    }
}

/// Build the System One request body. `criteria` is absent entirely for a
/// predicate with no criteria; choice criteria is an object; score criteria is
/// an ordered array.
fn build_request_body(model: &str, req: &DecisionRequest) -> Result<Value> {
    let mut questions = serde_json::Map::new();
    for question in &req.questions {
        let mut wire = serde_json::Map::new();
        match question {
            Question::Predicate {
                instructions,
                criteria,
                ..
            } => {
                wire.insert("type".to_string(), Value::String("noul".to_string()));
                wire.insert(
                    "instructions".to_string(),
                    Value::String(instructions.clone()),
                );
                if let Some(criteria) = criteria {
                    let mut text = serde_json::Map::new();
                    if let Some(value) = &criteria.r#true {
                        text.insert("true".to_string(), Value::String(value.clone()));
                    }
                    if let Some(value) = &criteria.r#false {
                        text.insert("false".to_string(), Value::String(value.clone()));
                    }
                    wire.insert("criteria".to_string(), Value::Object(text));
                }
            }
            Question::Choice {
                instructions,
                options,
                ..
            } => {
                wire.insert("type".to_string(), Value::String("choice".to_string()));
                wire.insert(
                    "instructions".to_string(),
                    Value::String(instructions.clone()),
                );
                wire.insert(
                    "criteria".to_string(),
                    serde_json::to_value(options).map_err(GatewayError::from)?,
                );
            }
            Question::Score {
                instructions, levels, ..
            } => {
                wire.insert("type".to_string(), Value::String("score".to_string()));
                wire.insert(
                    "instructions".to_string(),
                    Value::String(instructions.clone()),
                );
                wire.insert(
                    "criteria".to_string(),
                    serde_json::to_value(levels).map_err(GatewayError::from)?,
                );
            }
        }
        if questions
            .insert(question.name().to_string(), Value::Object(wire))
            .is_some()
        {
            return Err(GatewayError::Invalid(format!(
                "duplicate question name '{}'",
                question.name()
            )));
        }
    }
    let mut body = serde_json::Map::new();
    body.insert("model".to_string(), Value::String(model.to_string()));
    body.insert("state".to_string(), req.state.clone());
    body.insert("questions".to_string(), Value::Object(questions));
    Ok(Value::Object(body))
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
struct WireUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireAnswer {
    Noul {
        noul: f64,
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

#[derive(Debug, Deserialize)]
struct WireResponse {
    #[serde(default)]
    model: String,
    answers: BTreeMap<String, WireAnswer>,
    #[serde(default)]
    usage: WireUsage,
}

/// Translate a System One response into canonical answers, in **request**
/// order (the response is a map and must not dictate the sequence).
fn parse_response(value: &Value, req: &DecisionRequest) -> Result<(Vec<Answer>, WireUsage)> {
    let response: WireResponse = serde_json::from_value(value.clone()).map_err(GatewayError::from)?;
    let mut answers = Vec::with_capacity(req.questions.len());
    for question in &req.questions {
        let name = question.name();
        let wire = response.answers.get(name).ok_or_else(|| GatewayError::Wire {
            provider: String::new(),
            message: format!("response has no answer for question '{name}'"),
        })?;
        let answer_value = match wire {
            WireAnswer::Noul { noul } => AnswerValue::Predicate {
                probability: *noul,
            },
            WireAnswer::Choice {
                choice,
                confidence,
                probabilities,
            } => AnswerValue::Choice {
                choice: choice.clone(),
                confidence: *confidence,
                probabilities: probabilities.clone(),
            },
            WireAnswer::Score {
                score,
                confidence,
                probabilities,
            } => AnswerValue::Score {
                score: *score,
                confidence: *confidence,
                probabilities: probabilities.clone(),
            },
        };
        answers.push(Answer {
            name: name.to_string(),
            value: answer_value,
            model_version: response.model.clone(),
        });
    }
    Ok((answers, response.usage))
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(limit).collect();
        out.push('…');
        out
    }
}

/// Lower-case hex without adding a dependency.
#[must_use]
pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Deterministic encoding: sorted object keys and stable number/string forms.
fn canonical_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => serde_json::to_string(text).unwrap_or_else(|_| format!("{text:?}")),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_value).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    let encoded =
                        serde_json::to_string(key).unwrap_or_else(|_| format!("{key:?}"));
                    format!("{}:{}", encoded, canonical_value(&map[key.as_str()]))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// `sha256(kind ‖ provider_id ‖ model ‖ canonical(state) ‖ canonical(questions))`.
/// Length-prefixed parts with a separator avoid ambiguous concatenations.
#[must_use]
pub fn cache_key(kind: &str, provider_id: &str, model: &str, req: &DecisionRequest) -> String {
    let state = canonical_value(&req.state);
    let questions = serde_json::to_value(&req.questions)
        .map(|value| canonical_value(&value))
        .unwrap_or_default();
    let mut hasher = Sha256::new();
    let parts: [&str; 5] = [kind, provider_id, model, state.as_str(), questions.as_str()];
    for part in parts {
        let _ = hasher.update(part.len().to_string().as_bytes());
        let _ = hasher.update(b":");
        let _ = hasher.update(part.as_bytes());
        let _ = hasher.update(b"\x1e");
    }
    to_hex(hasher.finalize().as_slice())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CacheRecord {
    k: String,
    kind: String,
    model: String,
    a: BTreeMap<String, AnswerValue>,
    ts: String,
    cost: f64,
}

/// Append-only JSONL cache with TTL and an entry cap enforced by rewriting the
/// file (drop expired, then drop oldest). Cache errors are best-effort: they
/// never produce an answer.
struct DecisionCache {
    path: PathBuf,
    ttl_secs: u64,
    max_entries: u64,
}

impl DecisionCache {
    fn new(path: PathBuf, ttl_secs: u64, max_entries: u64) -> Self {
        Self {
            path,
            ttl_secs,
            max_entries,
        }
    }

    fn read_records(&self) -> Vec<CacheRecord> {
        let Ok(file) = std::fs::File::open(&self.path) else {
            return Vec::new();
        };
        BufReader::new(file)
            .lines()
            .filter_map(std::result::Result::ok)
            .filter_map(|line| serde_json::from_str::<CacheRecord>(&line).ok())
            .collect()
    }

    fn fresh(&self, record: &CacheRecord) -> bool {
        let Ok(when) = chrono::DateTime::parse_from_rfc3339(&record.ts) else {
            return false;
        };
        let age = chrono::Utc::now()
            .signed_duration_since(when.with_timezone(&chrono::Utc))
            .num_seconds();
        let ttl = i64::try_from(self.ttl_secs).unwrap_or(i64::MAX);
        age >= 0 && age < ttl
    }

    fn get(&self, key: &str, req: &DecisionRequest) -> Option<Vec<Answer>> {
        let record = self
            .read_records()
            .into_iter()
            .rev()
            .find(|record| record.k == key && self.fresh(record))?;
        let mut answers = Vec::with_capacity(req.questions.len());
        for question in &req.questions {
            let value = record.a.get(question.name())?;
            answers.push(Answer {
                name: question.name().to_string(),
                value: value.clone(),
                model_version: record.model.clone(),
            });
        }
        Some(answers)
    }

    fn put(&self, key: &str, kind: &str, model: &str, answers: &[Answer]) -> Result<()> {
        use std::io::Write as _;

        let mut by_name = BTreeMap::new();
        for answer in answers {
            by_name.insert(answer.name.clone(), answer.value.clone());
        }
        let record = CacheRecord {
            k: key.to_string(),
            kind: kind.to_string(),
            model: model.to_string(),
            a: by_name,
            ts: chrono::Utc::now().to_rfc3339(),
            cost: 0.0,
        };
        let line = serde_json::to_string(&record).map_err(|err| GatewayError::Cache(err.to_string()))?;
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(GatewayError::from)?;
        writeln!(file, "{line}").map_err(GatewayError::from)?;
        drop(file);

        let records = self.read_records();
        if u64::try_from(records.len()).unwrap_or(u64::MAX) > self.max_entries {
            self.compact(records)?;
        }
        Ok(())
    }

    fn compact(&self, records: Vec<CacheRecord>) -> Result<()> {
        use std::io::Write as _;

        let mut records: Vec<CacheRecord> = records
            .into_iter()
            .filter(|record| self.fresh(record))
            .collect();
        records.sort_by(|left, right| left.ts.cmp(&right.ts));
        let cap = usize::try_from(self.max_entries).unwrap_or(usize::MAX);
        if records.len() > cap {
            records.drain(0..records.len() - cap);
        }
        let temporary = self.path.with_extension("jsonl.tmp");
        let mut file = std::fs::File::create(&temporary).map_err(GatewayError::from)?;
        for record in records {
            let line =
                serde_json::to_string(&record).map_err(|err| GatewayError::Cache(err.to_string()))?;
            writeln!(file, "{line}").map_err(GatewayError::from)?;
        }
        drop(file);
        std::fs::rename(&temporary, &self.path).map_err(GatewayError::from)?;
        Ok(())
    }
}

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
    use serde_json::json;
    use sha2::Digest;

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

    fn fixture() -> Value {
        json!({
            "model": "jev-1.14.0",
            "answers": {
                "is_claim": {"type": "noul", "noul": 0.98},
                "tone": {
                    "type": "choice",
                    "choice": "calm",
                    "confidence": 0.7,
                    "probabilities": {"angry": 0.15, "calm": 0.8, "excited": 0.05}
                },
                "urgency": {
                    "type": "score",
                    "score": 1.7,
                    "confidence": 0.55,
                    "legend": {"0": "Can wait", "1": "Needs attention", "2": "Urgent"},
                    "probabilities": {"0": 0.1, "1": 0.1, "2": 0.8}
                }
            },
            "usage": {"input_tokens": 120, "output_tokens": 12}
        })
    }

    fn options() -> ProviderOptions {
        ProviderOptions {
            base_url: "mock://provider".to_string(),
            model: "test-model".to_string(),
            api_key: String::new(),
            timeout_ms: 1000,
            max_retries: 2,
            circuit_failures: 5,
            circuit_reset_ms: 60_000,
            backoff_base: Duration::ZERO,
        }
    }

    #[derive(Debug)]
    enum Scripted {
        Response(HttpResponse),
        Fail(GatewayError),
    }

    struct ScriptedTransport {
        responses: Mutex<VecDeque<Scripted>>,
        calls: AtomicUsize,
    }

    impl ScriptedTransport {
        fn new(responses: Vec<Scripted>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl HttpTransport for ScriptedTransport {
        async fn post_json(
            &self,
            url: &str,
            bearer: Option<&str>,
            body: &Value,
        ) -> Result<HttpResponse> {
            let _ = (url, bearer, body);
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut queue = self
                .responses
                .lock()
                .map_err(|err| GatewayError::Internal(err.to_string()))?;
            match queue.pop_front() {
                Some(Scripted::Response(response)) => Ok(response),
                Some(Scripted::Fail(err)) => Err(err),
                None => Err(GatewayError::Transport {
                    provider: "scripted".to_string(),
                    message: "no scripted response".to_string(),
                }),
            }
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

    #[test]
    fn predicate_without_criteria_omits_the_key() {
        let body = build_request_body("test-alias", &request(vec![predicate("p")]))
            .expect("request body");
        assert_eq!(body["model"].as_str(), Some("test-alias"));
        let wire = &body["questions"]["p"];
        assert_eq!(wire["type"].as_str(), Some("noul"));
        assert!(wire.get("criteria").is_none());

        let mut criteria = BTreeMap::new();
        criteria.insert("episodic".to_string(), "an event".to_string());
        let mixed = request(vec![
            Question::Choice {
                name: "kind".to_string(),
                instructions: "What kind?".to_string(),
                options: criteria,
            },
            Question::Score {
                name: "importance".to_string(),
                instructions: "How important?".to_string(),
                levels: vec!["trivial".to_string(), "critical".to_string()],
            },
        ]);
        let body = build_request_body("test-alias", &mixed).expect("request body");
        assert!(body["questions"]["kind"]["criteria"].is_object());
        assert!(body["questions"]["importance"]["criteria"].is_array());
    }

    #[tokio::test]
    async fn response_fixture_maps_in_request_order_with_response_model() {
        let req = request(vec![
            predicate("is_claim"),
            Question::Choice {
                name: "tone".to_string(),
                instructions: String::new(),
                options: BTreeMap::new(),
            },
            Question::Score {
                name: "urgency".to_string(),
                instructions: String::new(),
                levels: Vec::new(),
            },
        ]);
        let (answers, usage) = parse_response(&fixture(), &req).expect("parsed fixture");
        assert_eq!(usage.input_tokens, 120);
        assert_eq!(usage.output_tokens, 12);
        assert_eq!(
            answers.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            vec!["is_claim", "tone", "urgency"]
        );
        assert_eq!(
            answers[0].value,
            AnswerValue::Predicate { probability: 0.98 }
        );
        assert_eq!(
            answers[1].value,
            AnswerValue::Choice {
                choice: "calm".to_string(),
                confidence: 0.7,
                probabilities: BTreeMap::from([
                    ("angry".to_string(), 0.15),
                    ("calm".to_string(), 0.8),
                    ("excited".to_string(), 0.05),
                ]),
            }
        );
        assert_eq!(
            answers[2].value,
            AnswerValue::Score {
                score: 1.7,
                confidence: 0.55,
                probabilities: BTreeMap::from([
                    ("0".to_string(), 0.1),
                    ("1".to_string(), 0.1),
                    ("2".to_string(), 0.8),
                ]),
            }
        );
        assert!(answers.iter().all(|a| a.model_version == "jev-1.14.0"));
    }

    #[test]
    fn noul_answer_has_no_confidence_slot() {
        let value = AnswerValue::Predicate { probability: 0.5 };
        let wire = serde_json::to_value(&value).expect("serialise");
        assert_eq!(wire.get("type").and_then(Value::as_str), Some("predicate"));
        assert!(wire.get("confidence").is_none());

        // Even an injected wire `confidence` cannot be represented canonically.
        let injected = json!({
            "model": "test-model",
            "answers": {"p": {"type": "noul", "noul": 0.4, "confidence": 0.99}},
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });
        let (answers, _) = parse_response(&injected, &request(vec![predicate("p")]))
            .expect("extra wire field ignored");
        assert_eq!(
            answers[0].value,
            AnswerValue::Predicate { probability: 0.4 }
        );
    }

    #[tokio::test]
    async fn retries_429_but_not_401() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Scripted::Response(HttpResponse {
                status: 429,
                text: "{}".to_string(),
            }),
            Scripted::Response(HttpResponse {
                status: 200,
                text: fixture().to_string(),
            }),
        ]));
        let provider = SystemOneProvider::with_transport("test", options(), transport.clone())
            .expect("provider");
        let req = request(vec![predicate("is_claim")]);
        let answers = provider.decide(&req).await.expect("answers after retry");
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].model_version, "jev-1.14.0");
        assert_eq!(transport.calls(), 2);

        let denied = Arc::new(ScriptedTransport::new(vec![Scripted::Response(
            HttpResponse {
                status: 401,
                text: "{}".to_string(),
            },
        )]));
        let mut opts = options();
        opts.max_retries = 3;
        let provider = SystemOneProvider::with_transport("test", opts, denied.clone())
            .expect("provider");
        let err = provider
            .decide(&req)
            .await
            .expect_err("401 is not retryable");
        assert!(matches!(err, GatewayError::Http { status: 401, .. }));
        assert_eq!(denied.calls(), 1);
    }

    #[tokio::test]
    async fn retries_transport_timeouts() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Scripted::Fail(GatewayError::Transport {
                provider: "test".to_string(),
                message: "timeout".to_string(),
            }),
            Scripted::Response(HttpResponse {
                status: 200,
                text: fixture().to_string(),
            }),
        ]));
        let provider = SystemOneProvider::with_transport("test", options(), transport.clone())
            .expect("provider");
        let req = request(vec![predicate("is_claim")]);
        assert!(provider.decide(&req).await.is_ok());
        assert_eq!(transport.calls(), 2);
    }

    #[tokio::test]
    async fn circuit_opens_after_consecutive_failures() {
        let mut opts = options();
        opts.max_retries = 0;
        opts.circuit_failures = 2;
        opts.circuit_reset_ms = 60_000;
        let transport = Arc::new(ScriptedTransport::new(vec![
            Scripted::Response(HttpResponse {
                status: 500,
                text: "{}".to_string(),
            }),
            Scripted::Response(HttpResponse {
                status: 500,
                text: "{}".to_string(),
            }),
            Scripted::Response(HttpResponse {
                status: 200,
                text: fixture().to_string(),
            }),
        ]));
        let provider = SystemOneProvider::with_transport("test", opts, transport.clone())
            .expect("provider");
        let req = request(vec![predicate("is_claim")]);
        assert!(provider.decide(&req).await.is_err());
        assert!(provider.decide(&req).await.is_err());
        let err = provider
            .decide(&req)
            .await
            .expect_err("third call must fail fast");
        assert!(matches!(err, GatewayError::CircuitOpen { .. }));
        assert_eq!(transport.calls(), 2);
    }

    #[test]
    fn cache_key_is_stable_under_object_key_reordering() {
        let first = DecisionRequest {
            state: json!({"a": 1, "b": {"x": true, "y": [1, 2]}}),
            ..request(vec![predicate("p")])
        };
        let reordered = DecisionRequest {
            state: json!({"b": {"y": [1, 2], "x": true}, "a": 1}),
            ..first.clone()
        };
        assert_eq!(
            cache_key("domain_route", "mock", "model", &first),
            cache_key("domain_route", "mock", "model", &reordered)
        );
        let changed = DecisionRequest {
            state: json!({"a": 2, "b": {"x": true, "y": [1, 2]}}),
            ..first.clone()
        };
        assert_ne!(
            cache_key("domain_route", "mock", "model", &first),
            cache_key("domain_route", "mock", "model", &changed)
        );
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

    #[test]
    fn hex_round_trip() {
        fn from_hex(text: &str) -> Vec<u8> {
            text.as_bytes()
                .chunks(2)
                .map(|pair| {
                    let hex = std::str::from_utf8(pair).expect("ascii hex");
                    u8::from_str_radix(hex, 16).expect("valid byte")
                })
                .collect()
        }
        let bytes = [0x00_u8, 0x0f, 0x10, 0xa5, 0xff];
        let encoded = to_hex(&bytes);
        assert_eq!(encoded, "000f10a5ff");
        assert_eq!(from_hex(&encoded), bytes);
        let digest = Sha256::digest(b"abc");
        assert_eq!(
            to_hex(digest.as_slice()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
