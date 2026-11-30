//! Listener selection and startup wiring for the persistent daemon.
//!
//! Every listener is bound before storage is opened: opening the embedded DB
//! invalidates older handles on the same path, so a failed start must fail at
//! bind time instead of breaking a live daemon.

use std::{path::Path, sync::Arc};

use mnemos_cli::Cli;
use mnemos_core::{MnemosConfig, MnemosError, Result};
use mnemos_storage::Storage;

use crate::artifact_source::DaemonArtifactSource;
use crate::boot::build_protocol_tools;
use mnemos_artifacts::{ArtifactDownloads, Cas};

/// Listeners held open between binding and serving.
pub(crate) struct Listeners {
    pub(crate) tcp: Option<tokio::net::TcpListener>,
    pub(crate) unix: Option<(tokio::net::UnixListener, mnemos_mcp_http::SocketGuard)>,
}

/// Bind all configured listeners before any storage handle is opened.
///
/// # Errors
///
/// Returns an error when both transports are disabled, TCP binds fail, or a
/// Unix socket is live/stale-unhealable.
pub(crate) async fn bind_listeners(config: &MnemosConfig) -> Result<Listeners> {
    let tcp_enabled = config.transport.tcp_enabled;
    let socket = config.transport.unix_socket.trim();
    if !tcp_enabled && socket.is_empty() {
        return Err(MnemosError::Config(
            "no listener enabled: set MNEMOS_TCP_ENABLED=1 or MNEMOS_UNIX_SOCKET=<path>"
                .to_string(),
        ));
    }
    let tcp = if tcp_enabled {
        Some(mnemos_mcp_http::bind_listener().await?)
    } else {
        None
    };
    let unix = if socket.is_empty() {
        None
    } else {
        let path = Path::new(socket);
        let mode = mnemos_core::parse_octal_mode(&config.transport.unix_socket_mode);
        let group = config.transport.unix_socket_group.trim();
        let group = if group.is_empty() { None } else { Some(group) };
        let listener = mnemos_mcp_http::bind_unix(path, mode, group)?;
        Some((listener, mnemos_mcp_http::SocketGuard::new(path)))
    };
    Ok(Listeners { tcp, unix })
}

/// Serve on every bound listener; the Unix socket path is unlinked when its
/// serve loop ends (including when the other transport stops first).
///
/// # Errors
///
/// Returns an error if protocol tools cannot be assembled or either serve
/// loop fails.
pub(crate) async fn serve_listeners(
    listeners: Listeners,
    cli: Arc<Cli>,
    config: &MnemosConfig,
    storage: Storage,
) -> Result<()> {
    let Listeners { tcp, unix } = listeners;
    // Both listeners share one resolver: graph metadata from `storage` and
    // bytes from the configured CAS root. Without this the daemon installs
    // `UnavailableSource` and every `/artifact/<id>` is a 404.
    let downloads = Arc::new(ArtifactDownloads::new(
        storage.clone(),
        Cas::new(config.artifacts.effective_dir(&config.storage)),
        config.artifacts.clone(),
    ));
    let artifact_source: Arc<dyn mnemos_mcp_http::ArtifactSource> =
        Arc::new(DaemonArtifactSource::new(downloads));
    match (tcp, unix) {
        (Some(tcp), None) => {
            let protocol = build_protocol_tools(&cli, config, storage)
                .await
                .map_err(MnemosError::Config)?;
            mnemos_mcp_http::serve_on_with_artifacts(
                tcp,
                protocol,
                cli,
                Arc::clone(&artifact_source),
            )
            .await
        }
        (None, Some((unix, _guard))) => {
            let protocol = build_protocol_tools(&cli, config, storage)
                .await
                .map_err(MnemosError::Config)?;
            mnemos_mcp_http::serve_on_unix_with_artifacts(
                unix,
                protocol,
                cli,
                Arc::clone(&artifact_source),
            )
            .await
        }
        (Some(tcp), Some((unix, _guard))) => {
            // ProtocolTools is not Clone: build one per transport from the
            // same Cli and cloned storage handles.
            let tcp_protocol = build_protocol_tools(&cli, config, storage.clone())
                .await
                .map_err(MnemosError::Config)?;
            let unix_protocol = build_protocol_tools(&cli, config, storage)
                .await
                .map_err(MnemosError::Config)?;
            let tcp_cli = Arc::clone(&cli);
            let tcp_source = Arc::clone(&artifact_source);
            tokio::select! {
                result = mnemos_mcp_http::serve_on_with_artifacts(tcp, tcp_protocol, tcp_cli, tcp_source) => result,
                result = mnemos_mcp_http::serve_on_unix_with_artifacts(unix, unix_protocol, cli, artifact_source) => result,
            }
        }
        (None, None) => Err(MnemosError::Config(
            "no listener enabled: set MNEMOS_TCP_ENABLED=1 or MNEMOS_UNIX_SOCKET=<path>"
                .to_string(),
        )),
    }
}

/// `/status` view of transport configuration and socket liveness.
pub(crate) fn transport_status(config: &MnemosConfig) -> serde_json::Value {
    let tcp = serde_json::json!({
        "enabled": config.transport.tcp_enabled,
        "bound": format!(
            "{}:{}",
            mnemos_mcp_http::mcp_host_from_env(),
            mnemos_mcp_http::mcp_port_from_env()
        ),
    });
    let socket = config.transport.unix_socket.trim();
    let live = !socket.is_empty() && std::os::unix::net::UnixStream::connect(socket).is_ok();
    let unix = serde_json::json!({
        "enabled": !socket.is_empty(),
        "path": socket,
        "mode": config.transport.unix_socket_mode.trim(),
        "live": live,
    });
    serde_json::json!({
        "tcp": tcp,
        "unix": unix,
        "instance_id": config.transport.instance_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disabled_config() -> MnemosConfig {
        let mut config = MnemosConfig::from_env().expect("config loads from env");
        config.transport.tcp_enabled = false;
        config.transport.unix_socket.clear();
        config
    }

    #[tokio::test]
    async fn both_disabled_names_env_vars() {
        // `Listeners` is not Debug, so `expect_err` cannot be used here.
        let message = match bind_listeners(&disabled_config()).await {
            Ok(_) => panic!("no listeners must refuse startup"),
            Err(err) => err.to_string(),
        };
        assert!(message.contains("MNEMOS_TCP_ENABLED"), "{message}");
        assert!(message.contains("MNEMOS_UNIX_SOCKET"), "{message}");
    }

    #[test]
    fn status_reports_both_transports() {
        let value = transport_status(&disabled_config());
        assert_eq!(value["unix"]["enabled"], false);
        assert_eq!(value["unix"]["live"], false);
        assert!(value["tcp"].get("bound").is_some());
        assert!(value["instance_id"].as_str().is_some_and(|s| !s.is_empty()));
    }
}
