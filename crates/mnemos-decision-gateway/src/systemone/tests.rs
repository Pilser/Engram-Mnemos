use super::*;
use crate::DecisionKind;
use async_trait::async_trait;
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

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

/// The base URL is a deployment value and may carry a path.
///
/// Appending `/v1/systemone` unconditionally sent
/// `https://api.inceptionlabs.ai/v1/decisions/v1/systemone` and 404'd, while
/// the same host answered 200 at `/v1/decisions` and `/v1/systemone`. That
/// looked like a dead vendor, not a wrong URL.
#[test]
fn systemone_url_matches_the_verified_provider_paths() {
    // Every row here was checked against the live API; see the doc table.
    for (base, want) in [
        // TypeSafe: origin only, so the documented path is added.
        ("https://api.typesafe.ai", "https://api.typesafe.ai/v1/systemone"),
        ("https://api.typesafe.ai/", "https://api.typesafe.ai/v1/systemone"),
        // Inception: both of these answer 200 as-is.
        (
            "https://api.inceptionlabs.ai/v1",
            "https://api.inceptionlabs.ai/v1",
        ),
        (
            "https://api.inceptionlabs.ai/v1/decisions",
            "https://api.inceptionlabs.ai/v1/decisions",
        ),
        (
            "https://api.inceptionlabs.ai/v1/systemone",
            "https://api.inceptionlabs.ai/v1/systemone",
        ),
    ] {
        assert_eq!(systemone_url(base), want, "base {base}");
    }
    // The doubled and invented suffixes both 404 at inception; they must never
    // be produced from a configured base.
    assert_ne!(
        systemone_url("https://api.inceptionlabs.ai/v1/decisions"),
        "https://api.inceptionlabs.ai/v1/decisions/systemone"
    );
}

/// A socket base must stay a literal prefix of the URL.
///
/// `ProviderHttpTransport` recovers the request path by stripping `base_url`,
/// so a URL that inserts anything before `?host=` stops matching and is sent as
/// an absolute URI instead of an origin-form request line.
#[test]
fn systemone_url_appends_at_the_end_for_sockets() {
    let base = "http+unix:///run/wrap/llm.sock?host=api";
    let url = systemone_url(base);
    assert_eq!(url, "http+unix:///run/wrap/llm.sock?host=api/v1/systemone");
    assert!(
        url.strip_prefix(base).is_some(),
        "base must remain a prefix so the transport can strip it: {url}"
    );
}
