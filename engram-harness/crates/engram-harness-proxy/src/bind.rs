//! Binding the provider socket: refuse a live one, heal a stale one.
//!
//! The order is the contract. Probing before binding is what stops a second
//! proxy from unlinking a running one's socket and silently taking its traffic;
//! only a *stale* file — one nothing accepts connections on — is removed. An
//! `EACCES` means the path exists and this user cannot tell, so it is an error,
//! never an unlink.

use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;

use tokio::net::{UnixListener, UnixStream};

use crate::config::ProxyConfig;
use crate::error::{ProxyError, Result};

/// Bind the provider socket, applying owner-only permissions after the bind.
///
/// # Errors
/// [`ProxyError::SocketInUse`] for a live socket, [`ProxyError::CannotProbe`]
/// for a probe failure that is not staleness, [`ProxyError::Io`] for a failed
/// mkdir, bind, chmod or stale unlink.
pub fn bind(cfg: &ProxyConfig) -> Result<UnixListener> {
    let path = cfg.socket.as_path();

    // 1. Parent directory. The data root may not exist on a first boot.
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|source| ProxyError::io("create provider socket dir", parent, source))?;
        }
    }

    // 2. Anything already at the path is either a live proxy, a leftover, or
    //    something that is not ours to touch.
    if std::fs::symlink_metadata(path).is_ok() {
        heal_stale(path)?;
    }

    // 3. Bind.
    let listener = UnixListener::bind(path)
        .map_err(|source| ProxyError::io("bind provider socket", path, source))?;

    // 4. Owner only. A group-writable provider socket spends the deployment's
    //    budget: every process in the group would reach the provider key.
    chmod(path, cfg.mode)?;

    Ok(listener)
}

/// Post-bind permission change, with the mode in the error so a refusal names
/// the exact value that failed.
///
/// # Errors
/// [`ProxyError::Io`] if `chmod` fails.
pub fn chmod(path: &Path, mode: u32) -> Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|source| ProxyError::io("chmod provider socket", path, source))
}

/// Probe an existing path and remove it only when it is provably stale.
///
/// The type check comes first because on Linux `connect()` to a regular file
/// reports `ECONNREFUSED`, exactly like a dead socket — and unlinking a regular
/// file at a socket path would destroy whatever an operator left there.
fn heal_stale(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|source| ProxyError::io("stat provider socket", path, source))?;
    if !metadata.file_type().is_socket() {
        return Err(ProxyError::CannotProbe {
            path: path.to_path_buf(),
            reason: "path exists and is not a unix socket".to_owned(),
        });
    }
    match probe(path) {
        Probe::Live => Err(ProxyError::SocketInUse {
            path: path.to_path_buf(),
        }),
        Probe::Stale => std::fs::remove_file(path)
            .map_err(|source| ProxyError::io("remove stale provider socket", path, source)),
        Probe::Unknown(reason) => Err(ProxyError::CannotProbe {
            path: path.to_path_buf(),
            reason,
        }),
    }
}

/// The three outcomes of a connect probe. `Unknown` is the one that must not be
/// folded into `Stale` — that fold is how a socket this user cannot reach gets
/// deleted by whoever happens to have write permission on the directory.
#[derive(Debug, PartialEq, Eq)]
enum Probe {
    /// A connection was accepted.
    Live,
    /// Nothing is listening: safe to unlink.
    Stale,
    /// The probe itself failed for another reason.
    Unknown(String),
}

/// Connect once and classify the outcome. The std probe is used rather than a
/// tokio one because `bind` is a synchronous startup path, and a blocking
/// connect to a local socket either returns or fails immediately.
fn probe(path: &Path) -> Probe {
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_stream) => Probe::Live,
        Err(error) => classify(&error),
    }
}

/// Map a probe failure onto the three outcomes.
///
/// Only `ECONNREFUSED` and `ENOENT` mean stale. `EACCES`/`EPERM` mean the path
/// exists and this user cannot learn what is behind it — refusing is the only
/// safe answer, because the alternative deletes a socket someone else is using.
/// `EISDIR`/`ENOTSOCK`/`ELOOP` are not sockets at all and are equally not ours
/// to unlink.
fn classify(error: &std::io::Error) -> Probe {
    match error.kind() {
        // Nothing listening on an existing socket file.
        ErrorKind::ConnectionRefused => Probe::Stale,
        // The path vanished between `exists` and `connect`.
        ErrorKind::NotFound => Probe::Stale,
        _ => Probe::Unknown(error.to_string()),
    }
}

/// Async liveness probe used by tests and by a supervisor that wants to know
/// whether a proxy is already serving, without spending a provider call.
#[must_use]
pub fn is_live(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// Connect to a bound provider socket, for tests and for the supervisor's
/// probe. Kept here so the tokio runtime is used where one exists.
///
/// # Errors
/// [`ProxyError::Io`] if the connect fails.
pub async fn connect(path: &Path) -> Result<UnixStream> {
    UnixStream::connect(path)
        .await
        .map_err(|source| ProxyError::io("connect provider socket", path, source))
}

#[cfg(test)]
mod tests;
