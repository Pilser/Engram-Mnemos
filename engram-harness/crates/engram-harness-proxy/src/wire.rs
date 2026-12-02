//! Responses, all with an exact `Content-Length`.
//!
//! Engram's socket transport collects the whole body and never expects chunked
//! framing from a peer, and `Full<Bytes>` always emits an exact length. One
//! constructor per shape here, so no call site can accidentally stream.

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{HeaderValue, CONTENT_TYPE};
use hyper::{Response, StatusCode};

/// A `Full` response with an optional `Content-Type`, defaulting to JSON.
#[must_use]
pub fn full(status: StatusCode, body: Bytes, content_type: Option<&str>) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    let value = content_type
        .and_then(|value| HeaderValue::from_str(value).ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));
    response.headers_mut().insert(CONTENT_TYPE, value);
    response
}

/// A JSON response. Serialisation of a `serde_json::Value` cannot fail in
/// practice; the fallback is a literal so no `unwrap` sits on a live path.
#[must_use]
pub fn json(status: StatusCode, body: &serde_json::Value) -> Response<Full<Bytes>> {
    let encoded = match serde_json::to_vec(body) {
        Ok(encoded) => encoded,
        Err(_) => b"{\"error\":{\"type\":\"proxy_encode\",\"message\":\"encode\"}}".to_vec(),
    };
    full(status, Bytes::from(encoded), Some("application/json"))
}
