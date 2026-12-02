//! Who is calling.
//!
//! **One provider socket serves every instance**, bind-mounted identically into
//! each container, so the socket path says nothing about which instance is
//! calling. The `X-Engram-Instance` header is therefore the identity, and Engram
//! sends it on every provider request.
//!
//! This replaced a per-instance-socket model in which the path was the authority
//! and the header only corroborated it. That model could not work with a single
//! proxy process: a shared socket has no instance in its path, so identity had to
//! move to the header. Attribution is the harness's own bookkeeping; refusing a
//! caller is the deployment's policy, not this module's job.

use engram_harness_domain::{validate_external_id, ExternalId, IdError};

use crate::error::{ProxyError, Result};

/// The header Engram sends. Same name as `mnemos_core::INSTANCE_HEADER`; it is
/// repeated here because the harness workspace must not depend on a `mnemos-*`
/// crate.
pub const INSTANCE_HEADER: &str = "X-Engram-Instance";

/// Where a request arrived. Kept so a refusal can name the socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    /// Path of the provider socket the request arrived on.
    pub socket: std::path::PathBuf,
}

impl PeerIdentity {
    /// Describe the socket a request arrived on.
    #[must_use]
    pub fn from_socket(socket: &std::path::Path) -> Self {
        Self {
            socket: socket.to_path_buf(),
        }
    }
}

/// Resolve the instance for a request from its `X-Engram-Instance` header.
///
/// The socket path is deliberately not consulted: it is the same file for every
/// instance, so it cannot distinguish callers.
///
/// # Errors
/// [`ProxyError::Identity`] when the header is absent or is not a valid id.
pub fn identity(peer: &PeerIdentity, header: Option<&str>) -> Result<ExternalId> {
    let parsed = parse(header);
    match parsed {
        Ok(Some(id)) => Ok(id),
        Ok(None) => Err(ProxyError::Identity {
            reason: format!(
                "no {} header on a request to {}; the shared provider socket \
                 cannot identify the caller from its path",
                INSTANCE_HEADER,
                peer.socket.display()
            ),
        }),
        Err(error) => Err(ProxyError::Identity {
            reason: format!(
                "{} {:?} is not an instance id ({error})",
                INSTANCE_HEADER,
                header.unwrap_or_default()
            ),
        }),
    }
}

/// Validate one candidate, keeping "absent" distinct from "invalid" so the
/// refusal can say which.
fn parse(raw: Option<&str>) -> std::result::Result<Option<ExternalId>, IdError> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(validate_external_id)
        .transpose()
}
