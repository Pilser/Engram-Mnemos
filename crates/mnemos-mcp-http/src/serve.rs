//! Listener setup, service bundle, and the per-connection serving loop.

use std::{
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use mnemos_cli::Cli;
use mnemos_mcp_protocol::ProtocolTools;
use mnemos_mcp_server::MnemosServer;
use rmcp::transport::streamable_http_server::{
    StreamableHttpService, session::local::LocalSessionManager,
};

use crate::{
    artifact::{self, UnavailableSource},
    response::record_serve_error,
    router::handle_request,
    mcp_host_from_env, mcp_port_from_env, mcp_token_from_env, CLI_PATH, CLI_RPC_PATH, HEALTH_PATH,
    PROTOCOL_PATH, TOOLS_LIST_PATH, TOOLS_PATH,
};

/// Compact learning-state summary read from the local reranker model file, so
/// the shell `status` (which forwards here) still shows learning progress.
pub(crate) fn learning_summary() -> serde_json::Value {
    let path = std::env::var("MNEMOS_RERANKER_MODEL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/reranker.json".to_string());
    let model = std::fs::read_to_string(&path)
        .ok()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok());
    let (state, reward_events) = match &model {
        Some(m) => (
            "local",
            m.get("reward_events")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        ),
        None => ("seed", 0),
    };
    let min_pairs = std::env::var("MNEMOS_RERANKER_MIN_PAIRS")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(500.0);
    let max_alpha = std::env::var("MNEMOS_RERANKER_MAX_ALPHA")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| (0.0..=1.0).contains(v))
        .unwrap_or(0.5);
    let raw = std::env::var("MNEMOS_RERANKER_ALPHA").ok();
    let mode = raw
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto");
    let alpha = if mode.eq_ignore_ascii_case("auto") {
        ((reward_events as f64) / min_pairs).clamp(0.0, 1.0) * max_alpha
    } else {
        mode.parse::<f64>()
            .ok()
            .filter(|v| (0.0..=1.0).contains(v))
            .unwrap_or(0.0)
    };
    serde_json::json!({
        "model": state,
        "reward_events": reward_events,
        "alpha": (alpha * 1000.0).round() / 1000.0,
        "alpha_mode": mode,
        "state": if alpha <= 0.0 { "shadow" } else { "active" },
    })
}

/// Minimal Tokio ↔ hyper IO adapter (avoids a `hyper-util` dependency).
pub(crate) struct TokioIo<T>(T);

impl<T> TokioIo<T> {
    pub(crate) fn new(inner: T) -> Self {
        Self(inner)
    }
}

impl<T: tokio::io::AsyncRead + Unpin> hyper::rt::Read for TokioIo<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<std::io::Result<()>> {
        // Mirrors `hyper-util`'s `TokioIo`: fill the cursor, then advance it
        // by the number of bytes read.
        let filled = unsafe {
            let mut read_buf = tokio::io::ReadBuf::uninit(buf.as_mut());
            match tokio::io::AsyncRead::poll_read(
                Pin::new(&mut self.get_mut().0),
                cx,
                &mut read_buf,
            ) {
                Poll::Ready(Ok(())) => read_buf.filled().len(),
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        };
        unsafe {
            buf.advance(filled);
        }
        Poll::Ready(Ok(()))
    }
}

impl<T: tokio::io::AsyncWrite + Unpin> hyper::rt::Write for TokioIo<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(Pin::new(&mut self.get_mut().0), cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(Pin::new(&mut self.get_mut().0), cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        tokio::io::AsyncWrite::poll_shutdown(Pin::new(&mut self.get_mut().0), cx)
    }
}

/// Serve ALL surfaces on one port: rmcp MCP (`/mcp`, `/mcp/tools`,
/// `/mcp/cli`), telemetry (`/telemetry*`), daemon CLI RPC (`POST /cli`)
/// and liveness (`GET /health`).
///
/// `HOST`/`PORT` come from `MNEMOS_MCP_HOST` / `MNEMOS_MCP_PORT`. The
/// `protocol` tools answer on `/mcp`; the single-tool CLI (built fresh per
/// connection from `cli`) answers on `/mcp/cli`. Runs until the listener
/// fails; per-connection failures are logged to stderr.
///
/// Each factory closure returns a fresh instance per connection: a cloned
/// `Arc<ProtocolTools>` on the protocol side (`Arc<T: ServerHandler>`
/// implements `ServerHandler` in rmcp, so no `Clone` bound on
/// [`ProtocolTools`] itself is needed) and `MnemosServer::new` on shared
/// `Arc<Cli>` clones on the CLI side.
///
/// [`ProtocolTools`]: mnemos_mcp_protocol::ProtocolTools
///
/// # Errors
///
/// Returns [`mnemos_core::MnemosError::Http`] if a bind address is invalid,
/// a listener fails to bind, or accepting connections fails. Failures are
/// also recorded via telemetry (`mnemos-mcp-http` / `serve`).
/// Bind the HTTP listener from `MNEMOS_MCP_HOST`/`MNEMOS_MCP_PORT`.
///
/// Call this **before** opening storage: the daemon's embedded DB invalidates
/// any older handle when a second process opens the same path, so a failed
/// start (e.g. port already in use) must fail *here*, not after it has already
/// broken a running daemon.
///
/// # Errors
///
/// Returns [`mnemos_core::MnemosError::Http`] on an invalid address or bind
/// failure (also recorded via telemetry).
pub async fn bind_listener() -> mnemos_core::Result<tokio::net::TcpListener> {
    let host = mcp_host_from_env();
    let port = mcp_port_from_env();
    let addr: SocketAddr = format!("{host}:{port}").parse().map_err(|err| {
        let failure =
            mnemos_core::MnemosError::Http(format!("invalid bind addr {host}:{port}: {err}"));
        record_serve_error(&failure.to_string());
        failure
    })?;
    tokio::net::TcpListener::bind(addr).await.map_err(|err| {
        let failure = mnemos_core::MnemosError::Http(format!("bind {addr}: {err}"));
        record_serve_error(&failure.to_string());
        failure
    })
}

/// Serve all surfaces on an already-bound listener (see [`bind_listener`]).
///
/// # Errors
///
/// Returns [`mnemos_core::MnemosError::Http`] when accepting connections fails.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    protocol: ProtocolTools,
    cli: Arc<Cli>,
) -> mnemos_core::Result<()> {
    serve_on_with_artifacts(listener, protocol, cli, Arc::new(UnavailableSource)).await
}

/// Same as [`serve_on`] but injects the artifact metadata/byte source used
/// by `GET /artifact/<id>`. The default source answers 404 for every id.
///
/// # Errors
///
/// Returns [`mnemos_core::MnemosError::Http`] when accepting connections fails.
pub async fn serve_on_with_artifacts(
    listener: tokio::net::TcpListener,
    protocol: ProtocolTools,
    cli: Arc<Cli>,
    artifact_source: Arc<dyn artifact::ArtifactSource>,
) -> mnemos_core::Result<()> {
    let addr = listener
        .local_addr()
        .map_or_else(|_| "?".to_string(), |a| a.to_string());
    eprintln!("mnemos-mcp-http listening on http://{addr}{PROTOCOL_PATH} (protocol tools)");
    eprintln!("mnemos-mcp-http listening on http://{addr}{TOOLS_PATH} (multi-tool)");
    eprintln!("mnemos-mcp-http listening on http://{addr}{CLI_PATH} (cli single-tool)");
    eprintln!("mnemos-mcp-http listening on http://{addr}{CLI_RPC_PATH} (daemon CLI RPC) + {HEALTH_PATH}");
    eprintln!("mnemos-mcp-http catalog at http://{addr}{TOOLS_LIST_PATH}");
    let token = mcp_token_from_env();
    if token.is_some() {
        eprintln!("mnemos-mcp-http auth: bearer token required for /mcp/* (MNEMOS_MCP_TOKEN set)");
    }
    let services = build_services(protocol, Arc::clone(&cli), artifact_source);

    loop {
        let (stream, peer) = listener.accept().await.map_err(|err| {
            let failure = mnemos_core::MnemosError::Http(format!("accept: {err}"));
            record_serve_error(&failure.to_string());
            failure
        })?;
        let services = services.clone();
        let token = token.clone();
        tokio::spawn(async move {
            serve_stream(TokioIo::new(stream), &services, token, &peer.to_string()).await;
        });
    }
}

/// Bind and serve in one call (convenience; prefer [`bind_listener`] +
/// [`serve_on`] so the bind happens before storage is opened).
///
/// # Errors
///
/// See [`bind_listener`] and [`serve_on`].
pub async fn serve(protocol: ProtocolTools, cli: Arc<Cli>) -> mnemos_core::Result<()> {
    let listener = bind_listener().await?;
    serve_on(listener, protocol, cli).await
}

/// Cloneable bundle of the three rmcp services plus the daemon `Cli`.
#[derive(Clone)]
pub(crate) struct Services {
    protocol_service: StreamableHttpService<Arc<ProtocolTools>, LocalSessionManager>,
    tools_service:
        StreamableHttpService<mnemos_mcp_tools::MnemosMcpTools, LocalSessionManager>,
    cli_service: StreamableHttpService<MnemosServer, LocalSessionManager>,
    /// Injected by the daemon once an artifact registry is available.
    artifact_source: Arc<dyn artifact::ArtifactSource>,
    rpc_cli: Arc<Cli>,
}

/// Build one instance of each service (factories clone per connection).
pub(crate) fn build_services(
    protocol: ProtocolTools,
    cli: Arc<Cli>,
    artifact_source: Arc<dyn artifact::ArtifactSource>,
) -> Services {
    let protocol = Arc::new(protocol);
    let protocol_service = StreamableHttpService::new(
        {
            let protocol = Arc::clone(&protocol);
            move || Ok(Arc::clone(&protocol))
        },
        Arc::new(LocalSessionManager::default()),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default(),
    );
    let tools_service = StreamableHttpService::new(
        {
            let cli = Arc::clone(&cli);
            move || Ok(mnemos_mcp_tools::MnemosMcpTools::new(Arc::clone(&cli)))
        },
        Arc::new(LocalSessionManager::default()),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default(),
    );
    let cli_service = StreamableHttpService::new(
        {
            let cli = Arc::clone(&cli);
            move || Ok(MnemosServer::new(Arc::clone(&cli)))
        },
        Arc::new(LocalSessionManager::default()),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default(),
    );
    Services {
        protocol_service,
        tools_service,
        cli_service,
        artifact_source,
        rpc_cli: cli,
    }
}

/// Serve one accepted connection through the router.
pub(crate) async fn serve_stream<S>(
    io: TokioIo<S>,
    services: &Services,
    token: Option<String>,
    peer: &str,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let protocol_service = services.protocol_service.clone();
    let tools_service = services.tools_service.clone();
    let cli_service = services.cli_service.clone();
    let artifact_source = Arc::clone(&services.artifact_source);
    let rpc_cli = Arc::clone(&services.rpc_cli);
    let peer_label = peer.to_string();
    let peer_for_closure = peer_label.clone();
    let router = hyper::service::service_fn(
        move |req: hyper::Request<hyper::body::Incoming>| {
            let protocol_service = protocol_service.clone();
            let tools_service = tools_service.clone();
            let cli_service = cli_service.clone();
            let artifact_source = Arc::clone(&artifact_source);
            let rpc_cli = Arc::clone(&rpc_cli);
            let token = token.clone();
            let peer = peer_for_closure.clone();
            handle_request(
                protocol_service,
                tools_service,
                cli_service,
                artifact_source,
                rpc_cli,
                token,
                peer,
                req,
            )
        },
    );
    if let Err(err) = hyper::server::conn::http1::Builder::new()
        .serve_connection(io, router)
        .await
    {
        eprintln!("mnemos-mcp-http connection from {peer_label} failed: {err}");
    }
}
