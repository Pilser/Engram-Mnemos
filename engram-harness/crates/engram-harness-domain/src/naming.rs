//! Naming and paths. There is exactly one container-name function in the workspace.

use std::path::{Path, PathBuf};

use crate::id::ExternalId;

/// Container-side data root. The host-side path lives in `InstanceSpec::data_dir`.
pub const CONTAINER_DATA_ROOT: &str = "/data/helix";
/// Container-side directory holding control sockets.
pub const CONTAINER_SOCKET_DIR: &str = "/run/engram";
/// The provider proxy socket, as the container sees it.
///
/// **One listener per harness, mounted identically into every container.** The
/// previous shape pointed each container at `/run/wrap/<id>.sock`, but only one
/// proxy process exists and it binds `<DATA_DIR>/provider.sock`, so every
/// container dialled a path nothing listened on and reported
/// `embedding: unreachable`.
///
/// Callers are told apart by the `X-Engram-Instance` header, which Engram sends
/// on every provider request, rather than by socket path.
pub const CONTAINER_PROVIDER_SOCKET: &str = "/run/wrap/provider.sock";

/// The one naming function. `eng-<id>`.
///
/// Create, restart and the CLI all call this function, so a second `format!` cannot
/// drift away from the name a container was actually created with.
#[must_use]
pub fn container_name(id: &ExternalId) -> String {
    format!("eng-{}", id.as_str())
}

/// The one folder function. `<data_dir>/<id>/`.
#[must_use]
pub fn data_root(data_dir: &Path, id: &ExternalId) -> PathBuf {
    data_dir.join(id.as_str())
}

/// Container-side control socket: `/run/engram/<id>.sock`.
#[must_use]
pub fn control_socket_path(id: &ExternalId) -> PathBuf {
    Path::new(CONTAINER_SOCKET_DIR).join(format!("{}.sock", id.as_str()))
}

/// Container-side provider socket. The same path in every container, because
/// one proxy serves them all; callers are told apart by `X-Engram-Instance`.
#[must_use]
pub fn provider_socket_path() -> PathBuf {
    PathBuf::from(CONTAINER_PROVIDER_SOCKET)
}
