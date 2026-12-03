//! Graceful shutdown.
//!
//! `SIGTERM`/`SIGINT` must leave nothing running. A hard kill leaves every
//! container up and the provider socket on disk, which is why this is not
//! optional and why it runs *before* the registry handle is dropped.
//!
//! Order — and the order is the contract:
//!
//! ```text
//! 1. list the registry rows                 (the only list of what we own)
//! 2. SIGTERM each container                 (bounded, by the adapter)
//! 3. confirm each exit by inspect polling    (never assume the stop returned)
//! 4. unlink each instance's control socket   (only for a confirmed container)
//! 5. drop the shared registry handle          (with the `PortalState`)
//! ```
//!
//! Step 3 exists because Docker's `stop` returning `Ok` is not the same as the
//! process being gone. HelixDB invalidates an older handle on a live data root,
//! so a restart that reads "stopped" while the process still holds the file
//! loses writes. The supervisor already owns that confirmation for restart; this
//! is the same wait applied to a full shutdown.
//!
//! The provider socket is *not* touched here: the binary holds the listener
//! behind a `SocketGuard` and unlinks it after this returns, so there is exactly
//! one owner per socket file.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use engram_harness_docker::DockerError;
use engram_harness_domain::InstanceState;
use engram_harness_portal::{PortalState, Supervisor};
use thiserror::Error;

/// How long shutdown waits for a container to confirm its exit.
pub const STOP_CONFIRM_BUDGET: Duration = Duration::from_secs(20);
/// Poll interval for that wait.
pub const STOP_CONFIRM_POLL: Duration = Duration::from_millis(200);

/// What shutdown did, so the binary can log a final line worth reading.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Container names stopped and confirmed exited.
    pub stopped: Vec<String>,
    /// Socket files removed.
    pub unlinked: Vec<PathBuf>,
}

/// Everything that can go wrong stopping the harness.
#[derive(Debug, Error)]
pub enum ShutdownError {
    /// The registry could not be read, so the set of owned containers is
    /// unknown. Nothing is stopped: guessing would be worse than refusing.
    #[error("registry read failed during shutdown: {0}")]
    Registry(String),

    /// One or more containers did not stop. Every other container was still
    /// attempted; the message names each failure.
    #[error("shutdown incomplete: {0}")]
    Incomplete(String),
}

/// Stop every owned container, confirm each exit, unlink its socket, and let the
/// caller drop the registry handle.
///
/// Every container is attempted before any failure is returned: one wedged
/// instance must not leave the other nine running.
///
/// # Errors
/// [`ShutdownError::Registry`] when the rows cannot be read;
/// [`ShutdownError::Incomplete`] when any container or socket fails, with one
/// message per failure.
pub async fn shutdown(state: &PortalState) -> Result<ShutdownReport, ShutdownError> {
    let rows = state
        .store
        .list()
        .await
        .map_err(|error| ShutdownError::Registry(error.to_string()))?;

    let docker: &dyn Supervisor = state.docker.as_ref();
    let mut report = ShutdownReport::default();
    let mut problems: Vec<String> = Vec::new();

    for row in &rows {
        match stop_and_confirm(docker, &row.docker_name).await {
            Ok(()) => report.stopped.push(row.docker_name.clone()),
            Err(message) => {
                problems.push(message);
                // A container that did not confirm keeps its socket: removing
                // the path while a process may still be dialling it hides the
                // only evidence that the stop was unclean.
                continue;
            }
        }

        let socket = state.cfg.control_socket(&row.id);
        match remove_socket(&socket) {
            Ok(()) => report.unlinked.push(socket),
            Err(message) => problems.push(message),
        }
    }

    // Mark every row we stopped ourselves so boot can tell "the harness stopped
    // this" from "the container died". Without it the row stays `Running`, the
    // supervisor's first sweep sees a stopped container with exit 0, reads that
    // as an operator stop and writes `Failed` — so a restart could never resume
    // anything, which is exactly what happened on the first deploy.
    for name in &report.stopped {
        let Some(row) = rows.iter().find(|row| &row.docker_name == name) else {
            continue;
        };
        if let Err(error) = state
            .store
            .mark_state(
                &row.id,
                InstanceState::Stopping,
                Some("stopped by harness shutdown; resumed on next start"),
                None,
            )
            .await
        {
            problems.push(format!("could not mark {} stopping: {error}", row.id.as_str()));
        }
    }

    // Step 5 is the caller's `drop(state)`, which releases the one turso
    // connection. Nothing here can close it out from under a live task.

    if problems.is_empty() {
        Ok(report)
    } else {
        Err(ShutdownError::Incomplete(problems.join("; ")))
    }
}

/// SIGTERM one container, then poll `inspect` until it is provably not running.
async fn stop_and_confirm(docker: &dyn Supervisor, name: &str) -> Result<(), String> {
    if let Err(error) = docker.stop(name).await {
        return Err(format!("could not stop {name}: {error}"));
    }

    let deadline = Instant::now() + STOP_CONFIRM_BUDGET;
    loop {
        match docker.inspect(name).await {
            // A container the daemon no longer knows is gone; that is the
            // outcome we wanted, not a failure.
            Err(error) if is_missing(&error) => return Ok(()),
            Ok(observed) if !observed.running => return Ok(()),
            Ok(_) => {}
            Err(error) => return Err(format!("could not inspect {name}: {error}")),
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{name} did not confirm an exit within {}s",
                STOP_CONFIRM_BUDGET.as_secs()
            ));
        }
        tokio::time::sleep(STOP_CONFIRM_POLL).await;
    }
}

/// Remove a socket file. Absent is success: the goal is that it is not there.
fn remove_socket(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not unlink {}: {error}", path.display())),
    }
}

/// Whether an error means the container is already gone.
///
/// Matched by variant rather than by message, so a wording change cannot turn a
/// clean shutdown into a reported failure.
fn is_missing(error: &DockerError) -> bool {
    matches!(error, DockerError::NotFound { .. })
}
