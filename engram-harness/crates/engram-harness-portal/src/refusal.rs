//! Named refusals. Every refusal the portal can produce, with the exact HTTP
//! status and `type` string from `docs/contracts/portal-api.md`.
//!
//! There is no bare `500`: a condition the contract does not name maps to a
//! named `internal_error`, and the underlying cause is logged rather than
//! echoed, because a Docker error carries the daemon address.

use std::path::Path;

use engram_harness_domain::IdError;
use engram_harness_docker::DockerError;
use hyper::StatusCode;
use serde_json::{json, Map, Value};

/// The example id the contract ships in a `422` body.
pub const EXAMPLE_ID: &str = "550e8400e29b41d4a716446655440000";

/// Placeholder for a host path the portal must not publish.
pub const REDACTED_PATH: &str = "<path outside ENGRAM_HARNESS_DATA_DIR>";

/// One refusal, rendered as status + `type` + message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The external id failed `validate_external_id`. `422`.
    InvalidInstanceId {
        /// The exact wording the integrator sees.
        message: String,
        /// Byte length of the id as received.
        received_len: usize,
    },
    /// The id is already registered. `409`, and nothing was created.
    InstanceExists {
        /// The id that collided.
        id: String,
    },
    /// A row exists but its container does not, or a restart could not confirm
    /// an exit. `409`.
    InstanceStale {
        /// The id the row names.
        id: String,
        /// Why the row cannot be driven right now.
        why: String,
    },
    /// The host data root could not be handed to the container uid. `500`.
    DataRootUnwritable {
        /// Host path, published only when it is under the configured data dir.
        path: String,
        /// The uid that would have to write there.
        uid: u32,
    },
    /// The Docker engine is unreachable or refused the request. `503`.
    DockerUnavailable {
        /// A sanitised description: never the daemon address.
        message: String,
    },
    /// The image has no local copy. `503`.
    ImageMissing {
        /// Image reference that was inspected.
        image: String,
    },
    /// No registry row for this id. `404`.
    InstanceNotFound {
        /// The id that was looked up.
        id: String,
    },
    /// The container's control socket did not answer an opaque route. `502`.
    ContainerUnreachable {
        /// Socket path, published only when it is under the data dir.
        socket: String,
        /// The socket or protocol error, or the readiness failure text.
        message: String,
        /// Exit code, when the process died instead of timing out.
        exit_code: Option<i64>,
    },
    /// A request body or option the portal cannot act on. `400`/`422`.
    InvalidRequest {
        /// The contract `type` string for this refusal.
        kind: &'static str,
        /// Human-readable reason.
        message: String,
    },
    /// The bearer token is missing or wrong. `401`.
    Unauthorized,
    /// The path exists but not for this method. `405`.
    MethodNotAllowed {
        /// The method that arrived.
        method: String,
        /// The path it arrived on.
        path: String,
    },
    /// No route matches. `404`.
    RouteNotFound {
        /// The path that was requested.
        path: String,
    },
    /// Anything the contract does not name. Always carries a `type`.
    Internal {
        /// Description with no host path and no credential in it.
        message: String,
    },
}

impl Refusal {
    /// A `422 invalid_instance_id` with the contract's message.
    #[must_use]
    pub fn invalid_id(raw: &str, error: &IdError) -> Self {
        let message = match error {
            IdError::TooLong { .. } => format!(
                "expected 32 lowercase hex chars (UUID without dashes), got {}",
                raw.len()
            ),
            other => other.to_string(),
        };
        Self::InvalidInstanceId {
            message,
            received_len: raw.len(),
        }
    }

    /// A malformed request body or option.
    #[must_use]
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::InvalidRequest {
            kind: "invalid_request_body",
            message: message.into(),
        }
    }

    /// A destructive request whose `confirm` did not match the instance id.
    #[must_use]
    pub fn invalid_confirmation(message: impl Into<String>) -> Self {
        Self::InvalidRequest {
            kind: "invalid_confirmation",
            message: message.into(),
        }
    }

    /// The HTTP status for this refusal. Never `500` without a named `type`.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        match self {
            Self::InvalidInstanceId { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            Self::InstanceExists { .. } | Self::InstanceStale { .. } => StatusCode::CONFLICT,
            Self::DataRootUnwritable { .. } | Self::Internal { .. } => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
            Self::DockerUnavailable { .. } | Self::ImageMissing { .. } => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::InstanceNotFound { .. } | Self::RouteNotFound { .. } => StatusCode::NOT_FOUND,
            Self::ContainerUnreachable { .. } => StatusCode::BAD_GATEWAY,
            Self::InvalidRequest { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::MethodNotAllowed { .. } => StatusCode::METHOD_NOT_ALLOWED,
        }
    }

    /// The contract `type` string.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InvalidInstanceId { .. } => "invalid_instance_id",
            Self::InstanceExists { .. } => "instance_exists",
            Self::InstanceStale { .. } => "instance_stale",
            Self::DataRootUnwritable { .. } => "data_root_unwritable",
            Self::DockerUnavailable { .. } => "docker_unavailable",
            Self::ImageMissing { .. } => "image_missing",
            Self::InstanceNotFound { .. } => "instance_not_found",
            Self::ContainerUnreachable { .. } => "container_unreachable",
            Self::InvalidRequest { kind, .. } => kind,
            Self::Unauthorized => "unauthorized",
            Self::MethodNotAllowed { .. } => "method_not_allowed",
            Self::RouteNotFound { .. } => "route_not_found",
            Self::Internal { .. } => "internal_error",
        }
    }

    /// One-line explanation, for logs and for the body.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::InvalidInstanceId { message, .. }
            | Self::DockerUnavailable { message }
            | Self::ContainerUnreachable { message, .. }
            | Self::InvalidRequest { message, .. }
            | Self::Internal { message } => message.clone(),
            Self::InstanceExists { id } => format!("instance {id} already exists"),
            Self::InstanceStale { id, why } => format!("instance {id} is stale: {why}"),
            Self::DataRootUnwritable { path, uid } => {
                format!("data root {path} is not writable by uid {uid}")
            }
            Self::ImageMissing { image } => format!("image {image} is not present on this host"),
            Self::InstanceNotFound { id } => format!("no instance {id}"),
            Self::Unauthorized => "a portal bearer token is required".to_owned(),
            Self::MethodNotAllowed { method, path } => {
                format!("{method} is not allowed on {path}")
            }
            Self::RouteNotFound { path } => format!("no route for {path}"),
        }
    }

    /// The response body: `{"error": {"type": …, "message": …, …}}`.
    #[must_use]
    pub fn body(&self) -> Value {
        let mut error = Map::new();
        error.insert("type".to_owned(), json!(self.kind()));
        error.insert("message".to_owned(), json!(self.message()));
        match self {
            Self::InvalidInstanceId { received_len, .. } => {
                error.insert("received_len".to_owned(), json!(received_len));
                error.insert("example".to_owned(), json!(EXAMPLE_ID));
            }
            Self::InstanceExists { id } => {
                error.insert("id".to_owned(), json!(id));
                error.insert(
                    "reconcile".to_owned(),
                    json!({"method": "GET", "path": format!("/instances/{id}")}),
                );
            }
            Self::InstanceStale { id, .. } | Self::InstanceNotFound { id } => {
                error.insert("id".to_owned(), json!(id));
            }
            Self::DataRootUnwritable { path, uid } => {
                error.insert("path".to_owned(), json!(path));
                error.insert("uid".to_owned(), json!(uid));
            }
            Self::ImageMissing { image } => {
                error.insert("image".to_owned(), json!(image));
            }
            Self::ContainerUnreachable {
                socket, exit_code, ..
            } => {
                error.insert("socket".to_owned(), json!(socket));
                if let Some(code) = exit_code {
                    error.insert("exit_code".to_owned(), json!(code));
                }
            }
            _ => {}
        }
        json!({ "error": error })
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.kind(), self.message())
    }
}

impl std::error::Error for Refusal {}

/// Reduce a host path to something safe to publish: only paths inside the
/// configured data dir are shown verbatim.
#[must_use]
pub fn visible(data_dir: &Path, path: &Path) -> String {
    if path == data_dir || path.starts_with(data_dir) {
        path.display().to_string()
    } else {
        REDACTED_PATH.to_owned()
    }
}

/// The id encoded in a container name produced by the one domain function.
fn id_from_container_name(name: &str) -> String {
    name.strip_prefix("eng-").unwrap_or(name).to_owned()
}

/// Map a supervisor error onto the contract table.
///
/// `DockerError`'s own `Display` names the daemon socket, so it is never
/// embedded in a body — the caller logs it instead.
#[must_use]
pub fn docker_refusal(data_dir: &Path, error: &DockerError) -> Refusal {
    match error {
        DockerError::DataRootUnwritable { path, uid } => Refusal::DataRootUnwritable {
            path: visible(data_dir, path),
            uid: *uid,
        },
        DockerError::ImageMissing { image } => Refusal::ImageMissing {
            image: image.clone(),
        },
        DockerError::AlreadyExists { name } => Refusal::InstanceStale {
            id: id_from_container_name(name),
            why: "a container for this id already exists on the daemon".to_owned(),
        },
        DockerError::WillNotStop { name } => Refusal::InstanceStale {
            id: id_from_container_name(name),
            why: "the container did not confirm an exit; refusing a second writer".to_owned(),
        },
        DockerError::NotFound { name } => Refusal::InstanceNotFound {
            id: id_from_container_name(name),
        },
        DockerError::Connect(_) | DockerError::Docker { .. } => Refusal::DockerUnavailable {
            message: "the docker engine is unreachable or refused the request".to_owned(),
        },
        DockerError::Invalid { .. } | DockerError::Decode(_) | DockerError::Io { .. } => {
            // Carry the detail. The previous text was a fixed "the container
            // request was malformed", which threw away the one fact needed to fix
            // it — and a create reported 500 while the container existed.
            Refusal::Internal {
                message: format!("the container request failed: {error}"),
            }
        }
    }
}
