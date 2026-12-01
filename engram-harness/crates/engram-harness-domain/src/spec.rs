//! Stored descriptions of instances and harness-side render configuration.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::id::ExternalId;
use crate::state::InstanceState;

/// The full description of one instance, as stored and as spawned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceSpec {
    /// Validated external id; the single source of identity.
    pub id: ExternalId,
    /// Image reference used at create time.
    pub image: String,
    /// Host-side data directory; the container sees `/data/helix`.
    pub data_dir: PathBuf,
    /// Host-side control socket path used by the supervisor.
    pub control_socket: PathBuf,
    /// Host-side provider socket path used by the supervisor.
    pub provider_socket: PathBuf,
    /// Already-rendered INJECTED env, in contract order, as `KEY=VALUE`.
    ///
    /// `Vec<String>` to match [`crate::instance_env`]'s output exactly, so a spec
    /// cannot carry one shape and the renderer another.
    #[serde(default)]
    pub env: Vec<String>,
}

/// One registry row: the observed state of an instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceRow {
    /// Validated external id.
    pub id: ExternalId,
    /// Typed lifecycle state, serialised as snake_case.
    pub state: InstanceState,
    /// Name assigned by `container_name` at create time.
    pub docker_name: String,
    /// When the row was first created.
    pub created_at: DateTime<Utc>,
    /// Supervisor restart count.
    pub restarts: u32,
    /// Last failure message, if any.
    pub last_error: Option<String>,
    /// Last observed process exit code, if the process exited.
    pub exit_code: Option<i64>,
}

/// Harness-side settings that affect the rendered container env.
///
/// Only non-secret values live here; provider keys are never carried into a container.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalEnv {
    /// Value of `MNEMOS_UNIX_SOCKET_GROUP` inside the container.
    pub socket_group: String,
}
