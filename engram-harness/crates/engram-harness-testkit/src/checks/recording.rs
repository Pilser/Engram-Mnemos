//! The in-process fixtures: a recording supervisor, a temp-backed registry, and
//! the one deliberately-broken listener used by `--break i-7`.
//!
//! The recording supervisor exists for one assertion: *Docker was never called*.
//! It answers every lifecycle call without a daemon and keeps the arrival order,
//! so a check can prove a refusal happened **before** any container work. It is
//! never used where a real daemon is the thing under test — checks 4, 5 and 9
//! drive the real daemon and never see this type.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engram_harness_docker::{Created, DockerError, Inspected, Ready};
use engram_harness_domain::{container_name, InstanceSpec};
use engram_harness_portal::{BoxFuture, PortalConfig, PortalState, Supervisor};
use engram_harness_store::HarnessStore;

use crate::support::TempDir;

/// One recorded lifecycle call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// `create(id, env_len)`.
    Create(String),
    /// `wait_ready_for(name)`.
    WaitReady(String),
    /// `restart(name)`.
    Restart(String),
    /// `stop(name)`.
    Stop(String),
    /// `remove(name)`.
    Remove(String),
}

/// A supervisor that records every call and touches no daemon.
pub struct RecordingSupervisor {
    calls: Mutex<Vec<Call>>,
}

impl RecordingSupervisor {
    /// An empty recorder.
    #[must_use]
    pub fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Every call, in arrival order.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.calls
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// How many `create` calls arrived. Zero is the `I-1`/`I-3` proof.
    #[must_use]
    pub fn create_count(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| matches!(call, Call::Create(_)))
            .count()
    }

    fn record(&self, call: Call) {
        if let Ok(mut guard) = self.calls.lock() {
            guard.push(call);
        }
    }
}

impl Default for RecordingSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Supervisor for RecordingSupervisor {
    fn create<'a>(
        &'a self,
        spec: &'a InstanceSpec,
        _env: &'a [String],
    ) -> BoxFuture<'a, Result<Created, DockerError>> {
        Box::pin(async move {
            self.record(Call::Create(spec.id.as_str().to_owned()));
            Ok(Created {
                name: container_name(&spec.id),
                id: format!("rec-{}", spec.id.as_str()),
            })
        })
    }

    fn wait_ready_for<'a>(
        &'a self,
        name: &'a str,
        _socket: &'a Path,
        _budget: Duration,
    ) -> BoxFuture<'a, Result<Ready, DockerError>> {
        Box::pin(async move {
            self.record(Call::WaitReady(name.to_owned()));
            Ok(Ready::Ready)
        })
    }

    fn restart<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            self.record(Call::Restart(name.to_owned()));
            Ok(())
        })
    }

    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            self.record(Call::Stop(name.to_owned()));
            Ok(())
        })
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move {
            self.record(Call::Remove(name.to_owned()));
            Ok(())
        })
    }

    fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Inspected, DockerError>> {
        Box::pin(async move {
            Err(DockerError::NotFound {
                name: name.to_owned(),
            })
        })
    }
}

/// A portal state with a real registry in `dir` and the given supervisor.
///
/// The timings are short on purpose: a check must never spend the default 120s
/// create budget waiting for a socket that will never answer.
///
/// # Errors
/// The registry open error text.
pub async fn state(
    dir: &TempDir,
    docker: Arc<dyn Supervisor>,
    image: &str,
) -> Result<PortalState, String> {
    let store = HarnessStore::open(&dir.join("registry.db"))
        .await
        .map_err(|error| format!("open registry: {error}"))?;
    Ok(PortalState::new(store, docker, config(dir, image)))
}

/// The portal settings the in-process checks use.
#[must_use]
pub fn config(dir: &TempDir, image: &str) -> PortalConfig {
    let mut config = PortalConfig::new(dir.path().to_path_buf(), image, "engram");
    config.create_budget = Duration::from_millis(300);
    config.status_timeout = Duration::from_millis(200);
    config.refresh_interval = Duration::from_millis(50);
    config
}

/// Seed one instance row and drive it to `running`.
///
/// # Errors
/// The store error text.
pub async fn seed_running(state: &PortalState, id: &engram_harness_domain::ExternalId) -> Result<(), String> {
    let spec = state.spec(id);
    state
        .store
        .insert_creating(&spec, "harness-testkit-token")
        .await
        .map_err(|error| format!("insert {}: {error}", id.as_str()))?;
    state
        .store
        .commit_running(id)
        .await
        .map_err(|error| format!("commit {}: {error}", id.as_str()))
}
