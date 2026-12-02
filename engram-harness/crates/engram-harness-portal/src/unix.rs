//! One HTTP/1.1 exchange over a Unix socket.
//!
//! The portal does not reuse Engram's router (`handle_request` is
//! `pub(crate)` and takes three `StreamableHttpService` handles). It dials the
//! container's control socket with the same primitive Engram's own client
//! uses: a hyper handshake over a `UnixStream`.
//!
//! `hyper_util::rt::TokioIo` is the adapter, not a local shim. A hand-written
//! one previously failed to advance the read cursor, so a short body stalled
//! forever.

use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{HeaderName, HeaderValue, HOST};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;

/// A completed upstream exchange: status, headers and the exact body bytes.
pub struct Upstream {
    /// Status as the container sent it.
    pub status: StatusCode,
    /// Response headers, minus hop-by-hop ones.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    /// Body bytes, unmodified. The body *is* the contract on opaque routes.
    pub body: Bytes,
}

impl Upstream {
    /// The body as UTF-8, or `None`. Used only by the extract-and-rebuild mode.
    #[must_use]
    pub fn body_text(&self) -> Option<&str> {
        std::str::from_utf8(&self.body).ok()
    }

    /// Parse the body as JSON. Used only by the extract-and-rebuild mode.
    #[must_use]
    pub fn body_json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// A unix-socket exchange that could not complete. The text ends up in a
/// `502 container_unreachable` body, so it names the socket and the reason and
/// never a credential.
pub type UnixError = String;

/// Send one request over a fresh connection to `socket`.
///
/// `headers` are copied verbatim — that is how `Authorization` reaches Engram
/// untouched, so both layers can refuse independently. `Host` is forced to
/// `localhost` because a Unix socket has no authority.
pub async fn exchange(
    socket: &Path,
    method: Method,
    path_and_query: &str,
    headers: &[(HeaderName, HeaderValue)],
    body: Bytes,
    timeout: Duration,
) -> Result<Upstream, UnixError> {
    match tokio::time::timeout(timeout, send(socket, method, path_and_query, headers, body)).await {
        Ok(result) => result,
        Err(_) => Err(format!(
            "socket {} timed out after {} ms",
            socket.display(),
            timeout.as_millis()
        )),
    }
}

async fn send(
    socket: &Path,
    method: Method,
    path_and_query: &str,
    headers: &[(HeaderName, HeaderValue)],
    body: Bytes,
) -> Result<Upstream, UnixError> {
    let uri = path_and_query
        .parse::<hyper::Uri>()
        .map_err(|error| format!("invalid unix request path {path_and_query}: {error}"))?;
    let mut builder = Request::builder().method(method).uri(uri).header(HOST, "localhost");
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    let request = builder
        .body(Full::new(body))
        .map_err(|error| format!("build unix request: {error}"))?;

    let stream = UnixStream::connect(socket)
        .await
        .map_err(|error| format!("connect unix socket {}: {error}", socket.display()))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Full<Bytes>>(
        TokioIo::new(stream),
    )
    .await
    .map_err(|error| format!("unix http handshake: {error}"))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let response = sender
        .send_request(request)
        .await
        .map_err(|error| format!("unix send_request: {error}"))?;

    let status = response.status();
    let headers = response
        .headers()
        .iter()
        .filter(|(name, _)| !is_hop_by_hop(name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let body = response
        .into_body()
        .collect()
        .await
        .map_err(|error| format!("unix response body: {error}"))?
        .to_bytes();
    Ok(Upstream {
        status,
        headers,
        body,
    })
}

/// Hop-by-hop headers are per-connection and must not be relayed. `content-length`
/// is recomputed by the portal from the body it actually writes.
fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}
