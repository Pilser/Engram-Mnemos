use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mnemos_core::{DecisionsConfig, ProviderTransport, TransportConfig};
use serde::Deserialize;
use serde_json::Value;

use crate::retry::CircuitState;
use crate::transport::{
    host_from_base, instance_headers, transport_from_base_with_timeout, ProviderHttpTransport,
};
use crate::{
    Answer, AnswerValue, DecisionProvider, DecisionRequest, GatewayError, Question, Result,
};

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

/// System One adapter. Owns retry and circuit state because it owns the
/// transport; translation and resilience stay together, the gateway orchestrates.
pub struct SystemOneProvider {
    pub(crate) id: String,
    pub(crate) options: ProviderOptions,
    pub(crate) transport: Arc<dyn HttpTransport>,
    pub(crate) circuit: Arc<Mutex<CircuitState>>,
}

impl SystemOneProvider {
    /// Build against the shared provider transport from decisions config.
    ///
    /// For socket base URLs the routing host comes from
    /// `MNEMOS_DECISION_HOST_HEADER` or a `?host=` query on the base URL; for
    /// TCP it is derived from the URL authority.
    ///
    /// # Errors
    ///
    /// Fails on a missing base URL/model, a missing socket host, or an invalid
    /// client config.
    pub fn from_config(config: &DecisionsConfig) -> Result<Self> {
        let options = ProviderOptions::from_config(config);
        options.validate()?;
        let host_header = std::env::var("MNEMOS_DECISION_HOST_HEADER")
            .ok()
            .filter(|host| !host.trim().is_empty())
            .unwrap_or_else(|| host_from_base(&options.base_url));
        let instance_id = TransportConfig::default().instance_id;
        let headers = instance_headers(&options.api_key, &host_header, &instance_id);
        let transport = transport_from_base_with_timeout(
            &options.base_url,
            &host_header,
            headers,
            Some(Duration::from_millis(options.timeout_ms)),
        )
        .map_err(|err| GatewayError::Config(err.to_string()))?;
        Self::with_provider_transport("systemone", options, transport)
    }

    /// Build against an injected shared transport (socket mode / tests).
    ///
    /// # Errors
    ///
    /// Fails if base URL or model is empty.
    pub fn with_provider_transport(
        id: impl Into<String>,
        options: ProviderOptions,
        transport: Box<dyn ProviderTransport>,
    ) -> Result<Self> {
        let adapter = ProviderHttpTransport::new(transport, options.base_url.clone());
        Self::with_transport(id, options, Arc::new(adapter))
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
        let url = systemone_url(&self.options.base_url);
        let bearer = if self.options.api_key.is_empty() {
            None
        } else {
            Some(self.options.api_key.as_str())
        };
        let outcome = self.send_with_retries(&url, bearer, &body, req).await;
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        // Record what was asked and what came back, so a decision that silently
        // drifts (a question the model stops answering the way it used to) is
        // visible in the JSONL sink rather than inferred from a ranking change.
        // Names, probabilities and the model that answered -- never state text.
        record_decision_trace(&self.options, req, &body, &outcome, elapsed_ms);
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
pub(crate) struct WireUsage {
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
pub(crate) fn parse_response(value: &Value, req: &DecisionRequest) -> Result<(Vec<Answer>, WireUsage)> {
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

/// The System One endpoint for a configured base URL.
///
/// The base URL is a *deployment* value, and providers disagree about the path,
/// so this cannot be derived:
///
/// | `MNEMOS_DECISION_BASE_URL`                     | endpoint                     | verified |
/// |------------------------------------------------|------------------------------|----------|
/// | `https://api.typesafe.ai`                       | `{base}/v1/systemone`        | 200      |
/// | `https://api.inceptionlabs.ai/v1`               | `{base}/systemone`           | 200      |
/// | `https://api.inceptionlabs.ai/v1/decisions`     | `{base}`  (no suffix)        | 200      |
/// | `.../v1/decisions/systemone`                    | 404 — does not exist         | 404      |
///
/// So the rule is: append `/v1/systemone` only when the base is a bare origin,
/// and otherwise use the base exactly as configured. A base with a path is the
/// caller naming the endpoint; guessing a suffix onto it produced
/// `/v1/decisions/v1/systemone`, then `/v1/decisions/systemone` -- both 404,
/// both indistinguishable from a provider outage.
///
/// Socket bases keep the suffix appended at the end so the base stays a literal
/// prefix, which `ProviderHttpTransport` relies on to recover the request path.
#[must_use]
pub fn systemone_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.starts_with("http+unix://") || base.starts_with("unix:") {
        return format!("{base}/v1/systemone");
    }
    if is_origin_only(base) {
        format!("{base}/v1/systemone")
    } else {
        base.to_string()
    }
}

/// Whether a URL names only a scheme and authority (`https://host`).
fn is_origin_only(url: &str) -> bool {
    match url.split_once("://") {
        Some((_, rest)) => !rest.contains('/'),
        None => true,
    }
}

pub(crate) fn truncate(text: &str, limit: usize) -> String {    if text.chars().count() <= limit {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(limit).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests;

mod trace;

use trace::record_decision_trace;
