//! The supervisor seam.
//!
//! The portal must be testable without a Docker daemon (I-1 asserts that a
//! refused create never reaches Docker), so every lifecycle call goes through
//! this trait. [`RealSupervisor`] delegates to `engram-harness-docker`; tests
//! substitute a fake that records calls.
//!
//! Boxed futures rather than an `async-trait` dependency: the workspace has no
//! proc-macro crate in the graph and this trait is small.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use engram_harness_domain::InstanceSpec;
use engram_harness_docker::{Created, Docker, DockerError, Inspected, Ready};

/// A boxed, `Send` future. The one shape an object-safe async trait method can
/// return without a proc macro.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Every container operation the portal performs, behind one object-safe trait.
pub trait Supervisor: Send + Sync {
    /// Create and start one container. The data root is prepared inside this
    /// call, after the registry row exists.
    fn create<'a>(
        &'a self,
        spec: &'a InstanceSpec,
        env: &'a [String],
    ) -> BoxFuture<'a, Result<Created, DockerError>>;

    /// Poll the readiness gate (`POST /cli stats`) with the container name
    /// attached, so a boot death reports its exit code.
    fn wait_ready_for<'a>(
        &'a self,
        name: &'a str,
        socket: &'a Path,
        budget: Duration,
    ) -> BoxFuture<'a, Result<Ready, DockerError>>;

    /// Stop → confirm exit → start.
    fn restart<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>>;

    /// Bounded `SIGTERM`.
    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>>;

    /// Remove the container. The bind-mounted data root survives.
    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>>;

    /// The five facts the supervisor publishes about a container.
    fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Inspected, DockerError>>;
}

/// The production supervisor: one `Docker` client, shared.
pub struct RealSupervisor {
    docker: Arc<Docker>,
}

impl RealSupervisor {
    /// Wrap an existing client. WP-H06 builds it once at boot.
    #[must_use]
    pub fn new(docker: Arc<Docker>) -> Self {
        Self { docker }
    }
}

impl Supervisor for RealSupervisor {
    fn create<'a>(
        &'a self,
        spec: &'a InstanceSpec,
        env: &'a [String],
    ) -> BoxFuture<'a, Result<Created, DockerError>> {
        Box::pin(async move { self.docker.create(spec, env).await })
    }

    fn wait_ready_for<'a>(
        &'a self,
        name: &'a str,
        socket: &'a Path,
        budget: Duration,
    ) -> BoxFuture<'a, Result<Ready, DockerError>> {
        Box::pin(async move { self.docker.wait_ready_for(name, socket, budget).await })
    }

    fn restart<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move { self.docker.restart(name).await })
    }

    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move { self.docker.stop(name).await })
    }

    fn remove<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), DockerError>> {
        Box::pin(async move { self.docker.remove(name).await })
    }

    fn inspect<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Inspected, DockerError>> {
        Box::pin(async move { self.docker.inspect(name).await })
    }
}
