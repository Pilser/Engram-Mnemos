//! The router. Six routes, one opaque catch-all.
//!
//! ```text
//! POST   /instances                 create
//! GET    /instances                 list + liveness
//! GET    /instances/<id>            registry row + liveness
//! DELETE /instances/<id>            stop + remove (purge optional, confirmed)
//! POST   /instances/<id>/restart    supervised restart
//! GET    /instances/<id>/status     rebuilt
//! GET    /instances/<id>/stats      readiness gate
//! ANY    /instances/<id>/<...>      verbatim pass-through
//! ```
//!
//! Anything that is not a portal route is a named `404`. The portal never
//! proxies a path it has no instance for, so an unknown id is a `404` long
//! before a socket is dialled.

use std::collections::HashSet;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{Method, Request, Response, StatusCode};
use serde::{Deserialize, Serialize};

use crate::auth::is_authorized;
use crate::create::{create, CreateRequest, CreateResponse};
use crate::delete::{delete, DeleteOptions, DeleteResponse};
use crate::lifecycle_routes::{restart, show, RestartResponse};
use crate::liveness::{cached_ids, liveness_of, Liveness};
use crate::passthrough::{forward, stats, status_of_with, UpstreamRequest, UpstreamResponse};
use crate::refusal::Refusal;
use crate::respond::Body;
use crate::state::PortalState;
use crate::status_view::StatusView;

/// Cap on a request body. A create body is one id; a megabyte is generous and
/// stops an unbounded read.
const MAX_BODY: usize = 1024 * 1024;

/// One entry of `GET /instances`.
///
/// `up` is `false` for anything the readiness gate did not answer, and `error`
/// then says why. There is no field that can imply health without evidence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstanceSummary {
    /// Validated external id.
    pub id: String,
    /// Registry lifecycle state.
    pub state: String,
    /// Whether the readiness gate answered.
    pub up: bool,
    /// Engram's aggregate, or `null` when not observed.
    pub degraded: Option<bool>,
    /// Age of the observation in milliseconds, or `null` if never probed.
    pub status_age_ms: Option<u64>,
    /// Why `up` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<Liveness> for InstanceSummary {
    fn from(liveness: Liveness) -> Self {
        Self {
            id: liveness.id,
            state: liveness.state,
            up: liveness.up,
            degraded: liveness.degraded,
            status_age_ms: liveness.status_age_ms,
            error: liveness.error,
        }
    }
}

/// One instance's registry row plus liveness, for `GET /instances/<id>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstanceDetail {
    /// Validated external id.
    pub id: String,
    /// Registry lifecycle state.
    pub state: engram_harness_domain::InstanceState,
    /// Container name from the one naming function.
    pub docker_name: String,
    /// RFC3339 creation stamp.
    pub created_at: String,
    /// Supervisor restart count.
    pub restarts: u32,
    /// Last observed exit code.
    pub exit_code: Option<i64>,
    /// Last failure text.
    pub last_error: Option<String>,
    /// Cached liveness.
    pub liveness: Liveness,
    /// Host data root. Always inside the configured data dir.
    pub data_root: String,
}

/// The rebuilt body of `GET /instances/<id>/stats`.
///
/// The route *is* the readiness gate (`POST /cli {"command":"stats"}`); the
/// verdict is a boolean and the container's own payload rides along unchanged
/// under `data`, so nothing depends on a key shape.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatsView {
    /// The instance the gate was run against.
    pub id: String,
    /// True only when the gate answered 2xx with `ok:true`.
    pub ready: bool,
    /// The gate's own `ok`, passed through.
    pub ok: Option<bool>,
    /// The gate's payload, as received. `null` when it did not answer.
    pub data: Option<serde_json::Value>,
    /// Why `ready` is false.
    pub error: Option<String>,
}

/// Route one request. Every branch returns a response; none panics.
pub async fn route(state: &PortalState, req: Request<hyper::body::Incoming>) -> Response<Body> {
    match dispatch(state, req).await {
        Ok(response) => response,
        Err(refusal) => crate::respond::refusal(&refusal),
    }
}

async fn dispatch(
    state: &PortalState,
    req: Request<hyper::body::Incoming>,
) -> Result<Response<Body>, Refusal> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    // Auth first: an unauthenticated caller must not learn which ids exist.
    if !is_authorized(&req, state.cfg.bearer.as_deref()) {
        return Err(Refusal::Unauthorized);
    }

    let segments: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();

    match segments.as_slice() {
        ["instances"] => {
            if method == Method::POST {
                create_route(state, req).await
            } else if method == Method::GET || method == Method::HEAD {
                list_route(state).await
            } else {
                Err(method_not_allowed(&method, &path))
            }
        }
        ["instances", id] => {
            if method == Method::GET || method == Method::HEAD {
                detail_route(state, id).await
            } else if method == Method::DELETE {
                delete_route(state, id, req).await
            } else {
                Err(method_not_allowed(&method, &path))
            }
        }
        ["instances", id, "restart"] => {
            if method != Method::POST {
                return Err(method_not_allowed(&method, &path));
            }
            restart_route(state, id).await
        }
        ["instances", id, "status"] => {
            if method != Method::GET && method != Method::HEAD {
                return Err(method_not_allowed(&method, &path));
            }
            status_route(state, id).await
        }
        ["instances", id, "stats"] => {
            if method != Method::GET && method != Method::POST {
                return Err(method_not_allowed(&method, &path));
            }
            stats_route(state, id).await
        }
        ["instances", id, "health"] => {
            if method != Method::GET && method != Method::HEAD {
                return Err(method_not_allowed(&method, &path));
            }
            health_route(state, id).await
        }
        ["instances", id, rest @ ..] if !rest.is_empty() => {
            // Strip `/instances/<id>` before forwarding. Engram must receive
            // `/cli`, not `/instances/<id>/cli` — passing the full path makes it
            // 404 from its own router while the socket is perfectly healthy.
            let stripped = format!("/{}", rest.join("/"));
            opaque_route(state, id, req, &stripped).await
        }
        _ => Err(Refusal::RouteNotFound { path }),
    }
}

fn method_not_allowed(method: &Method, path: &str) -> Refusal {
    Refusal::MethodNotAllowed {
        method: method.to_string(),
        path: path.to_owned(),
    }
}

async fn create_route(
    state: &PortalState,
    req: Request<hyper::body::Incoming>,
) -> Result<Response<Body>, Refusal> {
    let body = read_body(req).await?;
    let request: CreateRequest = serde_json::from_slice(&body)
        .map_err(|error| Refusal::invalid_request(format!("create body: {error}")))?;
    let response: CreateResponse = create(state, request).await?;
    crate::respond::json_of(StatusCode::CREATED, &response)
}

async fn list_route(state: &PortalState) -> Result<Response<Body>, Refusal> {
    let rows = state.store.list().await.map_err(|error| {
        eprintln!("engram-harness-portal: registry list: {error}");
        Refusal::Internal {
            message: "the registry could not be read".to_owned(),
        }
    })?;

    // Only rows are published. A stale cache entry for a deleted instance can
    // never appear in the list, and every row without an observation reads
    // `up: false` because `liveness_of` falls back to the row itself.
    let published: Vec<InstanceSummary> = rows
        .iter()
        .map(|row| InstanceSummary::from(liveness_of(&state.cache, row)))
        .collect();

    // Defence in depth: an orphaned cache entry is dropped and logged, never
    // published as an instance the registry does not have.
    let known: HashSet<&str> = published.iter().map(|entry| entry.id.as_str()).collect();
    for stale in cached_ids(&state.cache) {
        if !known.contains(stale.as_str()) {
            eprintln!("engram-harness-portal: cached liveness for unknown instance {stale}");
        }
    }

    crate::respond::json_of(StatusCode::OK, &published)
}

async fn detail_route(state: &PortalState, id: &str) -> Result<Response<Body>, Refusal> {
    let detail = show(state, id).await?;
    crate::respond::json_of(StatusCode::OK, &detail)
}

async fn delete_route(
    state: &PortalState,
    id: &str,
    req: Request<hyper::body::Incoming>,
) -> Result<Response<Body>, Refusal> {
    // The documented wire form is a JSON body (`{"purge":true,"confirm":"<id>"}`),
    // and the pre-doc form is query params (`?purge=true&confirm=<id>`). Accept
    // both; when a body is present it wins over the query.
    let mut options = DeleteOptions::from_query(req.uri().query())?;
    let body = read_body(req).await?;
    if !body.is_empty() {
        let from_body: DeleteOptions = serde_json::from_slice(&body)
            .map_err(|error| Refusal::invalid_request(format!("delete body: {error}")))?;
        if from_body.purge || from_body.confirm.is_some() {
            options = from_body;
        }
    }
    let response: DeleteResponse = delete(state, id, options).await?;
    crate::respond::json_of(StatusCode::OK, &response)
}

async fn restart_route(state: &PortalState, id: &str) -> Result<Response<Body>, Refusal> {
    let response: RestartResponse = restart(state, id).await?;
    crate::respond::json_of(StatusCode::OK, &response)
}

async fn status_route(state: &PortalState, id: &str) -> Result<Response<Body>, Refusal> {
    let id = crate::delete::parse_id(id)?;
    ensure_known(state, &id).await?;
    let socket = state.cfg.control_socket(&id);
    let view: StatusView = status_of_with(&socket, None, state.cfg.status_timeout).await?;
    crate::respond::json_of(StatusCode::OK, &view)
}

async fn stats_route(state: &PortalState, id: &str) -> Result<Response<Body>, Refusal> {
    let id = crate::delete::parse_id(id)?;
    ensure_known(state, &id).await?;
    let socket = state.cfg.control_socket(&id);
    let view: StatsView = match stats(&socket, None, state.cfg.status_timeout).await {
        Ok(value) => StatsView {
            id: id.as_str().to_owned(),
            ready: value.get("ok").and_then(serde_json::Value::as_bool) == Some(true),
            ok: value.get("ok").and_then(serde_json::Value::as_bool),
            data: value.get("data").cloned(),
            error: None,
        },
        Err(message) => StatsView {
            id: id.as_str().to_owned(),
            ready: false,
            ok: None,
            data: None,
            error: Some(message),
        },
    };
    crate::respond::json_of(StatusCode::OK, &view)
}

/// Liveness only, as the contract's third extract-and-rebuild route.
///
/// `/health` is DB-free by design, so this answers for a container that could
/// not open its store. It is deliberately **not** the readiness gate.
async fn health_route(state: &PortalState, id: &str) -> Result<Response<Body>, Refusal> {
    let id = crate::delete::parse_id(id)?;
    ensure_known(state, &id).await?;
    let answer = crate::passthrough::health(
        &state.cfg.control_socket(&id),
        None,
        state.cfg.status_timeout,
    )
    .await?;
    let view = serde_json::json!({
        "live": answer.reachable,
        "status": answer.status.as_u16(),
    });
    crate::respond::json_of(StatusCode::OK, &view)
}

/// Opaque relay. The body *is* the contract, so nothing is parsed or rebuilt.
async fn opaque_route(
    state: &PortalState,
    id: &str,
    req: Request<hyper::body::Incoming>,
    path: &str,
) -> Result<Response<Body>, Refusal> {
    let id = crate::delete::parse_id(id)?;
    ensure_known(state, &id).await?;

    let (parts, body) = req.into_parts();
    let body = body
        .collect()
        .await
        .map_err(|error| Refusal::invalid_request(format!("request body: {error}")))?
        .to_bytes();
    // `Authorization` is copied here like every other end-to-end header; the
    // portal neither strips nor replaces it, so Engram can refuse on its own.
    let headers: Vec<_> = parts
        .headers
        .iter()
        .filter(|(name, _)| !is_hop_by_hop(name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let path_and_query = match parts.uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    let request = UpstreamRequest {
        method: parts.method,
        path_and_query,
        headers,
        body,
    };
    let upstream: UpstreamResponse = forward(
        &state.cfg.control_socket(&id),
        request,
        // A forwarded command, not a liveness probe: ingest calls three
        // providers and takes seconds. The probe budget here reported running
        // commands as `container_unreachable`.
        state.cfg.command_timeout,
    )
    .await?;
    Ok(crate::respond::verbatim(
        upstream.status,
        &upstream.headers,
        upstream.body,
    ))
}

/// Refuse an unknown id with `404 instance_not_found`, before any socket dial.
async fn ensure_known(
    state: &PortalState,
    id: &engram_harness_domain::ExternalId,
) -> Result<(), Refusal> {
    match state.store.get(id).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(Refusal::InstanceNotFound {
            id: id.as_str().to_owned(),
        }),
        Err(error) => {
            eprintln!("engram-harness-portal: registry read {}: {error}", id.as_str());
            Err(Refusal::Internal {
                message: "the registry could not be read".to_owned(),
            })
        }
    }
}

/// Read a request body with the portal's cap.
async fn read_body(req: Request<hyper::body::Incoming>) -> Result<Bytes, Refusal> {
    let body = req
        .into_body()
        .collect()
        .await
        .map_err(|error| Refusal::invalid_request(format!("request body: {error}")))?
        .to_bytes();
    if body.len() > MAX_BODY {
        return Err(Refusal::invalid_request("request body is too large"));
    }
    Ok(body)
}

/// The header names a relay must drop. `content-length` is recomputed from the
/// body the portal actually writes, and `host` belongs to the target.
fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    )
}
