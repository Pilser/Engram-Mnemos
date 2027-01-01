#![recursion_limit = "256"]
//! mnemos-mcp-http: HTTP host serving ALL rmcp streamable-HTTP services on
//! ONE port.
//!
//! | Path | Service |
//! |------|---------|
//! | `/mcp` | protocol tools ([`ProtocolTools`]: `recall`/`store`/`contradiction_check`/`consolidate`) |
//! | `/mcp/tools` | multi-tool ([`MnemosMcpTools`]: `mnemos_ingest`/`mnemos_recall`/`mnemos_reward`/`mnemos_consolidate`/`mnemos_stats`/`help`) |
//! | `/mcp/cli` | single-tool CLI ([`MnemosServer`]: `mnemos_cli`) |
//! | `POST /artifact` | streaming raw-byte upload (query metadata, no JSON body) |
//! | `GET /artifact/<id>` | streamed binary download (ETag, 410 Gone) |
//! | `GET /artifact/<id>/meta`, `/info` | JSON metadata (aliases) |
//!
//! Wiring (grep-verified against `rmcp-3.2.0`
//! `src/transport/streamable_http_server/tower.rs`): [`StreamableHttpService`]
//! is built with `StreamableHttpService::new(service_factory, session_manager,
//! config)` where the factory is `Fn() -> Result<S, std::io::Error>`, and the
//! resulting service implements `tower-service`'s `Service<http::Request<B>>`.
//! Routing is a plain `hyper` (`server` + `http1` features only, no axum)
//! `service_fn` that matches the request path manually and forwards with
//! `tower::ServiceExt::oneshot`; anything else is a 404.
//!
//! Env: `MNEMOS_MCP_PORT` (default `4545`), `MNEMOS_MCP_HOST` (default
//! `127.0.0.1`), `MNEMOS_MCP_TOKEN` (optional bearer token for all `/mcp/*`).
//! Use [`serve`] to bind `HOST:PORT` and serve forever.
//!
//! [`MnemosServer`]: mnemos_mcp_server::MnemosServer
//! [`ProtocolTools`]: mnemos_mcp_protocol::ProtocolTools
//! [`StreamableHttpService`]: rmcp::transport::streamable_http_server::StreamableHttpService

mod artifact;
mod artifact_args;
mod artifact_meta;
mod artifact_upload;
mod auth;
mod body_limit;
mod file_body;
mod client;
mod cli_args;
mod cli_pages;
mod cli_rpc;
mod mirror;
mod request;
mod response;
mod router;
mod serve;
mod status;
mod telemetry;
mod unix;

// `artifact.rs` resolves this alias through `super::HttpBody`.
pub(crate) use response::HttpBody;

pub use artifact::{ArtifactLookup, ArtifactSource, DownloadMeta, UnavailableSource};
pub use auth::is_authorized;
pub use client::post_json_over_unix;
pub use mirror::mirror_command;
pub use serve::{bind_listener, serve, serve_on, serve_on_with_artifacts};
pub use unix::{bind_unix, serve_on_unix, serve_on_unix_with_artifacts, SocketGuard};

/// Default port when `MNEMOS_MCP_PORT` is unset or unparsable.
pub const DEFAULT_MCP_PORT: u16 = 4545;

/// Default bind host when `MNEMOS_MCP_HOST` is unset or blank.
pub const DEFAULT_MCP_HOST: &str = "127.0.0.1";

/// Path serving the protocol tools ([`ProtocolTools`]).
///
/// [`ProtocolTools`]: mnemos_mcp_protocol::ProtocolTools
pub const PROTOCOL_PATH: &str = "/mcp";

/// Path serving the multi-tool MCP server ([`MnemosMcpTools`]).
///
/// [`MnemosMcpTools`]: mnemos_mcp_tools::MnemosMcpTools
pub const TOOLS_PATH: &str = "/mcp/tools";

/// Path serving the single-tool CLI ([`MnemosServer`]).
///
/// [`MnemosServer`]: mnemos_mcp_server::MnemosServer
pub const CLI_PATH: &str = "/mcp/cli";

/// Path for direct CLI RPC (`POST {"command": ...}`) against the running
/// daemon. Lets shell/`curl`/agents hit the persistent `Cli` without
/// spawning a new process per command.
pub const CLI_RPC_PATH: &str = "/cli";

/// Liveness probe for thin clients (`GET` → `{"status":"ok"}`).
pub const HEALTH_PATH: &str = "/health";

/// Tool catalog for humans and agents (`GET` → every MCP tool on every
/// surface with its endpoint). No DB access, no auth bypass (same bearer
/// rule as everything else).
pub const TOOLS_LIST_PATH: &str = "/tools";

/// Which rmcp service a request path routes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKey {
    /// [`PROTOCOL_PATH`] → [`ProtocolTools`].
    ///
    /// [`ProtocolTools`]: mnemos_mcp_protocol::ProtocolTools
    Protocol,
    /// [`TOOLS_PATH`] → [`MnemosMcpTools`].
    ///
    /// [`MnemosMcpTools`]: mnemos_mcp_tools::MnemosMcpTools
    Tools,
    /// [`CLI_PATH`] → [`MnemosServer`].
    ///
    /// [`MnemosServer`]: mnemos_mcp_server::MnemosServer
    Cli,
}

/// Extract the service key from a request path (query strings and fragments
/// stripped). Returns `None` for unknown paths (the caller answers 404).
#[must_use]
pub fn route_for_path(path: &str) -> Option<ServiceKey> {
    let clean = path.split(['?', '#']).next().unwrap_or(path);
    match clean {
        PROTOCOL_PATH => Some(ServiceKey::Protocol),
        TOOLS_PATH => Some(ServiceKey::Tools),
        CLI_PATH => Some(ServiceKey::Cli),
        _ => None,
    }
}

/// Parse a port value with fallback to [`DEFAULT_MCP_PORT`].
#[must_use]
pub fn parse_port(raw: Option<&str>) -> u16 {
    raw.and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(DEFAULT_MCP_PORT)
}

/// Parse a host value with fallback to [`DEFAULT_MCP_HOST`].
#[must_use]
pub fn parse_host(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_MCP_HOST)
        .to_string()
}

/// Port from `MNEMOS_MCP_PORT` (default `4545`).
#[must_use]
pub fn mcp_port_from_env() -> u16 {
    parse_port(std::env::var("MNEMOS_MCP_PORT").ok().as_deref())
}

/// Static catalog of every tool on every surface (for `GET /tools`).
#[must_use]
pub fn tools_catalog() -> serde_json::Value {
    // Built from the same const as `mirror_command`, so the advertised HTTP
    // routes cannot drift from the ones the router actually accepts.
    let mirror_tools: Vec<serde_json::Value> = crate::mirror::MIRROR_COMMANDS
        .iter()
        .map(|(path, command)| {
            serde_json::json!({"name": command, "path": path, "params": "see GET /help"})
        })
        .collect();
    serde_json::json!([
        {"endpoint": "/mcp", "transport": "mcp-streamable-http", "tools": [
            {"name": "recall", "params": "query*, limit?=5, type?=auto, since?=all"},
            {"name": "store", "params": "content*, importance?=auto, type?=auto"},
            {"name": "contradiction_check", "params": "claim*"},
            {"name": "consolidate", "params": "aggressive?=false"}
        ]},
        {"endpoint": "/mcp/tools", "transport": "mcp-streamable-http", "tools": [
            {"name": "engram_ingest", "params": "text*, prev_id?, seq_pos? (sequential TemporalSequence)"},
            {"name": "engram_recall", "params": "query*, limit?=10, follow_seq?, seq_depth?, seq_dir? (sequential walk)"},
            {"name": "engram_reward", "params": "attributions?, score*, recall_id?"},
            {"name": "engram_consolidate", "params": "none"},
            {"name": "engram_stats", "params": "none"},
            {"name": "engram_status", "params": "none"},
            {"name": "engram_attach", "params": "description*, path?, bytes?, link_url?, link_path?, title?, domain?, kind?, tags?, attach_engram?, supersedes?, caption?"},
            {"name": "engram_find", "params": "query?|sha256?, limit?=5, domain?, kind?, tag?, cross_domain?, embedding? (never embedded locally)"},
            {"name": "help", "params": "tool?"}
        ]},
        {"endpoint": "/mcp/cli", "transport": "mcp-streamable-http", "tools": [
            {"name": "engram_cli", "params": "command*, text?, query?, limit?, prev_id?, seq_pos?, follow_seq?, seq_depth?, seq_dir?, attributions?, score?, recall_id?, args? (commands: help, ingest, recall, reward, consolidate, stats, status, feed, document, link, unlink, links, update, forget, domain, attach, find)"}
        ]},
        {"endpoint": "/<command>", "transport": "http-mirror", "tools": mirror_tools},
        {"endpoint": "/artifact", "transport": "http-binary", "tools": [
            {"name": "artifact_upload", "params": "POST raw application/octet-stream; query: description*, title?, domain?, kind?, tag?*, attach_engram?*"}
        ]},
        {"endpoint": "/artifact/<id>", "transport": "http-binary", "tools": [
            {"name": "artifact_download", "params": "GET; raw bytes with ETag"},
            {"name": "artifact_meta", "params": "GET /artifact/<id>/meta|info; JSON metadata"}
        ]}
    ])
}

/// Bind host from `MNEMOS_MCP_HOST` (default `127.0.0.1`).
#[must_use]
pub fn mcp_host_from_env() -> String {
    parse_host(std::env::var("MNEMOS_MCP_HOST").ok().as_deref())
}

/// Bearer token from `MNEMOS_MCP_TOKEN` (default: open access).
///
/// Empty / unset → `None` (no auth). Set → `Some(token)` required as
/// `Authorization: Bearer <token>` on every `/mcp/*` and `/telemetry*` request.
#[must_use]
pub fn mcp_token_from_env() -> Option<String> {
    std::env::var("MNEMOS_MCP_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_all_service_paths() {
        assert_eq!(route_for_path("/mcp"), Some(ServiceKey::Protocol));
        assert_eq!(route_for_path("/mcp/tools"), Some(ServiceKey::Tools));
        assert_eq!(route_for_path("/mcp/cli"), Some(ServiceKey::Cli));
    }

    #[test]
    fn route_strips_query_and_fragment() {
        assert_eq!(route_for_path("/mcp?x=1"), Some(ServiceKey::Protocol));
        assert_eq!(route_for_path("/mcp/tools?v=2"), Some(ServiceKey::Tools));
        assert_eq!(route_for_path("/mcp/cli#frag"), Some(ServiceKey::Cli));
    }

    #[test]
    fn route_rejects_unknown_paths() {
        for path in [
            "",
            "/",
            "/mcp/",
            "/mcp/tools/",
            "/mcp/cli/",
            "/mcp/other",
            "/other",
            "/MCP",
        ] {
            assert_eq!(route_for_path(path), None, "path `{path}` must 404");
        }
    }

    #[test]
    fn tools_catalog_matches_mirror_commands_in_both_directions() {
        let catalog = tools_catalog();
        let entries = catalog.as_array().expect("catalog is an array");
        let mirror = entries
            .iter()
            .find(|entry| entry["transport"].as_str() == Some("http-mirror"))
            .expect("catalog must advertise the HTTP mirror");
        let advertised: Vec<&str> = mirror["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        let declared: Vec<&str> = crate::mirror::MIRROR_COMMANDS
            .iter()
            .map(|(_, command)| *command)
            .collect();
        for command in &declared {
            assert!(
                advertised.contains(command),
                "mirror command {command} must be in /tools"
            );
        }
        for name in &advertised {
            assert!(
                declared.contains(name),
                "catalog entry {name} must be a real mirror route"
            );
        }
        // Every declared path maps back to its command, including the
        // two-segment artifact routes, and is advertised with that path.
        for (path, command) in crate::mirror::MIRROR_COMMANDS {
            assert_eq!(mirror_command(path), Some(*command), "path {path}");
            let tool = mirror["tools"]
                .as_array()
                .expect("tools array")
                .iter()
                .find(|tool| tool["name"].as_str() == Some(*command))
                .expect("advertised tool");
            assert_eq!(tool["path"].as_str(), Some(*path));
        }
    }

    #[test]
    fn port_parsing_defaults_and_trims() {
        assert_eq!(parse_port(None), DEFAULT_MCP_PORT);
        assert_eq!(parse_port(Some("")), DEFAULT_MCP_PORT);
        assert_eq!(parse_port(Some("not-a-port")), DEFAULT_MCP_PORT);
        assert_eq!(parse_port(Some("99999")), DEFAULT_MCP_PORT);
        assert_eq!(parse_port(Some("4545")), 4545);
        assert_eq!(parse_port(Some(" 8080 ")), 8080);
    }

    #[test]
    fn host_parsing_defaults_on_blank() {
        assert_eq!(parse_host(None), DEFAULT_MCP_HOST);
        assert_eq!(parse_host(Some("")), DEFAULT_MCP_HOST);
        assert_eq!(parse_host(Some("   ")), DEFAULT_MCP_HOST);
        assert_eq!(parse_host(Some("0.0.0.0")), "0.0.0.0");
    }

    /// Manual smoke test: `serve` binds a real port and runs forever, and
    /// needs a live `ProtocolTools` + `Cli` (pipelines + storage), so there
    /// is nothing to construct here. Run explicitly via
    /// `cargo test -p mnemos-mcp-http -- --ignored` with a binary harness.
    #[ignore = "binds a real port and serves forever; requires live backends"]
    #[tokio::test]
    async fn serve_http_smoke() {
        // Intentionally empty: `serve` never returns while healthy, so this
        // documents the manual harness rather than executing it in CI.
    }
}
