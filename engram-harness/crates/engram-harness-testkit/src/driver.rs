//! The real daemon, and nothing but the real daemon.
//!
//! Everything here talks to the Docker Engine API through the same libraries the
//! harness itself uses: `engram_harness_docker::Docker` for the readiness gate,
//! inspection and lifecycle, and `bollard` directly for the one thing the
//! harness adapter deliberately does not expose — a create with an explicit
//! `cmd`. There is no fake daemon and no recorded argv: a check that says a
//! container ran has a container that ran.
//!
//! Every container this module creates is recorded on a [`Ledger`], which the
//! runner drains on the way out. A leaked container breaks the next run, so the
//! cleanup is a `finally` path, not a convenience.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{
    CreateContainerOptionsBuilder, ListContainersOptionsBuilder, RemoveContainerOptionsBuilder,
};
use engram_harness_docker::{Docker, DockerConfig};

/// Default image for a container whose payload does not matter.
///
/// `ubuntu:24.04` is what this host has; a harness image is not required to
/// prove naming, single-writer, boot-death or shutdown.
pub const DEFAULT_TEST_IMAGE: &str = "ubuntu:24.04";

/// Container names created by this run, removed by [`Ledger::drain`].
#[derive(Clone, Default)]
pub struct Ledger {
    names: Arc<Mutex<Vec<String>>>,
}

impl Ledger {
    /// An empty ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a container this run owns.
    pub fn record(&self, name: &str) {
        if let Ok(mut guard) = self.names.lock() {
            guard.push(name.to_owned());
        }
    }

    /// Forget one, after a check removed it itself.
    pub fn forget(&self, name: &str) {
        if let Ok(mut guard) = self.names.lock() {
            guard.retain(|seen| seen != name);
        }
    }

    /// Every recorded name, in creation order.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.names
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

/// A connected daemon plus the two clients this runner needs.
pub struct Driver {
    /// The harness's own adapter: readiness gate, inspect, lifecycle. Shared
    /// because the portal's `RealSupervisor` takes an `Arc<Docker>`.
    pub docker: std::sync::Arc<Docker>,
    /// The raw client, used only to create with an explicit `cmd` and to
    /// force-remove something a check left behind.
    pub raw: bollard::Docker,
    /// Names this run created.
    pub ledger: Ledger,
    /// The image to use for a container whose payload does not matter.
    pub image: String,
}

impl Driver {
    /// Connect to the daemon and prove it answers before any check runs.
    ///
    /// A `.await` that succeeds here is the same call a create makes, so a
    /// missing daemon is discovered once, by name, instead of as a mystery
    /// failure inside check 4.
    ///
    /// # Errors
    /// A one-line text beginning `docker_unavailable:` when the socket cannot be
    /// driven. The runner turns that into a `FAIL` for every daemon-backed
    /// check; it is never a skip.
    pub async fn connect(image: String) -> Result<Self, String> {
        let docker = Docker::connect(&DockerConfig::default())
            .map_err(|error| format!("docker_unavailable: {error}"))?;
        // A real daemon call. `connect` itself performs no I/O by design.
        docker
            .list_owned()
            .await
            .map_err(|error| format!("docker_unavailable: {error}"))?;

        let raw = match std::env::var("DOCKER_HOST") {
            Ok(host) if !host.trim().is_empty() => bollard::Docker::connect_with_host(&host),
            _ => bollard::Docker::connect_with_defaults(),
        }
        .map_err(|error| format!("docker_unavailable: {error}"))?;

        Ok(Self {
            docker: std::sync::Arc::new(docker),
            raw,
            ledger: Ledger::new(),
            image,
        })
    }

    /// Whether the daemon has a local copy of `image`. Create never pulls.
    pub async fn image_present(&self, image: &str) -> bool {
        self.raw.inspect_image(image).await.is_ok()
    }

    /// The create spec for one id, rooted in `data_dir`.
    ///
    /// Every path comes from `engram_harness_domain`, so this cannot produce a
    /// name or socket the portal would not: a check that built its own would be
    /// comparing an implementation to itself.
    #[must_use]
    pub fn spec(
        &self,
        id: &engram_harness_domain::ExternalId,
        data_dir: &std::path::Path,
        image: &str,
    ) -> engram_harness_domain::InstanceSpec {
        let mut spec = engram_harness_domain::InstanceSpec {
            id: id.clone(),
            image: image.to_owned(),
            data_dir: engram_harness_domain::data_root(data_dir, id),
            control_socket: data_dir.join("sockets").join(format!("{}.sock", id.as_str())),
            provider_socket: data_dir.join("wrap").join(format!("{}.sock", id.as_str())),
            env: Vec::new(),
        };
        spec.env = engram_harness_domain::instance_env(
            &spec,
            &engram_harness_domain::GlobalEnv {
                socket_group: "engram".to_owned(),
                ..engram_harness_domain::GlobalEnv::default()
            },
        );
        spec
    }

    /// Create and start one container, recording it on the ledger.
    ///
    /// `label_id` is written to `harness.engram.id`, so the harness's own
    /// discovery (`list_owned`) sees the container as one of its own.
    ///
    /// # Errors
    /// The engine error text, with the container name, when create or start
    /// fails.
    pub async fn start_container(
        &self,
        name: &str,
        image: &str,
        label_id: &str,
        cmd: Option<Vec<String>>,
        env: Option<Vec<String>>,
    ) -> Result<(), String> {
        let mut labels = HashMap::with_capacity(2);
        labels.insert(engram_harness_domain::LABEL_ID.to_owned(), label_id.to_owned());
        labels.insert(
            engram_harness_domain::LABEL_STATE.to_owned(),
            engram_harness_domain::InstanceState::Running.as_str().to_owned(),
        );
        let body = ContainerCreateBody {
            image: Some(image.to_owned()),
            cmd,
            env,
            labels: Some(labels),
            ..Default::default()
        };
        let options = CreateContainerOptionsBuilder::new().name(name).build();
        self.raw
            .create_container(Some(options), body)
            .await
            .map_err(|error| format!("create {name}: {error}"))?;
        self.ledger.record(name);
        self.raw
            .start_container(name, None)
            .await
            .map_err(|error| format!("start {name}: {error}"))
    }

    /// Force-remove one container and forget it.
    ///
    /// Absent is success: the goal is that the name is not on the daemon.
    ///
    /// # Errors
    /// The engine error text when removal fails for another reason.
    pub async fn remove_container(&self, name: &str) -> Result<(), String> {
        let options = RemoveContainerOptionsBuilder::new().force(true).build();
        match self.raw.remove_container(name, Some(options)).await {
            Ok(()) => {
                self.ledger.forget(name);
                Ok(())
            }
            Err(error) => {
                // 404 is "already gone", which is what the caller wanted.
                if error.to_string().contains("404") || error.to_string().contains("No such") {
                    self.ledger.forget(name);
                    return Ok(());
                }
                Err(format!("remove {name}: {error}"))
            }
        }
    }

    /// Force-remove every recorded container. Best effort: one failure must not
    /// leave the rest behind, so every name is attempted.
    pub async fn drain(&self) -> Vec<String> {
        let mut failures = Vec::new();
        for name in self.ledger.names() {
            if let Err(error) = self.remove_container(&name).await {
                failures.push(error);
            }
        }
        failures
    }

    /// The containers the daemon currently has under the harness label.
    ///
    /// # Errors
    /// The engine error text.
    pub async fn owned(&self) -> Result<Vec<engram_harness_docker::Inspected>, String> {
        self.docker
            .list_owned()
            .await
            .map_err(|error| format!("list owned: {error}"))
    }

    /// Whether any container at all is present, for a list that must be empty.
    ///
    /// # Errors
    /// The engine error text.
    pub async fn all_container_names(&self) -> Result<Vec<String>, String> {
        let options = ListContainersOptionsBuilder::new().all(true).build();
        let summaries = self
            .raw
            .list_containers(Some(options))
            .await
            .map_err(|error| format!("list containers: {error}"))?;
        Ok(summaries
            .into_iter()
            .map(|summary| {
                summary
                    .names
                    .unwrap_or_default()
                    .into_iter()
                    .next()
                    .unwrap_or_default()
                    .trim_start_matches('/')
                    .to_owned()
            })
            .collect())
    }

    /// Poll `inspect` until the container is running, or the budget expires.
    ///
    /// A container that is up but whose process exits within the budget is
    /// reported as the exit code, so a caller can tell the two apart.
    ///
    /// # Errors
    /// The engine error text when inspection itself fails.
    pub async fn wait_running(
        &self,
        name: &str,
        budget: Duration,
    ) -> Result<engram_harness_docker::Inspected, String> {
        let started = std::time::Instant::now();
        loop {
            match self.docker.inspect(name).await {
                Ok(observed) => {
                    if observed.running || observed.is_exited() {
                        return Ok(observed);
                    }
                }
                Err(error) => return Err(format!("inspect {name}: {error}")),
            }
            if started.elapsed() >= budget {
                return Err(format!(
                    "{name} did not reach a running state within {} ms",
                    budget.as_millis()
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// The configured test image, or the default.
#[must_use]
pub fn test_image() -> String {
    std::env::var("ENGRAM_HARNESS_TEST_IMAGE")
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .unwrap_or_else(|| DEFAULT_TEST_IMAGE.to_owned())
}

/// The Engram image Tier-2 checks need. `engram:local` is built offline by
/// `deploy/engram-image/build-offline.sh` and is present on this host;
/// `ENGRAM_HARNESS_IMAGE` overrides it for a differently tagged build.
#[must_use]
pub fn engram_image() -> String {
    std::env::var("ENGRAM_HARNESS_IMAGE")
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .unwrap_or_else(|| "engram:local".to_owned())
}
