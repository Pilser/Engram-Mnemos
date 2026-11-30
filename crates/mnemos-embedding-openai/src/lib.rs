//! OpenAI-compatible embeddings provider.
//!
//! POSTs to `/embeddings` (Embeddings API) with `{ model, input }` through the
//! shared [`ProviderTransport`]. Works against `OpenAI` or any OpenAI-compatible
//! endpoint (local servers, gateways, a wrapper socket) — bearer auth is
//! attached only when an API key is configured.

use async_trait::async_trait;
use mnemos_core::{
    ErrorTransport, LlmConfig, MnemosError, Result, TransportConfig, TransportError,
};
use mnemos_decision_gateway::{host_from_base, instance_headers, transport_from_base, ProviderTransport};

/// Embedding client for any OpenAI-compatible `/embeddings` endpoint.
pub struct OpenAiEmbeddingProvider {
    transport: Box<dyn ProviderTransport>,
    base_url: String,
    model: String,
}

impl OpenAiEmbeddingProvider {
    /// Build from explicit parts; trailing `/`s are stripped from `base_url`.
    ///
    /// A socket base URL needs its routing host either in a `?host=` query on
    /// `base_url` or in `MNEMOS_EMBEDDING_HOST_HEADER`. A malformed base URL is
    /// kept as an [`ErrorTransport`] so construction stays infallible.
    #[must_use]
    pub fn new(
        embedding_model: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        let api_key = api_key.into();
        let base = base_url.into().trim_end_matches('/').to_owned();
        let host_header = std::env::var("MNEMOS_EMBEDDING_HOST_HEADER")
            .ok()
            .filter(|host| !host.trim().is_empty())
            .unwrap_or_else(|| host_from_base(&base));
        let instance_id = TransportConfig::default().instance_id;
        let headers = instance_headers(&api_key, &host_header, &instance_id);
        let transport = transport_from_base(&base, &host_header, headers)
            .unwrap_or_else(|err| Box::new(ErrorTransport::new(err.to_string())) as Box<dyn ProviderTransport>);
        Self { transport, base_url: base, model: embedding_model.into() }
    }

    /// Build from unified [`LlmConfig`].
    ///
    /// Uses the [`LlmConfig::embedding_model`] field (not [`LlmConfig::model`])
    /// and `embedding_base_url` when set (falls back to `base_url`).
    #[must_use]
    pub fn from_config(config: &LlmConfig) -> Self {
        let base = if config.embedding_base_url.trim().is_empty() {
            config.base_url.clone()
        } else {
            config.embedding_base_url.clone()
        };
        Self::new(
            config.embedding_model.clone(),
            base,
            config.api_key.clone(),
        )
    }

    /// Build with an injected transport (socket mode / tests).
    #[must_use]
    pub fn with_transport(model: impl Into<String>, transport: Box<dyn ProviderTransport>) -> Self {
        Self { transport, base_url: String::new(), model: model.into() }
    }

    /// Model sent in the `model` field.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Configured base URL (no trailing slash). Not used to dial.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Embeddings path, relative to the transport's base.
    #[must_use]
    pub fn embeddings_path() -> &'static str {
        "/embeddings"
    }

    /// POST an `input` payload and return the raw JSON body with its status.
    async fn post_raw(&self, input: serde_json::Value) -> Result<serde_json::Value> {
        let body = serde_json::json!({
            "model": self.model,
            "input": input,
        });
        match self.transport.post_json(Self::embeddings_path(), &body).await {
            Ok(json) => Ok(json),
            Err(TransportError::Http { status, body }) => {
                Err(MnemosError::Embedding(format!("HTTP {status}: {body}")))
            }
            // Both of these are failures of *this* step. Reporting them as bare
            // `http: ...` made an unreachable embedding server
            // indistinguishable from a graph-query failure, so an operator
            // could not tell which dependency was down.
            Err(TransportError::Unreachable(message)) => {
                Err(MnemosError::Embedding(format!("unreachable: {message}")))
            }
            Err(TransportError::Decode(message)) => {
                Err(MnemosError::Embedding(format!("decode: {message}")))
            }
        }
    }

    /// Native `OpenAI` batch: one POST with `input` as an array of texts.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Http`] on transport/JSON failures and
    /// [`MnemosError::Embedding`] on non-2xx status or an unparsable body.
    async fn embed_batch_native(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let json = self.post_raw(serde_json::json!(texts)).await?;
        extract_embeddings(&json)
    }
}

/// Pull `data[0].embedding` out of an Embeddings response body.
///
/// # Errors
///
/// Returns [`MnemosError::Embedding`] when `data[0].embedding` is absent
/// or empty.
fn extract_embedding(json: &serde_json::Value) -> Result<Vec<f32>> {
    let all = extract_embeddings(json)?;
    all.into_iter().next().ok_or_else(|| {
        MnemosError::Embedding(format!("missing data[0].embedding: {json}"))
    })
}

/// Pull every `data[i].embedding` out of an Embeddings response body.
///
/// # Errors
///
/// Returns [`MnemosError::Embedding`] when `data` is absent, empty, or any
/// entry lacks a parseable `embedding` array.
fn extract_embeddings(json: &serde_json::Value) -> Result<Vec<Vec<f32>>> {
    let data = json
        .pointer("/data")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| MnemosError::Embedding(format!("missing data[]: {json}")))?;
    if data.is_empty() {
        return Err(MnemosError::Embedding(format!("empty data[]: {json}")));
    }
    data.iter()
        .map(|entry| {
            entry
                .pointer("/embedding")
                .and_then(|v| serde_json::from_value::<Vec<f32>>(v.clone()).ok())
                .ok_or_else(|| {
                    MnemosError::Embedding(format!("missing data[].embedding: {json}"))
                })
        })
        .collect()
}

#[async_trait]
impl mnemos_embedding_trait::EmbeddingProvider for OpenAiEmbeddingProvider {
    /// Embed one text via `POST {base}/embeddings`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Http`] on transport/JSON failures and
    /// [`MnemosError::Embedding`] on non-2xx status or an unparsable body.
    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let start = std::time::Instant::now();
        let out: Result<Vec<f32>> = async {
            let json = self.post_raw(serde_json::json!(text)).await?;
            extract_embedding(&json)
        }
        .await;
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        mnemos_telemetry::global().record_with_latency(
            "mnemos-embedding-openai",
            "embed",
            out.is_ok(),
            &out.as_ref().map_or_else(std::string::ToString::to_string, |v| format!("{} dim", v.len())),
            ms,
        );
        out
    }

    /// Embed a batch with one native POST (`input` as array of texts).
    ///
    /// Falls back to sequential [`Self::embed`] calls when the native
    /// batch request fails for any reason.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Http`] on transport/JSON failures and
    /// [`MnemosError::Embedding`] when the model (or fallback) fails.
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let start = std::time::Instant::now();
        let out = if let Ok(out) = self.embed_batch_native(texts).await {
            Ok(out)
        } else {
            let mut out = Vec::with_capacity(texts.len());
            for t in texts {
                out.push(self.embed(t).await?);
            }
            Ok(out)
        };
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        mnemos_telemetry::global().record_with_latency(
            "mnemos-embedding-openai",
            "embed_batch",
            out.is_ok(),
            &format!("batch {}", texts.len()),
            ms,
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_embedding_trait::EmbeddingProvider;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct ScriptedTransport {
        outcomes: Arc<Mutex<VecDeque<std::result::Result<serde_json::Value, TransportError>>>>,
        calls: Arc<AtomicUsize>,
        paths: Arc<Mutex<Vec<String>>>,
    }

    impl ScriptedTransport {
        fn new(outcomes: Vec<std::result::Result<serde_json::Value, TransportError>>) -> Self {
            Self {
                outcomes: Arc::new(Mutex::new(outcomes.into())),
                calls: Arc::new(AtomicUsize::new(0)),
                paths: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl ProviderTransport for ScriptedTransport {
        async fn post_json(
            &self,
            path: &str,
            _body: &serde_json::Value,
        ) -> std::result::Result<serde_json::Value, TransportError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.paths.lock().expect("paths").push(path.to_string());
            let mut queue = self.outcomes.lock().expect("scripted queue");
            queue.pop_front().unwrap_or_else(|| {
                Err(TransportError::Unreachable("script exhausted".to_string()))
            })
        }

        fn describe(&self) -> String {
            "scripted".to_string()
        }
    }

    fn embedding_body() -> serde_json::Value {
        serde_json::json!({
            "data": [{"embedding": [0.1, 0.2, 0.3]}],
        })
    }

    #[test]
    fn url_join_has_no_trailing_slash_duplication() {
        for base in [
            "https://api.openai.com/v1",
            "https://api.openai.com/v1/",
            "http://x///",
        ] {
            let p = OpenAiEmbeddingProvider::new("emb", base, "k");
            assert!(!p.base_url().ends_with('/'), "{base}");
            assert!(OpenAiEmbeddingProvider::embeddings_path().ends_with("/embeddings"));
        }
    }

    #[test]
    fn from_config_maps_embedding_model_field() {
        let cfg = LlmConfig {
            api_key: "k".into(),
            base_url: "http://localhost:11434/v1/".into(),
            model: "llama".into(),
            embedding_model: "emb".into(),
            embedding_base_url: "http://localhost:11434/v1".into(),
            embedding_dim: 1536,
        };
        let p = OpenAiEmbeddingProvider::from_config(&cfg);
        assert_eq!(p.model(), "emb");
        assert_eq!(p.base_url(), "http://localhost:11434/v1");
    }

    #[test]
    fn data_shape_parses_to_vec() {
        let json = serde_json::json!({
            "object": "list",
            "data": [
                { "object": "embedding", "index": 0, "embedding": [0.1, 0.2, 0.3] },
                { "object": "embedding", "index": 1, "embedding": [0.4, 0.5] },
            ],
            "model": "text-embedding-3-small",
        });
        let single = extract_embedding(&json).unwrap();
        assert_eq!(single, vec![0.1_f32, 0.2, 0.3]);
        let batch = extract_embeddings(&json).unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[1], vec![0.4_f32, 0.5]);
    }

    #[test]
    fn empty_data_yields_err() {
        let json = serde_json::json!({ "object": "list", "data": [] });
        assert!(extract_embedding(&json).is_err());
        assert!(extract_embeddings(&json).is_err());
        let missing = serde_json::json!({ "id": "x" });
        assert!(extract_embedding(&missing).is_err());
        assert!(extract_embeddings(&missing).is_err());
    }

    #[tokio::test]
    async fn transport_posts_to_embeddings_path_and_maps_status() {
        let scripted = ScriptedTransport::new(vec![Ok(embedding_body())]);
        let provider = OpenAiEmbeddingProvider::with_transport("emb", Box::new(scripted.clone()));
        assert_eq!(provider.embed("ping").await.expect("vector"), vec![0.1, 0.2, 0.3]);
        assert_eq!(scripted.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            scripted.paths.lock().expect("paths").first().map(String::as_str),
            Some("/embeddings")
        );

        let scripted = ScriptedTransport::new(vec![Err(TransportError::Http {
            status: 403,
            body: "denied".into(),
        })]);
        let provider = OpenAiEmbeddingProvider::with_transport("emb", Box::new(scripted.clone()));
        let err = provider.embed("ping").await.expect_err("403 is not retried");
        assert!(err.to_string().contains("403"), "{err}");
        assert_eq!(scripted.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    #[ignore = "needs a live OpenAI-compatible endpoint"]
    async fn live_embed_smoke() {
        let p = OpenAiEmbeddingProvider::new(
            "text-embedding-3-small",
            "https://api.openai.com/v1",
            "",
        );
        let _ = p.embed("ping").await;
    }
}
