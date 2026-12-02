//! `GET /instances/<id>` and `POST /instances/<id>/restart`.
//!
//! Restart is supervised: the supervisor's `restart` is `stop → confirm exit →
//! start`. A container that never confirms an exit is a `409 instance_stale`,
//! never a blind retry, because starting a second process on a live data root
//! invalidates the first one and loses in-flight writes.

use engram_harness_domain::{validate_external_id, InstanceState};
use serde::{Deserialize, Serialize};

use crate::liveness::{liveness_of, Liveness};
use crate::refusal::{docker_refusal, Refusal};
use crate::state::PortalState;

/// The response body of `POST /instances/<id>/restart`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RestartResponse {
    /// The restarted id.
    pub id: String,
    /// Lifecycle state after the restart completed.
    pub state: InstanceState,
    /// Restart count from the registry, including this one.
    pub restarts: u32,
    /// Liveness as last observed. A restart does not fabricate a green status.
    pub liveness: Liveness,
}

/// One instance's registry row plus its cached liveness.
///
/// # Errors
/// [`Refusal::InstanceNotFound`] for an unknown id, [`Refusal::ContainerUnreachable`]
/// only when the caller asked for a live rebuild and the socket refused.
pub async fn show(
    state: &PortalState,
    raw_id: &str,
) -> Result<crate::routes::InstanceDetail, Refusal> {
    let id = validate_external_id(raw_id).map_err(|error| Refusal::invalid_id(raw_id, &error))?;
    let row = match state.store.get(&id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return Err(Refusal::InstanceNotFound {
                id: id.as_str().to_owned(),
            })
        }
        Err(error) => {
            eprintln!("engram-harness-portal: registry read {}: {error}", id.as_str());
            return Err(Refusal::Internal {
                message: "the registry could not be read".to_owned(),
            });
        }
    };
    Ok(crate::routes::InstanceDetail {
        id: row.id.as_str().to_owned(),
        state: row.state,
        docker_name: row.docker_name.clone(),
        created_at: row.created_at.to_rfc3339(),
        restarts: row.restarts,
        exit_code: row.exit_code,
        last_error: row.last_error.clone(),
        // `liveness_of` borrows the row, so it must be computed before any field
        // is moved out of it.
        liveness: liveness_of(&state.cache, &row),
        data_root: state.cfg.data_root(&row.id).display().to_string(),
    })
}

/// Restart one instance through the supervisor.
///
/// # Errors
/// [`Refusal::InstanceNotFound`], [`Refusal::InstanceStale`] when the exit could
/// not be confirmed, and the mapped supervisor refusals.
pub async fn restart(state: &PortalState, raw_id: &str) -> Result<RestartResponse, Refusal> {
    let id = validate_external_id(raw_id).map_err(|error| Refusal::invalid_id(raw_id, &error))?;
    let row = match state.store.get(&id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return Err(Refusal::InstanceNotFound {
                id: id.as_str().to_owned(),
            })
        }
        Err(error) => {
            eprintln!("engram-harness-portal: registry read {}: {error}", id.as_str());
            return Err(Refusal::Internal {
                message: "the registry could not be read".to_owned(),
            });
        }
    };

    // Record the intent before touching the container, so a crash mid-restart
    // leaves an accurate `starting` row rather than a stale `running` one.
    if let Err(error) = state
        .store
        .mark_state(&id, InstanceState::Stopping, None, None)
        .await
    {
        eprintln!(
            "engram-harness-portal: mark {} stopping: {error}",
            id.as_str()
        );
    }

    if let Err(error) = state.docker.restart(&row.docker_name).await {
        let refusal = docker_refusal(&state.cfg.data_dir, &error);
        if let Err(mark) = state
            .store
            .mark_state(&id, InstanceState::Failed, Some(&refusal.message()), None)
            .await
        {
            eprintln!(
                "engram-harness-portal: mark {} failed: {mark}",
                id.as_str()
            );
        }
        return Err(refusal);
    }

    // A restart is only complete once the readiness gate answers again.
    let ready = crate::passthrough::ready_with(
        &state.cfg.control_socket(&id),
        None,
        state.cfg.status_timeout,
    )
    .await;
    if ready {
        if let Err(error) = state
            .store
            .mark_state(&id, InstanceState::Starting, None, None)
            .await
        {
            eprintln!(
                "engram-harness-portal: mark {} starting: {error}",
                id.as_str()
            );
        }
        if let Err(error) = state
            .store
            .mark_state(&id, InstanceState::Running, None, None)
            .await
        {
            eprintln!(
                "engram-harness-portal: mark {} running: {error}",
                id.as_str()
            );
        }
    } else {
        let message = "the container restarted but the readiness gate did not answer";
        if let Err(error) = state
            .store
            .mark_state(&id, InstanceState::Failed, Some(message), None)
            .await
        {
            eprintln!(
                "engram-harness-portal: mark {} failed: {error}",
                id.as_str()
            );
        }
    }

    let restarts = match state.store.bump_restarts(&id).await {
        Ok(count) => count,
        Err(error) => {
            eprintln!(
                "engram-harness-portal: bump restarts {}: {error}",
                id.as_str()
            );
            row.restarts
        }
    };
    let current = state.store.get(&id).await.ok().flatten().unwrap_or(row);

    Ok(RestartResponse {
        id: id.as_str().to_owned(),
        state: current.state,
        restarts,
        liveness: liveness_of(&state.cache, &current),
    })
}
