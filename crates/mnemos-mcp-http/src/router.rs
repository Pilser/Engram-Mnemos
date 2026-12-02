//! One request against the persistent daemon: auth → local routes
//! (`/health`, `/cli`, `/telemetry*`) → rmcp services → 404.

use std::{convert::Infallible, sync::Arc};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use mnemos_cli::Cli;
use mnemos_mcp_protocol::ProtocolTools;
use rmcp::transport::streamable_http_server::{
    StreamableHttpService, session::local::LocalSessionManager,
};
use tower::ServiceExt as _;

use crate::{
    artifact,
    artifact_meta,
    artifact_upload::{self, ArtifactAttacher, ARTIFACT_UPLOAD_PATH},
    auth::is_authorized,
    cli_rpc::handle_local,
    mirror::{handle_mirror, mirror_command},
    response::{json_response, not_found, unauthorized, HttpBody},
    telemetry::handle_telemetry,
    route_for_path, tools_catalog, ServiceKey, CLI_RPC_PATH, HEALTH_PATH, TOOLS_LIST_PATH,
};

/// One request against the persistent daemon: auth → local routes
/// (`/health`, `/cli`, `/telemetry*`) → rmcp services → 404.
pub(crate) async fn handle_request(
    protocol_service: StreamableHttpService<Arc<ProtocolTools>, LocalSessionManager>,
    tools_service: StreamableHttpService<mnemos_mcp_tools::MnemosMcpTools, LocalSessionManager>,
    cli_service: StreamableHttpService<mnemos_mcp_server::MnemosServer, LocalSessionManager>,
    artifact_source: Arc<dyn artifact::ArtifactSource>,
    rpc_cli: Arc<Cli>,
    token: Option<String>,
    peer: String,
    req: hyper::Request<hyper::body::Incoming>,
) -> Result<hyper::Response<HttpBody>, Infallible> {
    if !is_authorized(&req, token.as_deref()) {
        return Ok(unauthorized());
    }
    // Local daemon routes (/health, /cli) take precedence over rmcp
    // services; they hit the persistent Cli.
    let path = req.uri().path().to_string();
    let clean = path.split(['?', '#']).next().unwrap_or(&path);
    // Metadata aliases must be claimed before the download path parser:
    // `/artifact/<id>` treats any extra slash as a malformed id (400).
    if let Some(parsed) = artifact_meta::parse_meta_path(clean) {
        let id = match parsed {
            Ok(id) => id,
            Err(()) => return Ok(artifact_meta::bad_request()),
        };
        return Ok(artifact_meta::serve_meta(artifact_source.as_ref(), id, &req).await);
    }
    // Streaming raw-byte upload. Dispatched before the mirror so the octet
    // stream is never parsed as JSON or as a mirror verb.
    if clean == ARTIFACT_UPLOAD_PATH {
        return Ok(
            artifact_upload::handle_upload(artifact_source.as_ref(), rpc_cli.as_ref(), req).await,
        );
    }
    // Binary artifact delivery must precede the JSON mirror envelope.
    if let Some(parsed) = artifact::parse_artifact_path(clean) {
        let id = match parsed {
            Ok(id) => id,
            Err(()) => return Ok(artifact::bad_request()),
        };
        return Ok(artifact::serve_download(artifact_source.as_ref(), id, &req).await);
    }
    if clean == HEALTH_PATH || clean == CLI_RPC_PATH {
        let method = req.method().clone();
        if let Some(resp) = handle_local(&rpc_cli, &path, &method, req).await {
            return Ok(resp);
        }
        return Ok(not_found());
    }
    // Mirrored CLI HTTP API (one endpoint per command), in-process.
    if let Some(command) = mirror_command(clean) {
        let method = req.method().clone();
        return Ok(handle_mirror(&rpc_cli, command, &method, req, &peer).await);
    }
    if clean == TOOLS_LIST_PATH {
        if *req.method() != hyper::Method::GET {
            return Ok(hyper::Response::builder()
                .status(hyper::StatusCode::METHOD_NOT_ALLOWED)
                .body(Full::new(Bytes::from_static(b"method not allowed")).boxed())
                .expect("405 builds"));
        }
        return Ok(json_response(tools_catalog()));
    }
    if let Some(resp) = handle_telemetry(req.uri(), req.method()) {
        return Ok(resp);
    }
    match route_for_path(req.uri().path()) {
        Some(ServiceKey::Protocol) => match protocol_service.oneshot(req).await {
            Ok(response) => Ok(response),
            Err(never) => match never {},
        },
        Some(ServiceKey::Tools) => match tools_service.oneshot(req).await {
            Ok(response) => Ok(response),
            Err(never) => match never {},
        },
        Some(ServiceKey::Cli) => match cli_service.oneshot(req).await {
            Ok(response) => Ok(response),
            Err(never) => match never {},
        },
        None => Ok(not_found()),
    }
}
