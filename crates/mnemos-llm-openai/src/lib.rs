//! `OpenAI`-compatible chat provider (`OpenAI`, `Groq`, `Together`, `Ollama`).
//!
//! POSTs to `/chat/completions` (Chat Completions API) through the shared
//! [`ProviderTransport`] — TCP today, an HTTP-over-Unix socket in the wrapper
//! deployment. The wire body and retry policy are unchanged.

use async_trait::async_trait;
use mnemos_core::{
    ErrorTransport, LlmConfig, MnemosError, Result, TransportConfig, TransportError,
};
use mnemos_decision_gateway::{host_from_base, instance_headers, transport_from_base, ProviderTransport};

/// Chat client for any OpenAI-compatible `/chat/completions` endpoint.
pub struct OpenAiCompatibleProvider {
    transport: Box<dyn ProviderTransport>,
    base_url: String,
    model: String,
}

impl OpenAiCompatibleProvider {
    /// Build from explicit parts; trailing `/`s are stripped from `base_url`.
    ///
    /// A socket base URL needs its routing host either in a `?host=` query on
    /// `base_url` or in `MNEMOS_LLM_HOST_HEADER`. A malformed base URL is kept
    /// as an [`ErrorTransport`] so construction stays infallible.
    #[must_use]
    pub fn new(
        model: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        let api_key = api_key.into();
        let base = base_url.into().trim_end_matches('/').to_owned();
        let host_header = std::env::var("MNEMOS_LLM_HOST_HEADER")
            .ok()
            .filter(|host| !host.trim().is_empty())
            .unwrap_or_else(|| host_from_base(&base));
        let instance_id = TransportConfig::default().instance_id;
        let headers = instance_headers(&api_key, &host_header, &instance_id);
        let transport = transport_from_base(&base, &host_header, headers)
            .unwrap_or_else(|err| Box::new(ErrorTransport::new(err.to_string())) as Box<dyn ProviderTransport>);
        Self { transport, base_url: base, model: model.into() }
    }

    /// Build from unified [`LlmConfig`].
    #[must_use]
    pub fn from_config(config: &LlmConfig) -> Self {
        Self::new(config.model.clone(), config.base_url.clone(), config.api_key.clone())
    }

    /// Build with an injected transport (socket mode / tests). Auth, routing
    /// host and instance identity are already on that transport.
    #[must_use]
    pub fn with_transport(model: impl Into<String>, transport: Box<dyn ProviderTransport>) -> Self {
        Self { transport, base_url: String::new(), model: model.into() }
    }

    /// Build from config with an injected transport.
    #[must_use]
    pub fn from_config_with_transport(
        config: &LlmConfig,
        transport: Box<dyn ProviderTransport>,
    ) -> Self {
        Self::with_transport(config.model.clone(), transport)
    }

    /// Model sent in the `model` field.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Configured base URL (no trailing slash). Not used to dial — the
    /// transport owns the connection.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Chat-completions path, relative to the transport's base.
    #[must_use]
    pub fn chat_path() -> &'static str {
        "/chat/completions"
    }

    /// POST `messages` and return the assistant text.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Http`] on transport/JSON failures and
    /// [`MnemosError::Llm`] on non-2xx status or an unparsable body.
    async fn complete(&self, messages: serde_json::Value) -> Result<String> {
        self.complete_with_json_mode(messages, false).await
    }

    /// POST `messages`, optionally constraining decoding to a JSON object.
    ///
    /// `json_mode` sets `response_format: {"type": "json_object"}` so the
    /// model cannot think aloud when the caller needs machine parsing.
    /// Non-OpenAI-compatible backends may ignore the flag (then the
    /// trait-level repair loop is the backstop).
    async fn complete_with_json_mode(
        &self,
        messages: serde_json::Value,
        json_mode: bool,
    ) -> Result<String> {
        let start = std::time::Instant::now();
        let mut body = serde_json::json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0.0,
        });
        if json_mode {
            body["response_format"] = serde_json::json!({"type": "json_object"});
        }
        let out = self.send_and_extract(Self::chat_path(), &body).await;
        // Record the model and the prompt's *shape* (roles and lengths), not its
        // text: the prompt carries memory content, and telemetry is a file that
        // gets read and shared. Shape is enough to tell a truncated prompt from
        // a wrong one, and the reply's length is enough to tell "answered" from
        // "returned an empty string".
        {
            use std::collections::HashMap;
            let mut meta: HashMap<String, String> = HashMap::new();
            meta.insert("model_requested".to_string(), self.model.clone());
            meta.insert("json_mode".to_string(), json_mode.to_string());
            if let Some(items) = body.get("messages").and_then(serde_json::Value::as_array) {
                let shape: Vec<String> = items
                    .iter()
                    .map(|message| {
                        let role = message
                            .get("role")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("?");
                        let len = message
                            .get("content")
                            .and_then(serde_json::Value::as_str)
                            .map_or(0, str::len);
                        format!("{role}:{len}")
                    })
                    .collect();
                meta.insert("messages".to_string(), shape.join(","));
            }
            match &out {
                Ok(reply) => {
                    meta.insert("reply_chars".to_string(), reply.len().to_string());
                    // A reply that is only whitespace parses as empty downstream
                    // and looks like a provider returning nothing.
                    meta.insert(
                        "reply_empty".to_string(),
                        reply.trim().is_empty().to_string(),
                    );
                }
                Err(_) => {}
            }
            mnemos_telemetry::global().record_with_meta(
                "mnemos-llm-openai",
                "llm.trace",
                out.is_ok(),
                &out.as_ref().map_or_else(
                    |error| error.to_string(),
                    |reply| format!("{} chars", reply.len()),
                ),
                elapsed_ms(start),
                "",
                meta,
            );
        }
        mnemos_telemetry::global().record_with_latency(
            "mnemos-llm-openai",
            if json_mode { "llm.chat_json" } else { "llm.chat" },
            out.is_ok(),
            &out.as_ref().map_or_else(std::string::ToString::to_string, |s| {
                format!("{} chars", s.len())
            }),
            elapsed_ms(start),
        );
        out
    }

    /// Send one JSON body through the transport and extract the assistant text.
    ///
    /// Retries transient failures (network errors, 429, 408, 5xx) with
    /// exponential backoff. Client errors (400, 401, 403, 404) are not
    /// retried. Max retries configurable via `MNEMOS_LLM_MAX_RETRIES`
    /// (default 3). Status codes arrive typed from the transport, so the
    /// retry distinction survives the TCP/Unix switch.
    async fn send_and_extract(&self, path: &str, body: &serde_json::Value) -> Result<String> {
        let max_retries = max_retries();
        let mut last_err = String::new();
        for attempt in 0..=max_retries {
            match self.transport.post_json(path, body).await {
                Ok(json) => return extract_content(&json),
                Err(TransportError::Http { status, body: response }) => {
                    let err = TransportError::Http { status, body: response.clone() };
                    if !err.is_retriable() {
                        return Err(MnemosError::Llm(format!("HTTP {status}: {response}")));
                    }
                    last_err = format!("HTTP {status}");
                    if attempt < max_retries {
                        tokio::time::sleep(backoff(attempt)).await;
                        continue;
                    }
                    return Err(MnemosError::Llm(format!(
                        "HTTP {status} after {attempt} retries"
                    )));
                }
                Err(TransportError::Unreachable(message)) => {
                    last_err = message;
                    if attempt < max_retries {
                        tokio::time::sleep(backoff(attempt)).await;
                        continue;
                    }
                    return Err(MnemosError::Http(format!(
                        "transport error after {attempt} retries: {last_err}"
                    )));
                }
                Err(TransportError::Decode(message)) => {
                    return Err(MnemosError::Http(format!("decode error: {message}")));
                }
            }
        }
        Err(MnemosError::Http(format!("exhausted retries: {last_err}")))
    }
}

/// Max retry attempts from `MNEMOS_LLM_MAX_RETRIES` (default 3).
fn max_retries() -> usize {
    parse_max_retries(std::env::var("MNEMOS_LLM_MAX_RETRIES").ok().as_deref())
}

/// Pure parser behind [`max_retries`] (kept side-effect free so tests never
/// touch the shared process env — env-mutating tests race in parallel).
fn parse_max_retries(raw: Option<&str>) -> usize {
    raw.and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(3)
}

/// Exponential backoff: 100ms * 2^attempt, capped at 2s.
fn backoff(attempt: usize) -> std::time::Duration {
    let ms = 100_u64.saturating_mul(2_u64.saturating_pow(attempt as u32));
    std::time::Duration::from_millis(ms.min(2000))
}

/// Strip reasoning/think tags that some providers (DeepSeek) may embed in content.
///
/// DeepSeek reasoner separates `reasoning_content` from `content`, but other
/// deployments may inline `<think>...</think>` in `content`. Stripping here
/// makes all callers (tagger/scorer/extractor/contradiction/mitosis) tolerant
/// to unexpected reasoning without breaking JSON/number parsing. The separate
/// `reasoning_content` field is intentionally ignored — we want instant answers.
fn strip_reasoning(mut s: String) -> String {
    // Remove <think>...</think> case-insensitive loops
    loop {
        let low = s.to_lowercase();
        if let Some(start) = low.find("<think>") {
            if let Some(end) = low[start..].find("</think>") {
                let end_idx = start + end + "</think>".len();
                s.replace_range(start..end_idx, "");
                continue;
            }
        }
        break;
    }
    // Also strip <reasoning>...</reasoning> if present
    loop {
        let low = s.to_lowercase();
        if let Some(start) = low.find("<reasoning>") {
            if let Some(end) = low[start..].find("</reasoning>") {
                let end_idx = start + end + "</reasoning>".len();
                s.replace_range(start..end_idx, "");
                continue;
            }
        }
        break;
    }
    s
}

/// Pull `choices[0].message.content` out of a Chat Completions body.
///
/// # Errors
///
/// Returns [`MnemosError::Llm`] when the content string is absent.
fn extract_content(json: &serde_json::Value) -> Result<String> {
    let raw = json
        .pointer("/choices/0/message/content")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| MnemosError::Llm(format!("missing choices[0].message.content: {json}")))?;
    Ok(strip_reasoning(raw))
}

#[async_trait]
impl mnemos_llm_trait::LlmProvider for OpenAiCompatibleProvider {
    async fn chat(&self, prompt: &str) -> Result<String> {
        self.complete(serde_json::json!([{ "role": "user", "content": prompt }])).await
    }

    async fn chat_with_system(&self, system: &str, user: &str) -> Result<String> {
        self.complete(serde_json::json!([
            { "role": "system", "content": system },
            { "role": "user", "content": user },
        ]))
        .await
    }
}

#[async_trait]
impl mnemos_llm_trait::StructuredOutput for OpenAiCompatibleProvider {
    /// Constrained decoding: `response_format json_object`, then parse.
    async fn chat_json(&self, prompt: &str) -> Result<serde_json::Value> {
        let raw = self
            .complete_with_json_mode(
                serde_json::json!([{ "role": "user", "content": prompt }]),
                true,
            )
            .await?;
        serde_json::from_str(&raw).map_err(|e| {
            MnemosError::Llm(format!("json_mode reply was not JSON: {e}; reply: {raw}"))
        })
    }
}

/// Elapsed milliseconds, saturating.
fn elapsed_ms(start: std::time::Instant) -> u64 {
    start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_llm_trait::LlmProvider;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct ScriptedTransport {
        outcomes: Arc<Mutex<VecDeque<std::result::Result<serde_json::Value, TransportError>>>>,
        calls: Arc<AtomicUsize>,
    }

    impl ScriptedTransport {
        fn new(outcomes: Vec<std::result::Result<serde_json::Value, TransportError>>) -> Self {
            Self {
                outcomes: Arc::new(Mutex::new(outcomes.into())),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    #[async_trait]
    impl ProviderTransport for ScriptedTransport {
        async fn post_json(
            &self,
            _path: &str,
            _body: &serde_json::Value,
        ) -> std::result::Result<serde_json::Value, TransportError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut queue = self.outcomes.lock().expect("scripted queue");
            queue.pop_front().unwrap_or_else(|| {
                Err(TransportError::Unreachable("script exhausted".to_string()))
            })
        }

        fn describe(&self) -> String {
            "scripted".to_string()
        }
    }

    fn ok_reply() -> serde_json::Value {
        serde_json::json!({"choices": [{"message": {"content": "pong"}}]})
    }

    #[test]
    fn url_join_has_no_trailing_slash_duplication() {
        for base in ["https://api.openai.com/v1", "https://api.openai.com/v1/", "http://x///"] {
            let p = OpenAiCompatibleProvider::new("m", base, "k");
            assert!(!p.base_url().ends_with('/'), "{base}");
            assert!(OpenAiCompatibleProvider::chat_path().ends_with("/chat/completions"));
        }
    }

    #[test]
    fn from_config_maps_fields() {
        let cfg = LlmConfig {
            api_key: "k".into(),
            base_url: "http://localhost:11434/v1/".into(),
            model: "llama".into(),
            embedding_model: "emb".into(),
            embedding_base_url: "http://localhost:11434/v1".into(),
            embedding_dim: 1536,
        };
        let p = OpenAiCompatibleProvider::from_config(&cfg);
        assert_eq!(p.model(), "llama");
        assert_eq!(p.base_url(), "http://localhost:11434/v1");
    }

    #[test]
    fn empty_choices_yields_err() {
        let json = serde_json::json!({ "choices": [] });
        assert!(extract_content(&json).is_err());
        let json = serde_json::json!({ "id": "x" });
        assert!(extract_content(&json).is_err());
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff(0).as_millis(), 100);
        assert_eq!(backoff(1).as_millis(), 200);
        assert_eq!(backoff(2).as_millis(), 400);
        assert_eq!(backoff(3).as_millis(), 800);
        assert_eq!(backoff(4).as_millis(), 1600);
        // Capped at 2000ms.
        assert_eq!(backoff(10).as_millis(), 2000);
    }

    #[test]
    fn max_retries_defaults_to_three() {
        assert_eq!(parse_max_retries(None), 3);
        assert_eq!(parse_max_retries(Some("")), 3);
        assert_eq!(parse_max_retries(Some("not-a-number")), 3);
    }

    #[test]
    fn max_retries_reads_env() {
        assert_eq!(parse_max_retries(Some("5")), 5);
        assert_eq!(parse_max_retries(Some(" 2 ")), 2);
        assert_eq!(parse_max_retries(Some("0")), 0);
    }

    #[tokio::test]
    async fn retry_429_but_not_403() {
        let scripted = ScriptedTransport::new(vec![
            Err(TransportError::Http { status: 429, body: "slow".into() }),
            Ok(ok_reply()),
        ]);
        let provider = OpenAiCompatibleProvider::with_transport("m", Box::new(scripted.clone()));
        assert_eq!(provider.chat("ping").await.expect("after retry"), "pong");
        assert_eq!(scripted.calls.load(Ordering::SeqCst), 2);

        let scripted = ScriptedTransport::new(vec![Err(TransportError::Http {
            status: 403,
            body: "denied".into(),
        })]);
        let provider = OpenAiCompatibleProvider::with_transport("m", Box::new(scripted.clone()));
        let err = provider.chat("ping").await.expect_err("403 is not retried");
        assert!(err.to_string().contains("403"), "{err}");
        assert_eq!(scripted.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn ok_reply_is_not_retried() {
        let scripted = ScriptedTransport::new(vec![Ok(ok_reply())]);
        let provider = OpenAiCompatibleProvider::with_transport("m", Box::new(scripted));
        assert_eq!(provider.chat("ping").await.expect("reply"), "pong");
    }

    #[tokio::test]
    #[ignore = "needs a live OpenAI-compatible endpoint"]
    async fn live_chat_smoke() {
        let p = OpenAiCompatibleProvider::new("gpt-4o-mini", "https://api.openai.com/v1", "");
        let _ = p.chat("ping").await;
    }
}
