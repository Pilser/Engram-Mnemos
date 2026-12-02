//! Create — the crash invariant.
//!
//! The order below **is** the contract, and it is not negotiable:
//!
//! ```text
//! 1. validate_external_id        -> 422 invalid_instance_id, no container created
//! 2. INSERT creating             -> 409 instance_exists (UNIQUE on external_id)
//! 3. prepare data root + verify  -> 500 data_root_unwritable {path, uid}
//! 4. docker create + start
//! 5. wait_ready                  -> Died{exit_code} | Timeout{last_error}
//! 6. commit running              (failure at 4-6 -> state=failed, row stays)
//! ```
//!
//! Step 2 comes before step 3 because a duplicate must cost nothing and must
//! never touch a live data root.

use engram_harness_docker::Ready;
use engram_harness_domain::{
    control_socket_path, provider_socket_path, validate_external_id, ExternalId, InstanceState,
};
use engram_harness_store::StoreError;
use serde::{Deserialize, Serialize};

use crate::refusal::{docker_refusal, visible, Refusal};
use crate::state::PortalState;

/// The request body of `POST /instances`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateRequest {
    /// The external id, exactly as the integrator sent it. Never normalised.
    pub external_id: String,
}

/// The container block of a create response.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DockerSummary {
    /// Name from the one domain naming function.
    pub name: String,
    /// Docker's own state word at create time.
    pub state: String,
}

/// Container-side socket paths. Never a host path, so nothing outside the
/// configured data dir can leak.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sockets {
    /// `/run/engram/<id>.sock`.
    pub control: String,
    /// `/run/wrap/<id>.sock`.
    pub provider: String,
}

/// The response body of a successful `POST /instances`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateResponse {
    /// The validated external id, byte-identical to the request.
    pub id: String,
    /// Lifecycle state, snake_case. The registry's only state machine.
    pub state: InstanceState,
    /// RFC3339 creation stamp from the registry.
    pub created_at: String,
    /// Container name and observed state.
    pub docker: DockerSummary,
    /// Container-side socket paths.
    pub sockets: Sockets,
    /// Host data root, always inside the configured data dir.
    pub data_root: String,
}

/// Create one instance. See the module docs for the order, which is the point.
///
/// # Errors
/// Every refusal in `docs/contracts/portal-api.md`; a create that fails after
/// step 2 leaves a `failed` row behind with its last error and exit code.
pub async fn create(
    state: &PortalState,
    req: CreateRequest,
) -> Result<CreateResponse, Refusal> {
    // 1. Validate first: an invalid id must never create a container, and must
    //    never cost a registry write.
    let id = validate_external_id(&req.external_id)
        .map_err(|error| Refusal::invalid_id(&req.external_id, &error))?;

    let spec = state.spec(&id);
    let env = spec.env.clone();
    // The per-instance control bearer. Generated here and stored in the
    // registry; no route ever returns it.
    let token = state.new_token();

    // 2. Insert `creating` before anything touches the host filesystem. The
    //    UNIQUE constraint on external_id turns a duplicate into zero changed
    //    rows, so the live row and its data root are untouched.
    if let Err(error) = state.store.insert_creating(&spec, &token).await {
        return Err(store_refusal(&id, error));
    }

    // 3 and 4. Preparing the data root happens inside `Docker::create`, before
    //    the daemon sees the bind sources; a duplicate can therefore only ever
    //    be refused at step 2.
    let created = match state.docker.create(&spec, &env).await {
        Ok(created) => created,
        Err(error) => {
            let refusal = docker_refusal(&state.cfg.data_dir, &error);
            let name = engram_harness_domain::container_name(&id);
            fail_row(state, &id, &name, &refusal, None).await;
            return Err(refusal);
        }
    };

    // 5. The readiness gate: a real `POST /cli stats`, never a `status` field.
    match state
        .docker
        .wait_ready_for(&created.name, &spec.control_socket, state.cfg.create_budget)
        .await
    {
        Ok(Ready::Ready) => {}
        Ok(Ready::Timeout { last_error }) => {
            let refusal = Refusal::ContainerUnreachable {
                socket: visible(&state.cfg.data_dir, &spec.control_socket),
                message: last_error,
                exit_code: None,
            };
            fail_row(state, &id, &created.name, &refusal, None).await;
            return Err(refusal);
        }
        Ok(Ready::Died { exit_code }) => {
            let refusal = Refusal::ContainerUnreachable {
                socket: visible(&state.cfg.data_dir, &spec.control_socket),
                message: exit_message(exit_code),
                exit_code,
            };
            fail_row(state, &id, &created.name, &refusal, exit_code).await;
            return Err(refusal);
        }
        Err(error) => {
            let refusal = docker_refusal(&state.cfg.data_dir, &error);
            fail_row(state, &id, &created.name, &refusal, None).await;
            return Err(refusal);
        }
    }

    // 6. Commit `running`. Reaching here means the gate answered.
    if let Err(error) = state.store.commit_running(&id).await {
        let refusal = Refusal::Internal {
            message: "could not commit the created instance to running".to_owned(),
        };
        eprintln!("engram-harness-portal: commit_running {}: {error}", id.as_str());
        fail_row(state, &id, &created.name, &refusal, None).await;
        return Err(refusal);
    }

    let row = match state.store.get(&id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return Err(Refusal::Internal {
                message: "the created row vanished from the registry".to_owned(),
            })
        }
        Err(error) => {
            return Err(Refusal::Internal {
                message: format!("registry read after create failed: {error}"),
            })
        }
    };

    Ok(CreateResponse {
        id: id.as_str().to_owned(),
        state: row.state,
        created_at: row.created_at.to_rfc3339(),
        docker: DockerSummary {
            name: row.docker_name,
            state: if row.state == InstanceState::Running {
                "running".to_owned()
            } else {
                row.state.as_str().to_owned()
            },
        },
        sockets: Sockets {
            control: control_socket_path(&id).display().to_string(),
            provider: provider_socket_path().display().to_string(),
        },
        data_root: state.cfg.data_root(&id).display().to_string(),
    })
}

/// Record a failed create. The row stays: a `failed` row is the only evidence
/// an operator has that a boot death happened and why.
/// Record a create failure, and remove any container the attempt left behind.
///
/// A 500 that leaves a running container is worse than the 500: the next create
/// for the same id reports `409 instance_exists` against a container nobody
/// asked to keep, and the operator sees a conflict for an instance that never
/// became reachable.
async fn fail_row(
    state: &PortalState,
    id: &ExternalId,
    name: &str,
    refusal: &Refusal,
    exit: Option<i64>,
) {
    // Best effort: a container that was never created removes as a no-op.
    if let Err(error) = state.docker.remove(name).await {
        eprintln!(
            "engram-harness-portal: could not remove {} after a failed create: {error}",
            name
        );
    }
    let message = refusal.message();
    if let Err(error) = state
        .store
        .mark_state(id, InstanceState::Failed, Some(&message), exit)
        .await
    {
        eprintln!(
            "engram-harness-portal: could not mark {} failed: {error}",
            id.as_str()
        );
    }
}

/// The refusal body text for a container that died before readiness.
fn exit_message(exit_code: Option<i64>) -> String {
    match exit_code {
        Some(code) => format!("the container exited with code {code} before it was ready"),
        None => "the container exited before it was ready; docker recorded no exit code".to_owned(),
    }
}

/// Map a registry error to the contract table.
fn store_refusal(id: &ExternalId, error: StoreError) -> Refusal {
    match error {
        StoreError::Exists(_) => Refusal::InstanceExists {
            id: id.as_str().to_owned(),
        },
        other => {
            eprintln!(
                "engram-harness-portal: registry insert {}: {other}",
                id.as_str()
            );
            Refusal::Internal {
                message: "the registry rejected the create".to_owned(),
            }
        }
    }
}
