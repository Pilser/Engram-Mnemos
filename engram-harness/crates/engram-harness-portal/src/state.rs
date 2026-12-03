//! Portal state: the registry handle, the supervisor seam, and the settings the
//! routes need. One `Arc<PortalState>` is shared by every connection.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use engram_harness_domain::{
    data_root, instance_env, ExternalId, GlobalEnv, InstanceSpec,
};
use engram_harness_store::HarnessStore;

use crate::liveness::LivenessCache;
use crate::supervisor::Supervisor;

/// Default create budget: how long the readiness gate may take before a
/// `Timeout` refusal is recorded.
pub const DEFAULT_CREATE_BUDGET: Duration = Duration::from_secs(120);
/// Default background liveness interval. A UI polling ten instances must not
/// become ten probes per second per user.
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Per-probe cap, so one hung socket cannot stall the refresh loop.
pub const DEFAULT_STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// Budget for a forwarded command. Ingest with three provider calls takes
/// seconds; the decision timeout alone is 8s by default, so this must exceed it.
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);

/// Harness-side settings the portal needs. Canonicalisation of `data_dir` is
/// the caller's job (WP-H06): a relative path re-resolved from a different CWD
/// creates a fresh tree and looks exactly like total data loss.
#[derive(Clone, Debug)]
pub struct PortalConfig {
    /// Absolute host directory holding one subdirectory per instance.
    pub data_dir: PathBuf,
    /// The one image reference for every instance.
    pub image: String,
    /// The provider-proxy socket the harness binds and mounts into every
    /// container. Carried explicitly: deriving it as `<data_dir>/provider.sock`
    /// silently disagreed with `ENGRAM_HARNESS_PROVIDER_SOCKET`, so the spec
    /// pointed at a path nothing listened on and every create failed with
    /// "start the proxy before creating instances" while the proxy was running.
    pub provider_socket: PathBuf,
    /// Value of `MNEMOS_UNIX_SOCKET_GROUP` inside a container.
    pub socket_group: String,
    /// Portal bearer token. `None` or empty means loopback trust only.
    pub bearer: Option<String>,
    /// Bounded wait for the readiness gate during create.
    pub create_budget: Duration,
    /// Interval of the background liveness refresh.
    pub refresh_interval: Duration,
    /// Per-probe socket timeout. This is a **liveness** budget: `/status`,
    /// `/stats` and `/health` must answer fast or be reported unreachable.
    pub status_timeout: Duration,
    /// Budget for a forwarded command (`/ingest`, `/recall`, `/reward`, …).
    ///
    /// Deliberately separate from `status_timeout`: an ingest calls the
    /// embedding, LLM and decision providers in sequence and legitimately takes
    /// seconds, so reusing the 5s probe budget made roughly a third of a
    /// ten-container fan-out fail with `container_unreachable` for a command that
    /// was still running.
    pub command_timeout: Duration,
    /// Model set injected into every container. The harness owns these: an empty
    /// `llm_model` makes every LLM call post an empty `model` field and fail.
    pub models: engram_harness_domain::GlobalEnv,
}

impl PortalConfig {
    /// Settings with the contract's defaults for every timing field.
    #[must_use]
    pub fn new(data_dir: PathBuf, image: impl Into<String>, socket_group: impl Into<String>) -> Self {
        Self {
            provider_socket: data_dir.join("provider.sock"),
            data_dir,
            image: image.into(),
            socket_group: socket_group.into(),
            bearer: None,
            create_budget: DEFAULT_CREATE_BUDGET,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            status_timeout: DEFAULT_STATUS_TIMEOUT,
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            models: engram_harness_domain::GlobalEnv::default(),
        }
    }

    /// Host data root for one instance: `<data_dir>/<id>/`, bind-mounted at
    /// `/data/helix`.
    #[must_use]
    pub fn data_root(&self, id: &ExternalId) -> PathBuf {
        data_root(&self.data_dir, id)
    }

    /// Host-side control socket, whose parent is bind-mounted at `/run/engram`.
    ///
    /// Kept a sibling of the per-instance data root so the socket files never
    /// enter the mount the container owns.
    #[must_use]
    pub fn control_socket(&self, id: &ExternalId) -> PathBuf {
        self.data_dir
            .join("sockets")
            .join(format!("{}.sock", id.as_str()))
    }

    /// Host-side provider-proxy socket. **One for the whole harness**, because
    /// one proxy process serves every instance; each container mounts this file
    /// at `/run/wrap/provider.sock` and identifies itself with
    /// `X-Engram-Instance`. An earlier shape was per-instance, which pointed
    /// containers at a socket nothing ever bound.
    #[must_use]
    pub fn provider_socket(&self, _id: &ExternalId) -> PathBuf {
        self.provider_socket.clone()
    }

    /// Whether `path` is inside the configured data dir, so it may be published.
    #[must_use]
    pub fn owns(&self, path: &Path) -> bool {
        path == self.data_dir || path.starts_with(&self.data_dir)
    }
}

/// Everything a route needs. Cheap to share; every field is `Send + Sync`.
pub struct PortalState {
    /// The one registry handle. Clones share the one connection.
    pub store: HarnessStore,
    /// The supervisor seam: the real Docker adapter, or a fake in tests.
    pub docker: Arc<dyn Supervisor>,
    /// Harness-side settings.
    pub cfg: PortalConfig,
    /// Last known liveness, refreshed by a background loop.
    pub cache: LivenessCache,
}

impl PortalState {
    /// Assemble the state. The cache starts empty and is filled by
    /// [`crate::refresh_once`] / [`crate::spawn_refresher`].
    #[must_use]
    pub fn new(store: HarnessStore, docker: Arc<dyn Supervisor>, cfg: PortalConfig) -> Self {
        Self {
            store,
            docker,
            cfg,
            cache: LivenessCache::new(),
        }
    }

    /// The full create spec for one id, with INJECTED env already rendered.
    ///
    /// Every path and name comes from `engram-harness-domain`; nothing here
    /// re-derives a container name.
    #[must_use]
    pub fn spec(&self, id: &ExternalId) -> InstanceSpec {
        let placeholder = InstanceSpec {
            id: id.clone(),
            image: self.cfg.image.clone(),
            data_dir: self.cfg.data_root(id),
            control_socket: self.cfg.control_socket(id),
            provider_socket: self.cfg.provider_socket(id),
            env: Vec::new(),
        };
        // Render from the placeholder, then store the result: the renderer only
        // reads the id and paths, never the env it is about to produce.
        let env = self.env(&placeholder);
        InstanceSpec { env, ..placeholder }
    }

    /// Render the INJECTED env table for a spec. Never carries a provider key.
    #[must_use]
    pub fn env(&self, spec: &InstanceSpec) -> Vec<String> {
        instance_env(
            spec,
            &GlobalEnv {
                socket_group: self.cfg.socket_group.clone(),
                ..self.cfg.models.clone()
            },
        )
    }

    /// The per-instance control bearer (`MNEMOS_MCP_TOKEN`), generated by the
    /// harness and stored in the registry. Never returned by any route.
    #[must_use]
    pub fn new_token(&self) -> String {
        uuid::Uuid::new_v4().simple().to_string()
    }
}
