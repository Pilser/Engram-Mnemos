//! Response construction. Every branch funnels through here so one place owns
//! the headers the portal may and may not emit.

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{HeaderName, HeaderValue, CACHE_CONTROL, CONTENT_TYPE};
use hyper::{Response, StatusCode};
use serde::Serialize;

use crate::auth::scrubbable;
use crate::refusal::Refusal;

/// The portal's body type. Upstream bodies are collected, so no streaming body
/// is needed anywhere in this crate.
pub type Body = Full<Bytes>;

/// A JSON response with a status.
#[must_use]
pub fn json(status: StatusCode, value: &serde_json::Value) -> Response<Body> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| {
        br#"{"error":{"type":"internal_error","message":"response encoding failed"}}"#.to_vec()
    });
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    // A control plane's answers are operational facts; a stale cached copy is
    // worse than a slow one.
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A serialisable value as a JSON response.
///
/// # Errors
/// [`Refusal::Internal`] when the value cannot be encoded.
pub fn json_of<T: Serialize>(
    status: StatusCode,
    value: &T,
) -> Result<Response<Body>, Refusal> {
    let value = serde_json::to_value(value).map_err(|error| Refusal::Internal {
        message: format!("response encoding failed: {error}"),
    })?;
    Ok(json(status, &value))
}

/// A refusal as the contract's `{"error": {…}}` body.
#[must_use]
pub fn refusal(body_of: &Refusal) -> Response<Body> {
    json(body_of.status(), &body_of.body())
}

/// Relay an upstream response: status, the headers that are safe to forward,
/// and the body bytes exactly as received.
///
/// Hop-by-hop headers are already gone from [`crate::unix::Upstream`].
/// Credential-bearing headers are dropped here as defence in depth.
#[must_use]
pub fn verbatim(
    status: StatusCode,
    headers: &[(HeaderName, HeaderValue)],
    body: Bytes,
) -> Response<Body> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    for (name, value) in headers {
        if scrubbable(name) {
            continue;
        }
        response.headers_mut().append(name.clone(), value.clone());
    }
    response
}

/// A plain-text diagnostic response, for methods the portal refuses itself.
#[must_use]
pub fn text(status: StatusCode, body: impl Into<String>) -> Response<Body> {
    let mut response = Response::new(Full::new(Bytes::from(body.into())));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    response
}
