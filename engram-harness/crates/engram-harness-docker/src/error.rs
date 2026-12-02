//! The one error type of the Docker adapter. No bollard type crosses a public
//! method signature; every engine failure is wrapped with the operation that
//! failed so the portal can name it in a refusal.

use std::path::PathBuf;

use thiserror::Error;

/// Everything that can go wrong inside the Docker supervisor.
#[derive(Debug, Error)]
pub enum DockerError {
    /// The client could not be constructed (bad `DOCKER_HOST`).
    #[error("docker client: {0}")]
    Connect(String),

    /// A spec, path, label, env value or image `USER` was malformed.
    #[error("invalid {what}: {reason}")]
    Invalid {
        /// What was being validated.
        what: &'static str,
        /// Why it was rejected.
        reason: String,
    },

    /// A Docker Engine API call failed.
    #[error("docker {operation}: {source}")]
    Docker {
        /// The operation, for a useful log line.
        operation: &'static str,
        /// The underlying engine error.
        #[source]
        source: bollard::errors::Error,
    },

    /// The named container does not exist on this daemon.
    #[error("container {name} not found")]
    NotFound {
        /// The container name that was looked up.
        name: String,
    },

    /// A container for this id already exists: one data root, one writer.
    #[error("container {name} already exists; refusing a second writer on the data root")]
    AlreadyExists {
        /// The container name that collided.
        name: String,
    },

    /// The image has no local copy. Create never pulls.
    #[error("image missing: {image}")]
    ImageMissing {
        /// The image reference that was inspected.
        image: String,
    },

    /// The harness cannot hand the data root to the container uid. This is the
    /// "healthy container that cannot persist" guard, raised at create time.
    #[error("data root {} is not writable by uid {uid}", path.display())]
    DataRootUnwritable {
        /// The absolute host path that was refused.
        path: PathBuf,
        /// The uid that would have had to write there.
        uid: u32,
    },

    /// A restart stopped the container but it never confirmed an exit.
    #[error("container {name} did not stop; refusing to start a second writer")]
    WillNotStop {
        /// The container name that could not be stopped.
        name: String,
    },

    /// The inspect document could not be reduced to [`crate::Inspected`].
    #[error("decode docker inspect: {0}")]
    Decode(String),

    /// A local filesystem operation failed.
    #[error("{operation} {}: {source}", path.display())]
    Io {
        /// What was being done.
        operation: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

impl DockerError {
    /// Wrap a Docker Engine API failure with the operation that failed.
    pub(crate) fn docker(operation: &'static str, source: bollard::errors::Error) -> Self {
        Self::Docker { operation, source }
    }

    /// Build an invalid-input refusal.
    pub(crate) fn invalid(what: &'static str, reason: impl Into<String>) -> Self {
        Self::Invalid {
            what,
            reason: reason.into(),
        }
    }
}

/// True when a Docker error is a particular HTTP status (404, 409, …).
pub(crate) fn is_status(err: &bollard::errors::Error, status: u16) -> bool {
    matches!(
        err,
        bollard::errors::Error::DockerResponseServerError { status_code, .. } if *status_code == status
    )
}
