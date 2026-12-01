//! Naming and paths. There is exactly one container-name function in the workspace.

use std::path::{Path, PathBuf};

use crate::id::ExternalId;

/// Container-side data root. The host-side path lives in `InstanceSpec::data_dir`.
pub const CONTAINER_DATA_ROOT: &str = "/data/helix";
/// Container-side directory holding control sockets.
pub const CONTAINER_SOCKET_DIR: &str = "/run/engram";
/// Container-side directory holding provider-proxy sockets.
pub const CONTAINER_PROVIDER_DIR: &str = "/run/wrap";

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

/// Container-side provider socket: `/run/wrap/<id>.sock`.
#[must_use]
pub fn provider_socket_path(id: &ExternalId) -> PathBuf {
    Path::new(CONTAINER_PROVIDER_DIR).join(format!("{}.sock", id.as_str()))
}
