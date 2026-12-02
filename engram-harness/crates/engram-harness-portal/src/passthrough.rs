//! The two pass-through modes, readiness, and liveness.
//!
//! * `/status`, `/stats`, `/health` — **extract and rebuild**. Only the fields
//!   the portal publishes are read; the shape is the portal's own.
//! * everything else (`/cli`, `/mcp`, `/artifact/<id>`, …) — **verbatim**. There
//!   the body *is* the contract, so the bytes are relayed untouched.
//!
//! Readiness is a real operation, not a parsed field: `POST /cli {"command":"stats"}`.
//! `indexes` is absent from the socket `/status` (ENG-006), so parsing it would
//! read a key nobody emits.

use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use hyper::header::{HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use hyper::{Method, StatusCode};
use serde_json::json;

use crate::refusal::Refusal;
use crate::status_view::StatusView;
use crate::unix::exchange;

/// Default per-probe timeout, used by the doc-shaped entry points.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// One opaque request, already split into the pieces a Unix dial needs.
pub struct UpstreamRequest {
    /// Method as the client sent it.
    pub method: Method,
    /// Path plus query, exactly as received. Never rebuilt.
    pub path_and_query: String,
    /// Request headers, copied verbatim. `Authorization` rides through here so
    /// Engram can refuse independently of the portal.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    /// Request body bytes, unmodified.
    pub body: Bytes,
}

/// One opaque response, ready to be written back without reshaping.
pub struct UpstreamResponse {
    /// Status as the container returned it.
    pub status: StatusCode,
    /// Headers to relay, minus hop-by-hop ones.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    /// Body bytes, unmodified.
    pub body: Bytes,
}

/// Forward a request byte for byte and return the response byte for byte.
///
/// Nothing is parsed, re-serialised, or renamed: the upstream body is the
/// contract on these routes. A refusal is returned only when the socket itself
/// could not be driven, i.e. the `502 container_unreachable` case.
///
/// # Errors
/// [`Refusal::ContainerUnreachable`] when the socket refuses or times out.
pub async fn forward(
    socket: &Path,
    req: UpstreamRequest,
    timeout: Duration,
) -> Result<UpstreamResponse, Refusal> {
    let UpstreamRequest {
        method,
        path_and_query,
        headers,
        body,
    } = req;
    let upstream = exchange(socket, method, &path_and_query, &headers, body, timeout)
        .await
        .map_err(|message| Refusal::ContainerUnreachable {
            socket: socket.display().to_string(),
            message,
            exit_code: None,
        })?;
    Ok(UpstreamResponse {
        status: upstream.status,
        headers: upstream.headers,
        body: upstream.body,
    })
}

/// The doc-shaped form: rebuild `/status` with the default timeout and no
/// per-instance bearer.
///
/// # Errors
/// [`Refusal::ContainerUnreachable`] when the socket refuses or the payload is
/// not JSON. A malformed payload is not an empty one.
pub async fn status_of(socket: &Path) -> Result<StatusView, Refusal> {
    status_of_with(socket, None, DEFAULT_TIMEOUT).await
}

/// Rebuild `/status` from the fields the portal publishes.
///
/// # Errors
/// [`Refusal::ContainerUnreachable`] when the socket refuses or the payload is
/// not JSON.
pub async fn status_of_with(
    socket: &Path,
    bearer: Option<&str>,
    timeout: Duration,
) -> Result<StatusView, Refusal> {
    let headers = bearer_headers(bearer)?;
    let upstream = exchange(socket, Method::GET, "/status", &headers, Bytes::new(), timeout)
        .await
        .map_err(|message| unreachable_refusal(socket, message))?;
    if !upstream.status.is_success() {
        return Err(unreachable_refusal(
            socket,
            format!("GET /status returned HTTP {}", upstream.status),
        ));
    }
    let payload = upstream.body_json().ok_or_else(|| {
        unreachable_refusal(socket, "GET /status did not return a JSON object")
    })?;
    // Engram's mirror wraps every payload in `{"ok":..,"data":..}`, so the
    // interesting fields are one level down. Unwrap at this boundary only and
    // keep `StatusView::from_payload` envelope-agnostic: a serve that answers
    // without an envelope still works because `unwrap_or` falls back to the
    // body it was given.
    let inner = payload.get("data").unwrap_or(&payload);
    Ok(StatusView::from_payload(inner))
}

/// The doc-shaped readiness gate: `POST /cli {"command":"stats"}`.
///
/// A 2xx response with `ok:true` is ready; anything else is not. This only
/// answers after storage is open and fails loudly if the indexes were never
/// built, which `/health` deliberately cannot tell you.
#[must_use]
pub async fn ready(socket: &Path) -> bool {
    ready_with(socket, None, DEFAULT_TIMEOUT).await
}

/// The readiness gate with an explicit timeout and per-instance bearer.
#[must_use]
pub async fn ready_with(socket: &Path, bearer: Option<&str>, timeout: Duration) -> bool {
    matches!(stats(socket, bearer, timeout).await, Ok(value) if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true))
}

/// The gate's own JSON answer, or the socket/protocol error as text.
///
/// # Errors
/// The connect, handshake, non-2xx or decode failure, as a one-line message.
pub async fn stats(
    socket: &Path,
    bearer: Option<&str>,
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let payload = serde_json::to_vec(&json!({"command": "stats"}))
        .map_err(|error| format!("encode cli stats: {error}"))?;
    let mut headers = vec![(CONTENT_TYPE, HeaderValue::from_static("application/json"))];
    if let Some(token) = bearer {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|error| format!("build instance bearer header: {error}"))?;
        headers.push((AUTHORIZATION, value));
    }
    let upstream = exchange(
        socket,
        Method::POST,
        "/cli",
        &headers,
        Bytes::from(payload),
        timeout,
    )
    .await?;
    if !upstream.status.is_success() {
        return Err(format!("POST /cli stats returned HTTP {}", upstream.status));
    }
    upstream
        .body_json()
        .ok_or_else(|| "POST /cli stats did not return a JSON object".to_owned())
}

/// Liveness only, for the rebuilt `/health`. `/health` is DB-free by design and
/// answers for a container that could not open its store, so it is never the
/// readiness gate.
///
/// # Errors
/// [`Refusal::ContainerUnreachable`] when the socket cannot be dialled.
pub async fn health(
    socket: &Path,
    bearer: Option<&str>,
    timeout: Duration,
) -> Result<HealthAnswer, Refusal> {
    let headers = bearer_headers(bearer)?;
    let upstream = exchange(socket, Method::GET, "/health", &headers, Bytes::new(), timeout)
        .await
        .map_err(|message| unreachable_refusal(socket, message))?;
    Ok(HealthAnswer {
        reachable: upstream.status.is_success(),
        status: upstream.status,
        body: upstream.body,
    })
}

/// The `/health` answer: reachability plus the container's own bytes.
pub struct HealthAnswer {
    /// Whether the socket answered a 2xx. `false` is a real answer, not an error.
    pub reachable: bool,
    /// The container's status.
    pub status: StatusCode,
    /// The container's body, unmodified.
    pub body: Bytes,
}

/// `Authorization: Bearer <token>`, or no headers at all when no token is set.
fn bearer_headers(
    bearer: Option<&str>,
) -> Result<Vec<(HeaderName, HeaderValue)>, Refusal> {
    let Some(token) = bearer.filter(|value| !value.is_empty()) else {
        return Ok(Vec::new());
    };
    let value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|error| {
        Refusal::Internal {
            message: format!("cannot build the instance bearer header: {error}"),
        }
    })?;
    Ok(vec![(AUTHORIZATION, value)])
}

/// Build a `502` naming the socket and the failure. The text never contains a
/// credential: only the socket path and hyper's own reason.
fn unreachable_refusal(socket: &Path, message: impl Into<String>) -> Refusal {
    Refusal::ContainerUnreachable {
        socket: socket.display().to_string(),
        message: message.into(),
        exit_code: None,
    }
}
