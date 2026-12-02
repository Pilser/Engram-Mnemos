//! The one error type of the proxy.
//!
//! Every variant carries a status code so a refusal can be answered without a
//! second match in the handler, and so the codes stay in one place: a `403` for
//! a header/socket disagreement and a `404` for a path outside the allow-list
//! are security decisions, not formatting.

use std::path::PathBuf;

use thiserror::Error;

/// Everything that can go wrong binding or serving the provider socket.
#[derive(Debug, Error)]
pub enum ProxyError {
    /// The socket exists and something accepted a connection on it. A second
    /// bind would steal a running proxy's traffic.
    #[error("socket {} is in use", path.display())]
    SocketInUse {
        /// The live socket that was refused.
        path: PathBuf,
    },

    /// The existing path could not be probed for a reason other than "stale".
    /// Unlinking on `EACCES` would delete a socket this user cannot see.
    #[error("cannot probe {}: {reason}", path.display())]
    CannotProbe {
        /// The path that could not be probed.
        path: PathBuf,
        /// Why the probe failed.
        reason: String,
    },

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

    /// Neither the socket nor the header identified a request.
    #[error("cannot identify the caller: {reason}")]
    Identity {
        /// Why identity could not be established.
        reason: String,
    },

    /// The socket path names one instance and `X-Engram-Instance` another.
    /// Corroboration failed, so the request is refused with a `403`.
    #[error("instance mismatch: socket names {socket}, header names {header}")]
    IdentityMismatch {
        /// Instance id derived from the socket path — the authority.
        socket: String,
        /// Instance id supplied in `X-Engram-Instance` — corroboration.
        header: String,
    },

    /// The path is not one of the four suffixes the socket serves.
    #[error("{path} is not a provider path")]
    PathNotAllowed {
        /// The rejected request path.
        path: String,
    },

    /// The path belongs to an upstream that has no base URL configured.
    #[error("no {name} provider configured")]
    UpstreamMissing {
        /// The route name with no upstream, e.g. `chat`.
        name: &'static str,
    },

    /// The path passed the allow-list but does not resolve against its upstream.
    #[error("{path} does not resolve against {name}")]
    PathMismatch {
        /// The request path.
        path: String,
        /// The route name that owns it.
        name: &'static str,
    },

    /// The upstream could not be reached. Distinct from a provider's own `4xx`:
    /// this is the one status Engram's circuit breaker must open on.
    #[error("upstream {name} unreachable: {reason}")]
    Unreachable {
        /// The upstream that failed.
        name: String,
        /// The transport failure.
        reason: String,
    },

    /// The inbound request could not be read or rebuilt.
    #[error("request: {0}")]
    Request(String),
}

impl ProxyError {
    /// Wrap a filesystem failure with the operation that failed.
    pub fn io(operation: &'static str, path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            operation,
            path: path.into(),
            source,
        }
    }

    /// The status this error is answered with before it reaches an upstream.
    ///
    /// Only pre-forward refusals have a code here; an upstream's own status is
    /// relayed unchanged and never passes through this function.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::SocketInUse { .. }
            | Self::CannotProbe { .. }
            | Self::Io { .. }
            | Self::Request(_) => 500,
            Self::Identity { .. } | Self::IdentityMismatch { .. } => 403,
            Self::PathNotAllowed { .. } => 404,
            Self::UpstreamMissing { .. } => 503,
            Self::PathMismatch { .. } => 502,
            Self::Unreachable { .. } => 502,
        }
    }

    /// The machine-readable error type in the refusal body.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SocketInUse { .. } => "socket_in_use",
            Self::CannotProbe { .. } => "socket_unprobeable",
            Self::Io { .. } => "proxy_io",
            Self::Identity { .. } => "identity_unresolved",
            Self::IdentityMismatch { .. } => "identity_mismatch",
            Self::PathNotAllowed { .. } => "proxy_unknown_path",
            Self::UpstreamMissing { .. } => "proxy_upstream_missing",
            Self::PathMismatch { .. } => "proxy_path_mismatch",
            Self::Unreachable { .. } => "proxy_unreachable",
            Self::Request(_) => "proxy_bad_request",
        }
    }
}

/// Crate-local result alias. `std::result::Result` is used explicitly wherever
/// another error type is in play, so no call site silently means this one.
pub type Result<T> = std::result::Result<T, ProxyError>;
