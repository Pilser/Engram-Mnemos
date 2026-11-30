//! Unix-domain-socket listener: bind with stale-socket healing, an accept
//! loop that reuses the TCP router verbatim, and a shutdown unlink guard.

use std::{
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use mnemos_cli::Cli;
use mnemos_core::MnemosError;
use mnemos_mcp_protocol::ProtocolTools;
use tokio::net::UnixListener;

use crate::{
    artifact::{self, UnavailableSource},
    mcp_token_from_env,
    response::record_serve_error,
    serve::{build_services, serve_stream, TokioIo},
};

/// Removes the socket file when its owner is dropped, so graceful shutdown
/// leaves no stale path behind. SIGKILL leaves it behind — that is what the
/// stale-socket probe in [`bind_unix`] is for.
pub struct SocketGuard(PathBuf);

impl SocketGuard {
    /// Track `path` for removal on drop.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// The guarded socket path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Bind a Unix socket, healing a stale one and refusing a live one.
///
/// Probe order matters: an unrecognised connect error (e.g. `EACCES`) is
/// returned as-is, never "healed" by unlinking a socket another process owns.
///
/// `group` names a group to `chgrp` the socket to. A missing group, or one
/// the process cannot resolve, is returned as an error rather than silently
/// leaving the socket world-accessible.
///
/// # Errors
///
/// Returns [`MnemosError::Http`] on a directory-create, probe, bind or chmod
/// failure, or when a live daemon already owns the path.
pub fn bind_unix(
    path: &Path,
    mode: Option<u32>,
    group: Option<&str>,
) -> mnemos_core::Result<UnixListener> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|err| {
            MnemosError::Http(format!(
                "create socket dir {}: {err}",
                parent.display()
            ))
        })?;
    }
    if path.exists() {
        // A blocking probe is intentional: this function is sync, and a
        // Unix-socket connect is short enough not to block the runtime.
        match std::os::unix::net::UnixStream::connect(path) {
            Ok(_) => {
                return Err(MnemosError::Http(format!(
                    "socket in use: {}",
                    path.display()
                )));
            }
            Err(err)
                if matches!(err.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) =>
            {
                std::fs::remove_file(path).map_err(|remove_err| {
                    MnemosError::Http(format!(
                        "remove stale socket {}: {remove_err}",
                        path.display()
                    ))
                })?;
            }
            Err(err) => {
                return Err(MnemosError::Http(format!(
                    "cannot probe socket {}: {err}",
                    path.display()
                )));
            }
        }
    }
    let listener = UnixListener::bind(path).map_err(|err| {
        MnemosError::Http(format!("bind unix socket {}: {err}", path.display()))
    })?;
    if let Some(mode) = mode {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|err| {
            MnemosError::Http(format!("chmod socket {}: {err}", path.display()))
        })?;
    }
    if let Some(group) = group.map(str::trim).filter(|g| !g.is_empty()) {
        chgrp(path, group)?;
    }
    Ok(listener)
}

/// Serve all surfaces on a Unix domain socket.
///
/// Reuses [`serve_stream`] verbatim: same router, same services, same bearer
/// token, same `/cli` RPC and `/artifact/<id>` streaming.
///
/// # Errors
///
/// Returns [`MnemosError::Http`] when accepting connections fails.
pub async fn serve_on_unix(
    listener: UnixListener,
    protocol: ProtocolTools,
    cli: Arc<Cli>,
) -> mnemos_core::Result<()> {
    serve_on_unix_with_artifacts(listener, protocol, cli, Arc::new(UnavailableSource)).await
}

/// Same as [`serve_on_unix`] but injects the artifact metadata/byte source,
/// mirroring `serve_on_with_artifacts` on the TCP side.
///
/// # Errors
///
/// Returns [`MnemosError::Http`] when accepting connections fails.
pub async fn serve_on_unix_with_artifacts(
    listener: UnixListener,
    protocol: ProtocolTools,
    cli: Arc<Cli>,
    artifact_source: Arc<dyn artifact::ArtifactSource>,
) -> mnemos_core::Result<()> {
    eprintln!("mnemos-mcp-http listening on unix socket (all surfaces)");
    let token = mcp_token_from_env();
    if token.is_some() {
        eprintln!("mnemos-mcp-http auth: bearer token required for /mcp/* (MNEMOS_MCP_TOKEN set)");
    }
    let services = build_services(protocol, Arc::clone(&cli), artifact_source);
    loop {
        let (stream, _addr) = listener.accept().await.map_err(|err| {
            let failure = MnemosError::Http(format!("unix accept: {err}"));
            record_serve_error(&failure.to_string());
            failure
        })?;
        let services = services.clone();
        let token = token.clone();
        tokio::spawn(async move {
            serve_stream(TokioIo::new(stream), &services, token, "unix").await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_path(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "mnemos-wp13-{label}-{}-{nanos}.sock",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn fresh_bind_creates_socket_with_mode() {
        let path = test_path("fresh");
        let _guard = SocketGuard::new(&path);
        let _listener = bind_unix(&path, Some(0o660), None).expect("fresh bind");
        assert!(path.exists(), "socket file must exist after bind");
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o660);
    }

    #[tokio::test]
    async fn live_socket_is_refused_and_not_unlinked() {
        let path = test_path("live");
        let guard = SocketGuard::new(&path);
        let listener = bind_unix(&path, None, None).expect("first bind");
        let err = bind_unix(&path, None, None).expect_err("second bind must fail");
        assert!(
            err.to_string().contains("in use"),
            "unexpected error: {err}"
        );
        assert!(path.exists(), "live socket must not be unlinked");
        drop(listener);
        drop(guard);
    }

    #[tokio::test]
    async fn stale_socket_is_healed() {
        let path = test_path("stale");
        let _guard = SocketGuard::new(&path);
        // `std` leaves the socket file behind when the listener drops.
        let stale = std::os::unix::net::UnixListener::bind(&path).expect("stale bind");
        drop(stale);
        assert!(path.exists(), "stale socket file must remain");
        let listener = bind_unix(&path, None, None).expect("stale socket healed");
        assert!(path.exists());
        drop(listener);
    }

    #[tokio::test]
    async fn guard_drop_removes_socket() {
        let path = test_path("guard");
        let listener = bind_unix(&path, None, None).expect("bind");
        let guard = SocketGuard::new(&path);
        drop(listener);
        drop(guard);
        assert!(!path.exists(), "guard drop must remove the socket path");
    }

    #[tokio::test]
    async fn path_without_parent_binds_in_cwd() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let name = format!("mnemos-wp13-cwd-{}-{nanos}.sock", std::process::id());
        let path = PathBuf::from(&name);
        let guard = SocketGuard::new(&path);
        let listener = bind_unix(&path, None, None).expect("bind in cwd");
        assert!(path.exists(), "relative socket path must exist in cwd");
        drop(listener);
        drop(guard);
        assert!(!path.exists());
    }
}

/// `chgrp` the socket so a group can reach it without world permissions.
///
/// The group must already exist: resolving it here keeps a typo from silently
/// leaving the socket at the default mode.
fn chgrp(path: &Path, group: &str) -> mnemos_core::Result<()> {
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        MnemosError::Http(format!("socket path contains a NUL: {}", path.display()))
    })?;
    let c_group = std::ffi::CString::new(group).map_err(|_| {
        MnemosError::Http(format!("group name contains a NUL: {group:?}"))
    })?;
    // SAFETY: getgrnam is called with a valid NUL-terminated string and the
    // returned pointer is only read (gr_gid) while it is alive.
    let gid = unsafe {
        let entry = libc::getgrnam(c_group.as_ptr());
        if entry.is_null() {
            return Err(MnemosError::Http(format!(
                "unknown socket group {group:?}; create it or unset MNEMOS_UNIX_SOCKET_GROUP"
            )));
        }
        (*entry).gr_gid
    };
    // SAFETY: chown with -1 uid leaves the owner unchanged; c_path is valid.
    let rc = unsafe { libc::chown(c_path.as_ptr(), u32::MAX, gid) };
    if rc == 0 {
        Ok(())
    } else {
        Err(MnemosError::Http(format!(
            "chgrp socket {} to {group:?}: {}",
            path.display(),
            std::io::Error::last_os_error()
        )))
    }
}
