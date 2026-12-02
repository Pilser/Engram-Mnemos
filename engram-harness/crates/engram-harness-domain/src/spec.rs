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
/// Only non-secret values live here; provider keys are never carried into a
/// container. The model names are harness-owned because one image serves every
/// instance, and a container that leaves them empty posts an empty `model` field
/// to the provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalEnv {
    /// Value of `MNEMOS_UNIX_SOCKET_GROUP` inside the container.
    pub socket_group: String,
    /// `LLM_PROVIDER` — the chat provider kind.
    pub llm_provider: String,
    /// `LLM_MODEL` — the chat model. Empty makes every LLM call fail.
    pub llm_model: String,
    /// `EMBEDDING_PROVIDER`.
    pub embedding_provider: String,
    /// `EMBEDDING_MODEL`.
    pub embedding_model: String,
    /// `EMBEDDING_DIM` — must match the store's vector index.
    pub embedding_dim: u32,
    /// `MNEMOS_DECISION_MODEL`.
    pub decision_model: String,
}

impl Default for GlobalEnv {
    /// The values a container needs to be usable out of the box.
    ///
    /// A test that only cares about one field can use `..Default::default()`, and
    /// the defaults are the ones that actually work: an empty `llm_model` makes
    /// every LLM call fail with a misleading error three layers away.
    fn default() -> Self {
        Self {
            socket_group: "engram".to_owned(),
            llm_provider: "openai".to_owned(),
            llm_model: "gpt-4o-mini".to_owned(),
            embedding_provider: "openai".to_owned(),
            embedding_model: "text-embedding-3-small".to_owned(),
            embedding_dim: 1536,
            decision_model: String::new(),
        }
    }
}
