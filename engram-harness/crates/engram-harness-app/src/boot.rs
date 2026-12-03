//! Boot order. This sequence **is** the contract.
//!
//! ```text
//! 1. load config, canonicalise data_dir, log the resolved absolute path
//! 2. bind portal TCP listener            (fail here and exit)
//! 3. bind provider socket                (refuse a live one, heal a stale one)
//! 4. open registry, migrate
//! 5. read runtime uid from the image (cached), or ENGRAM_HARNESS_RUNTIME_UID
//! 6. reconcile: list_owned vs registry rows (report orphans BOTH ways)
//! 7. spawn portal serve, proxy serve, liveness refresher, restart supervisor
//! 8. await a shutdown signal             (in `main`)
//! ```
//!
//! Steps 2 and 3 come before step 4 for one reason: a second harness must fail
//! **at the bind**, not after it has opened — and possibly migrated — the
//! registry. Two processes on one turso file is corruption, and corruption is
//! silent.
//!
//! Steps 5 and 6 are best-effort and log rather than refuse. A portal whose
//! daemon is unreachable must still start and answer `503 docker_unavailable`;
//! refusing to boot would turn "Docker is down" into "the control plane is
//! down", which is the failure mode the named refusals exist to avoid. The one
//! exception is step 5's image inspection, whose failure is already visible as a
//! per-create `503 image_missing`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use engram_harness_docker::{Docker, DockerConfig};
use engram_harness_portal::{
    serve, spawn_refresher, PortalConfig, PortalState, RealSupervisor,
};
use engram_harness_proxy::{bind, Proxy, ProxyError};
use engram_harness_store::{HarnessStore, StoreError};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::config::{ConfigError, HarnessConfig, DEFAULT_SOCKET_GROUP};
use crate::provider;
use crate::reconcile;
use crate::shutdown::{self, ShutdownError, ShutdownReport};
use crate::supervise;

/// Everything a running harness owns.
pub struct Runtime {
    state: Arc<PortalState>,
    provider_socket: SocketGuard,
    tasks: Vec<JoinHandle<()>>,
}

impl Runtime {
    /// The shared portal state, for a caller that needs to query the registry.
    #[must_use]
    pub fn state(&self) -> &Arc<PortalState> {
        &self.state
    }

    /// Stop serving, stop every owned container, unlink the provider socket, and
    /// drop the registry handle.
    ///
    /// The listener tasks are aborted **before** the containers are stopped: a
    /// create that arrived mid-shutdown would race the stop and leave a
    /// half-created instance behind.
    ///
    /// # Errors
    /// [`ShutdownError`] when a container or socket could not be dealt with. The
    /// report names what failed; the process still exits, because refusing to
    /// exit on `SIGTERM` means `SIGKILL` and a worse outcome.
    pub async fn stop(self) -> Result<ShutdownReport, ShutdownError> {
        let Runtime {
            state,
            provider_socket,
            tasks,
        } = self;

        for task in &tasks {
            task.abort();
        }
        for task in tasks {
            // An aborted task returns `Err(Cancelled)`; nothing to report.
            let _ = task.await;
        }

        let report = shutdown::shutdown(&state).await;

        // Dropped last, in this order: the socket file goes, then the one
        // registry connection. `SocketGuard`'s `Drop` is what makes a graceful
        // exit unlink and a hard kill leave a stale path for the next bind.
        drop(provider_socket);
        drop(state);

        report
    }
}

/// Named boot failures. Every variant is a condition that must stop the process:
/// these are the two binds and the registry, nothing else.
#[derive(Debug, Error)]
pub enum BootError {
    /// The configuration could not be loaded or resolved.
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// The portal listener could not bind. A second harness dies here.
    #[error("portal bind {addr} failed: {source}")]
    PortalBind {
        /// The address that was attempted.
        addr: std::net::SocketAddr,
        /// Why the bind failed.
        #[source]
        source: std::io::Error,
    },

    /// The provider socket is live, unprobeable, or could not be created.
    #[error(transparent)]
    ProviderSocket(#[from] ProxyError),

    /// The registry could not be opened or migrated.
    #[error(transparent)]
    Registry(#[from] StoreError),

    /// The Docker client could not be constructed. Not a daemon failure — that
    /// is discovered per call — but a malformed `ENGRAM_HARNESS_DOCKER_HOST`.
    #[error("docker client: {0}")]
    Docker(#[from] engram_harness_docker::DockerError),
}

/// Run the boot sequence and return the running harness.
///
/// # Errors
/// [`BootError`] from either bind or from opening the registry. Every other step
/// logs and continues, by design — see the module docs.
pub async fn boot(cfg: HarnessConfig) -> Result<Runtime, BootError> {
    // 1. The resolved absolute data dir goes to the log before anything else, so
    //    a restart that "lost" its data shows which tree it actually opened.
    cfg.log_resolved();

    // 2. Portal listener. A failure here exits before the registry is touched.
    let addr = cfg.bind_addr()?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| BootError::PortalBind { addr, source })?;
    eprintln!("engram-harness: portal listening on {addr}");

    // 3. Provider socket. `bind` refuses a live socket and heals a stale one.
    let proxy_cfg = provider::proxy_config(cfg.provider_socket.clone());
    let provider_listener = bind(&proxy_cfg)?;
    let provider_socket = SocketGuard::new(cfg.provider_socket.clone());
    eprintln!(
        "engram-harness: provider socket bound at {}",
        cfg.provider_socket.display()
    );
    let proxy = Proxy::new(proxy_cfg)?;

    // 4. Registry. One connection, shared through `PortalState`.
    let store = HarnessStore::open(&cfg.state_db).await?;
    eprintln!("engram-harness: registry opened at {}", cfg.state_db.display());

    // 5. Runtime uid. The adapter caches it, and an env override skips the
    //    inspection entirely.
    let docker_cfg = DockerConfig {
        host: cfg.docker_host.clone(),
        runtime_uid: cfg.runtime_override(),
        ..DockerConfig::default()
    };
    let docker = Arc::new(Docker::connect(&docker_cfg)?);
    log_runtime_uid(&docker, &cfg.image).await;

    // 6. Reconcile. Reports in both directions and never mutates anything.
    reconcile_step(&docker, &store).await;

    let mut portal_cfg = PortalConfig::new(
        cfg.data_dir.clone(),
        cfg.image.clone(),
        DEFAULT_SOCKET_GROUP,
    );
    // The spec must mount the *same* socket the proxy bound. Without this it
    // derived `<data_dir>/provider.sock`, which is a different file whenever the
    // two are configured separately — the proxy was listening, and every create
    // still failed with "start the proxy before creating instances".
    portal_cfg.provider_socket = cfg.provider_socket.clone();
    portal_cfg.bearer = cfg.token.clone();
    // The model set is harness-owned. Read it from this process's environment so
    // every container is told which models to call; leaving it empty makes Engram
    // post an empty `model` field and fail with a misleading provider error.
    portal_cfg.models = models_from_env();

    let state = Arc::new(PortalState::new(
        store,
        Arc::new(RealSupervisor::new(Arc::clone(&docker))),
        portal_cfg,
    ));

    // 7. Spawn the four loops. The registries below are the only writers.
    let tasks = vec![
        tokio::spawn(serve_portal(listener, Arc::clone(&state))),
        tokio::spawn(serve_proxy(proxy, provider_listener)),
        spawn_refresher(Arc::clone(&state)),
        supervise::spawn_supervisor(Arc::clone(&state)),
    ];

    eprintln!(
        "engram-harness: ready; image {} prefix {}",
        cfg.image, cfg.container_prefix
    );

    Ok(Runtime {
        state,
        provider_socket,
        tasks,
    })
}

/// The model set every container is told to use, read from this process.
///
/// `EMBEDDING_DIM` must match the vector index the store was built with, so it is
/// validated rather than defaulted silently: a mismatch makes Engram refuse to
/// start, and it is better to say so here than to debug it inside a container.
fn models_from_env() -> engram_harness_domain::GlobalEnv {
    use engram_harness_domain::GlobalEnv;

    let defaults = GlobalEnv::default();
    let embedding_dim = match env_value("EMBEDDING_DIM") {
        Some(raw) => match raw.parse::<u32>() {
            Ok(dim) if dim > 0 => dim,
            _ => {
                eprintln!(
                    "engram-harness: EMBEDDING_DIM={raw:?} is not a positive integer; using {}",
                    defaults.embedding_dim
                );
                defaults.embedding_dim
            }
        },
        None => defaults.embedding_dim,
    };
    let models = GlobalEnv {
        socket_group: env_value("MNEMOS_UNIX_SOCKET_GROUP")
            .unwrap_or_else(|| "engram".to_owned()),
        llm_provider: env_value("LLM_PROVIDER").unwrap_or(defaults.llm_provider),
        llm_model: env_value("LLM_MODEL").unwrap_or(defaults.llm_model),
        embedding_provider: env_value("EMBEDDING_PROVIDER")
            .unwrap_or(defaults.embedding_provider),
        embedding_model: env_value("EMBEDDING_MODEL").unwrap_or(defaults.embedding_model),
        embedding_dim,
        decision_model: env_value("MNEMOS_DECISION_MODEL").unwrap_or_default(),
    };
    if models.llm_model.is_empty() {
        eprintln!(
            "engram-harness: warning: LLM_MODEL is empty; every LLM call will post an \
             empty model name and fail"
        );
    }
    models
}

/// One env var, trimmed and treated as absent when empty.
fn env_value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Step 5: warm the adapter's runtime-uid cache and report the pair.
async fn log_runtime_uid(docker: &Docker, image: &str) {
    match docker.runtime_uid(image).await {
        Ok((uid, gid)) => eprintln!("engram-harness: runtime user {uid}:{gid}"),
        // Not fatal: `create` re-raises this as `503 image_missing`, which names
        // the tag to the caller. Booting without it lets an operator reach the
        // portal and see that refusal instead of a dead process.
        Err(error) => eprintln!("engram-harness: runtime user unknown ({error}); creates will refuse"),
    }
}

/// Step 6: read both sides and report the disagreements.
async fn reconcile_step(docker: &Docker, store: &HarnessStore) {
    let rows = match store.list().await {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("engram-harness: reconcile skipped, registry read failed: {error}");
            return;
        }
    };
    let containers = match docker.list_owned().await {
        Ok(containers) => containers,
        Err(error) => {
            eprintln!("engram-harness: reconcile skipped, docker list failed: {error}");
            return;
        }
    };
    reconcile::report(&reconcile::reconcile(&rows, &containers));
}

/// Serve the portal until accept fails. A dead listener is logged, not panicked.
async fn serve_portal(listener: TcpListener, state: Arc<PortalState>) {
    if let Err(error) = serve(listener, state).await {
        eprintln!("engram-harness: portal listener ended: {error}");
    }
}

/// Serve the provider socket until accept fails.
async fn serve_proxy(proxy: Proxy, listener: tokio::net::UnixListener) {
    if let Err(error) = proxy.serve(listener).await {
        eprintln!("engram-harness: provider listener ended: {error}");
    }
}

/// Owns the provider socket path and unlinks it on drop.
///
/// The point is the *absence* of a crash handler: on `SIGTERM` the process
/// unwinds through `Drop` and the path is gone; on `SIGKILL` nothing runs and the
/// stale file stays, which `proxy::bind` heals on the next start because nothing
/// accepts on it. That is the documented behaviour, not an oversight.
pub struct SocketGuard {
    path: PathBuf,
}

impl SocketGuard {
    /// Own `path`; it is removed when this value is dropped.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The path being guarded.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => eprintln!(
                "engram-harness: could not unlink {}: {error}",
                self.path.display()
            ),
        }
    }
}
