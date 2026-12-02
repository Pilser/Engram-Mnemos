//! The accept loop and the request handler.
//!
//! One responsibility per layer: [`crate::routes`] decides whether a path is
//! served, [`crate::upstream`] decides where it goes, [`crate::identity`]
//! decides who is calling, [`crate::forward`] talks to the provider. This module
//! only wires them in that order and writes the answer.
//!
//! The handler never retries. A status the provider returned is written out
//! unchanged, including `401`; only a *pre-forward* refusal invents a status, and
//! those are named in [`ProxyError::status`].

use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::net::UnixListener;

use crate::config::ProxyConfig;
use crate::error::{ProxyError, Result};
use crate::forward::{client, forward};
use crate::identity::{identity, PeerIdentity, INSTANCE_HEADER};
use crate::routes::{allowed_paths, clean, owner};
use crate::wire;

/// Shared state for the accept loop. Cloned per connection behind an `Arc`: the
/// `reqwest` client keeps its connection pool, and the config is read without
/// copying it.
pub struct Proxy {
    cfg: Arc<ProxyConfig>,
    client: reqwest::Client,
}

impl Proxy {
    /// Build the proxy, including the one HTTP client it will ever use.
    ///
    /// # Errors
    /// [`ProxyError::Request`] if the client cannot be built, and
    /// [`ProxyError::Request`] if the configured socket mode is not owner-only.
    pub fn new(cfg: ProxyConfig) -> Result<Self> {
        cfg.validate()?;
        let client = client(cfg.timeout)?;
        Ok(Self {
            cfg: Arc::new(cfg),
            client,
        })
    }

    /// Build with a caller-supplied client, so a test can point at a local
    /// upstream without depending on the TLS backend's configuration.
    #[must_use]
    pub fn with_client(cfg: ProxyConfig, client: reqwest::Client) -> Self {
        Self {
            cfg: Arc::new(cfg),
            client,
        }
    }

    /// The configuration this proxy serves.
    #[must_use]
    pub fn config(&self) -> &ProxyConfig {
        &self.cfg
    }

    /// Accept connections until the listener is dropped or fails.
    ///
    /// Requests are served **concurrently**: a provider answer takes seconds and
    /// serialising them would turn one slow decision into a queue for every
    /// other caller of the same instance.
    ///
    /// # Errors
    /// [`ProxyError::Io`] if `accept` fails for a reason other than a transient
    /// connection abort.
    pub async fn serve(self, listener: UnixListener) -> Result<()> {
        let proxy = Arc::new(self);
        loop {
            let (stream, _addr) = match listener.accept().await {
                Ok(accepted) => accepted,
                // A peer that connected and vanished mid-handshake is not a
                // listener failure: the socket is still bound and healthy.
                Err(error) if is_transient(&error) => continue,
                Err(source) => {
                    return Err(ProxyError::io(
                        "accept provider socket connection",
                        proxy.config().socket.clone(),
                        source,
                    ))
                }
            };
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let proxy = Arc::clone(&proxy);
                    async move { proxy.handle(request).await }
                });
                // A per-connection error is that connection's problem: the
                // client hung up, or spoke something that is not HTTP/1.1.
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    }

    /// Serve exactly one already-accepted connection. Used by tests that need a
    /// bounded run rather than an accept loop.
    ///
    /// # Errors
    /// [`ProxyError::Request`] if the connection cannot be served.
    pub async fn serve_one(self: Arc<Self>, stream: tokio::net::UnixStream) -> Result<()> {
        let service = service_fn(move |request: Request<Incoming>| {
            let proxy = Arc::clone(&self);
            async move { proxy.handle(request).await }
        });
        http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service)
            .await
            .map_err(|error| ProxyError::Request(format!("serve connection: {error}")))
    }

    /// One request, start to finish. The service signature needs an `Infallible`
    /// error, so the refusal is turned into a response here rather than being
    /// lost as a connection reset.
    async fn handle(
        &self,
        request: Request<Incoming>,
    ) -> std::result::Result<Response<Full<Bytes>>, Infallible> {
        Ok(match self.dispatch(request).await {
            Ok(response) => response,
            Err(error) => refusal(&error),
        })
    }

    async fn dispatch(&self, request: Request<Incoming>) -> Result<Response<Full<Bytes>>> {
        let peer = PeerIdentity::from_socket(&self.cfg.socket);
        let header = request
            .headers()
            .get(INSTANCE_HEADER)
            .and_then(|value| value.to_str().ok());
        // Identity is resolved before anything else, so a caller cannot map the
        // socket's surface by probing with a mismatched header.
        let _instance = identity(&peer, header)?;

        let path = request.uri().path().to_owned();

        // A probe must be able to tell a live proxy from a dead one without
        // spending a provider call.
        if request.method() == Method::GET && clean(&path) == "/health" {
            return Ok(wire::json(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "proxy": true,
                    "configured": self.cfg.configured(),
                    "allowed": allowed_paths(),
                }),
            ));
        }

        // Only POST reaches a provider. A GET on a provider path is not a
        // smaller request; it is a different one, and it is refused.
        if request.method() != Method::POST {
            return Err(ProxyError::PathNotAllowed { path });
        }

        let name = owner(&path).ok_or_else(|| ProxyError::PathNotAllowed { path: path.clone() })?;
        let upstream = self
            .cfg
            .upstream(name)
            .ok_or(ProxyError::UpstreamMissing { name })?;
        let url = upstream
            .resolve(&path)
            .ok_or(ProxyError::PathMismatch { path: path.clone(), name })?;

        let body = request
            .into_body()
            .collect()
            .await
            .map_err(|error| ProxyError::Request(format!("read request body: {error}")))?
            .to_bytes();

        let relay = forward(&self.client, upstream, &url, &body).await?;
        Ok(wire::full(
            StatusCode::from_u16(relay.status).unwrap_or(StatusCode::BAD_GATEWAY),
            relay.body,
            relay.content_type.as_deref(),
        ))
    }
}

/// A transient accept failure: the peer aborted before the handshake finished.
fn is_transient(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::Interrupted
    )
}

/// Turn a pre-forward refusal into a status and a body naming the reason.
///
/// The allow-list appears on a `404` and nowhere else: repeating it on every
/// refusal would describe the socket's surface to a caller that failed identity.
fn refusal(error: &ProxyError) -> Response<Full<Bytes>> {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut body = json!({
        "error": {
            "type": error.kind(),
            "message": error.to_string(),
        }
    });
    if matches!(error, ProxyError::PathNotAllowed { .. }) {
        if let Some(object) = body.get_mut("error").and_then(serde_json::Value::as_object_mut) {
            object.insert("allowed".to_owned(), json!(allowed_paths()));
        }
    }
    wire::json(status, &body)
}

#[cfg(test)]
mod tests;
