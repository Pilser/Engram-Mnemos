//! Shared provider transports (WP-08).
//!
//! Both implementations satisfy [`mnemos_core::ProviderTransport`]. `TcpTransport`
//! is a straight port of the providers' existing `reqwest::Client` calls;
//! `UnixTransport` speaks HTTP/1.1 over `TokioIo<UnixStream>`.
//!
//! **No connection pooling:** `UnixTransport` opens one connection per request.
//! That is deliberate for decision/ingest traffic — do not "optimise" it until
//! measurements justify a pooled variant.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::handshake;
use hyper_util::rt::TokioIo;
use mnemos_core::{ProviderTransport, TransportError, INSTANCE_HEADER};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST,
    TRANSFER_ENCODING,
};
use serde_json::Value;

use crate::systemone::{HttpTransport, HttpResponse};
use crate::{GatewayError, Result};

/// Build the outbound header set shared by both transports.
///
/// The instance id is stored in `headers` and re-applied on every request.
/// When `api_key` is empty no `Authorization` header is produced — the wrapper
/// owns the key in socket mode. If a key *is* supplied alongside a socket, it
/// is sent and the wrapper overwrites it (for TCP deployments).
#[must_use]
pub fn instance_headers(api_key: &str, host_header: &str, instance_id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if !api_key.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&format!("Bearer {api_key}")) {
            headers.insert(AUTHORIZATION, value);
        }
    }
    if let Ok(value) = HeaderValue::from_str(instance_id) {
        headers.insert(INSTANCE_HEADER, value);
    }
    if !host_header.is_empty() {
        if let Ok(value) = HeaderValue::from_str(host_header) {
            headers.insert(HOST, value);
        }
    }
    headers
}

/// Host to put in the `Host` header when the base URL is TCP. Socket URLs have
/// no authority, so this returns an empty string for them; the caller must
/// supply the host explicitly (or via `?host=` in the socket URL).
#[must_use]
pub fn host_from_base(base_url: &str) -> String {
    if is_socket_base(base_url) {
        return String::new();
    }
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

fn is_socket_base(base_url: &str) -> bool {
    base_url.starts_with("http+unix://") || base_url.starts_with("unix:")
}

fn instance_from(headers: &HeaderMap) -> String {
    headers
        .get(INSTANCE_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("engram")
        .to_string()
}

/// Existing `reqwest` behaviour, moved behind the transport trait verbatim:
/// same client (default or configured timeout), same auth header, same JSON
/// body, same status/error mapping.
pub struct TcpTransport {
    base_url: String,
    client: reqwest::Client,
    headers: HeaderMap,
    instance: String,
}

impl TcpTransport {
    /// Build a TCP transport. `timeout: None` matches `reqwest::Client::new()`.
    ///
    /// # Errors
    ///
    /// Returns a config error if the client cannot be built.
    pub fn new(
        base_url: impl Into<String>,
        headers: HeaderMap,
        timeout: Option<Duration>,
    ) -> Result<Self> {
        let mut builder = reqwest::Client::builder();
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        let client = builder.build().map_err(GatewayError::from)?;
        let instance = instance_from(&headers);
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            client,
            headers,
            instance,
        })
    }
}

#[async_trait]
impl ProviderTransport for TcpTransport {
    async fn post_json(&self, path: &str, body: &Value) -> std::result::Result<Value, TransportError> {
        // Accept both a request path and a fully-formed URL. A deployment that
        // names its endpoint as the base URL yields no path at all, and blindly
        // prepending the base to that produced
        // `https://host/v1/decisionshttps://host/v1/decisions`; forcing "/"
        // instead produced a trailing slash, which the provider answers with
        // 307, and `reqwest` does not follow redirects on POST. Both surfaced
        // as an auth error from a valid key.
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_string()
        } else {
            let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
            format!("{}{}", self.base_url, path)
        };
        let mut request = self
            .client
            .post(url)
            .headers(self.headers.clone())
            .json(body);
        if let Ok(value) = HeaderValue::from_str(&self.instance) {
            request = request.header(INSTANCE_HEADER, value);
        }
        let response = request.send().await.map_err(|err| {
            // Connect/timeout/build failures are all transport-level here.
            TransportError::Unreachable(err.to_string())
        })?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|err| {
            TransportError::Unreachable(err.to_string())
        })?;
        if !(200..300).contains(&status) {
            return Err(TransportError::Http { status, body: text });
        }
        serde_json::from_str(&text).map_err(TransportError::from)
    }

    fn describe(&self) -> String {
        "tcp".to_string()
    }
}

/// HTTP/1.1 over a Unix socket. `host_header` is required: the wrapper routes
/// on it, and HTTP/1.1 requires a `Host` on every request.
pub struct UnixTransport {
    socket: PathBuf,
    host_header: String,
    headers: HeaderMap,
    instance: String,
}

impl UnixTransport {
    /// Build a Unix transport. Fails if `host_header` is empty.
    ///
    /// # Errors
    ///
    /// Returns a config error naming the empty host.
    pub fn new(
        socket: PathBuf,
        host_header: impl Into<String>,
        headers: HeaderMap,
    ) -> Result<Self> {
        let host_header = host_header.into();
        if host_header.trim().is_empty() {
            return Err(GatewayError::Config(
                "unix provider transport requires a Host header (pass host_header or ?host=...)"
                    .to_string(),
            ));
        }
        let instance = instance_from(&headers);
        Ok(Self { socket, host_header, headers, instance })
    }
}

#[async_trait]
impl ProviderTransport for UnixTransport {
    async fn post_json(&self, path: &str, body: &Value) -> std::result::Result<Value, TransportError> {
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|err| {
                TransportError::Unreachable(format!(
                    "unix socket {}: {err}",
                    self.socket.display()
                ))
            })?;
        let (mut sender, connection) = handshake(TokioIo::new(stream))
            .await
            .map_err(|err| TransportError::Unreachable(err.to_string()))?;
        tokio::spawn(connection);

        let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
        // Origin-form request line (`POST /v1/...`), which is what a reverse
        // proxy on a Unix socket expects. An absolute URI here would emit
        // `POST http://host/v1/...`, and hyper cannot build one without a
        // scheme+authority, so we set the authority separately.
        let uri = path.parse::<hyper::Uri>().map_err(|err| {
            TransportError::Unreachable(format!("invalid request path {path:?}: {err}"))
        })?;
        let mut builder = hyper::Request::builder()
            .method(hyper::Method::POST)
            .uri(uri)
            .header(HOST, &self.host_header)
            .header(CONTENT_TYPE, "application/json");
        for (name, value) in &self.headers {
            // Full bodies carry an exact length; never emit chunked framing.
            if name == HOST || name == CONTENT_LENGTH || name == TRANSFER_ENCODING {
                continue;
            }
            builder = builder.header(name.clone(), value.clone());
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(INSTANCE_HEADER.as_bytes()),
            HeaderValue::from_str(&self.instance),
        ) {
            builder = builder.header(name, value);
        }
        let json = serde_json::to_vec(body).map_err(TransportError::from)?;
        let request = builder
            .body(Full::new(Bytes::from(json)))
            .map_err(|err| TransportError::Decode(err.to_string()))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|err| TransportError::Unreachable(err.to_string()))?;
        let status = response.status().as_u16();
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(|err| TransportError::Unreachable(err.to_string()))?
            .to_bytes();
        if !(200..300).contains(&status) {
            return Err(TransportError::Http {
                status,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        serde_json::from_slice(&bytes).map_err(TransportError::from)
    }

    fn describe(&self) -> String {
        format!("unix:{}", self.socket.display())
    }
}

/// Build a transport from a configured base URL.
///
/// ```text
/// https://host/…            -> Tcp
/// http://host:port/…        -> Tcp
/// http+unix:///run/x.sock   -> Unix (host from `host_header` or `?host=`)
/// unix:/run/x.sock          -> Unix (alias)
/// ```
///
/// `host_header` is ignored for TCP (the URL authority supplies it) and
/// required for Unix. Unknown schemes produce an error naming the value.
///
/// # Errors
///
/// Returns a config error for an unknown scheme, a missing host, or a client
/// build failure.
pub fn transport_from_base(
    base_url: &str,
    host_header: &str,
    headers: HeaderMap,
) -> Result<Box<dyn ProviderTransport>> {
    transport_from_base_with_timeout(base_url, host_header, headers, None)
}

/// As [`transport_from_base`], with the decision provider's configured timeout.
///
/// # Errors
///
/// See [`transport_from_base`].
pub fn transport_from_base_with_timeout(
    base_url: &str,
    host_header: &str,
    headers: HeaderMap,
    timeout: Option<Duration>,
) -> Result<Box<dyn ProviderTransport>> {
    let base = base_url.trim();
    if let Some(rest) = base.strip_prefix("http+unix://").or_else(|| base.strip_prefix("unix:")) {
        let (socket, query_host) = split_socket(rest);
        let host = query_host.as_deref().unwrap_or(host_header);
        let transport = UnixTransport::new(PathBuf::from(socket), host, headers)?;
        return Ok(Box::new(transport));
    }
    if base.starts_with("http://") || base.starts_with("https://") {
        let transport = TcpTransport::new(base, headers, timeout)?;
        return Ok(Box::new(transport));
    }
    Err(GatewayError::Config(format!(
        "unknown provider transport scheme in {base_url:?} (expected http, https, http+unix://, or unix:)"
    )))
}

fn split_socket(rest: &str) -> (String, Option<String>) {
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    let host = query.and_then(|query| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix("host="))
            .filter(|host| !host.is_empty())
            .map(str::to_owned)
    });
    (path.to_string(), host)
}

/// Adapts the shared provider transport to the gateway's text-oriented test
/// seam. The bearer argument is ignored: auth is already in the transport's
/// header map, so no header name appears in this adapter.
pub struct ProviderHttpTransport {
    transport: Box<dyn ProviderTransport>,
    base_url: String,
}

impl ProviderHttpTransport {
    #[must_use]
    pub fn new(transport: Box<dyn ProviderTransport>, base_url: impl Into<String>) -> Self {
        Self { transport, base_url: base_url.into() }
    }
}

#[async_trait]
impl HttpTransport for ProviderHttpTransport {
    async fn post_json(
        &self,
        url: &str,
        _bearer: Option<&str>,
        body: &Value,
    ) -> Result<HttpResponse> {
        let base = self.base_url.trim().trim_end_matches('/');
        // When the base URL *is* the endpoint (a deployment naming its own
        // path), there is no request path to strip. Hand the adapter the full
        // URL; `TcpTransport` sends an absolute URL unchanged rather than
        // prepending the base to it a second time.
        if url.trim_end_matches('/') == base {
            return match self.transport.post_json(base, body).await {
                Ok(value) => Ok(HttpResponse { status: 200, text: value.to_string() }),
                Err(TransportError::Http { status, body }) => Ok(HttpResponse { status, text: body }),
                Err(TransportError::Unreachable(message)) => Err(GatewayError::Transport {
                    provider: self.transport.describe(),
                    message,
                }),
                Err(TransportError::Decode(message)) => Err(GatewayError::Wire {
                    provider: self.transport.describe(),
                    message,
                }),
            };
        }
        let path = url.strip_prefix(base).unwrap_or(url);
        let path = if path.is_empty() { "/" } else { path };
        match self.transport.post_json(path, body).await {
            Ok(value) => Ok(HttpResponse { status: 200, text: value.to_string() }),
            Err(TransportError::Http { status, body }) => Ok(HttpResponse { status, text: body }),
            Err(TransportError::Unreachable(message)) => Err(GatewayError::Transport {
                provider: self.transport.describe(),
                message,
            }),
            Err(TransportError::Decode(message)) => Err(GatewayError::Wire {
                provider: self.transport.describe(),
                message,
            }),
        }
    }
}

#[cfg(test)]
mod tests;
