//! Who is calling: the socket path is the authority, the header corroborates.
//!
//! There is one provider socket per instance, so the path already decides. The
//! `X-Engram-Instance` header is caller-supplied and therefore worthless as
//! proof — but a disagreement between the two is worth refusing, because Engram
//! must not retry a `403` and a mismatch means something is dialling the wrong
//! instance's socket.

use std::path::Path;

use engram_harness_domain::{provider_socket_path, validate_external_id, ExternalId, IdError};

use crate::error::{ProxyError, Result};

/// The header Engram sends. Same name as `mnemos_core::INSTANCE_HEADER`; it is
/// repeated here because the harness workspace must not depend on a `mnemos-*`
/// crate.
pub const INSTANCE_HEADER: &str = "X-Engram-Instance";

/// Where a request arrived. `stem` is `None` when the socket was bound to a path
/// with no file stem (only a test or a host-side deployment does that).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    /// Path of the provider socket the request arrived on.
    pub socket: std::path::PathBuf,
    /// The file stem, verbatim. Not yet validated.
    pub stem: Option<String>,
}

impl PeerIdentity {
    /// Derive the identity from the socket path the listener was bound to.
    #[must_use]
    pub fn from_socket(socket: &Path) -> Self {
        let stem = socket
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_owned);
        Self {
            socket: socket.to_path_buf(),
            stem,
        }
    }
}

/// Resolve the instance for a request.
///
/// The socket path decides. The header, when present and usable, must agree with
/// it; a disagreement is [`ProxyError::IdentityMismatch`] and answers `403`. An
/// absent header is not a disagreement — Engram sends it, but a supervisor's
/// health probe does not.
///
/// # Errors
/// [`ProxyError::Identity`] when neither the socket path nor the header yields a
/// valid id, [`ProxyError::IdentityMismatch`] on a disagreement.
pub fn identity(socket_peer: &PeerIdentity, header: Option<&str>) -> Result<ExternalId> {
    let socket_id = parse(socket_peer.stem.as_deref());
    let header_id = parse(header);

    match (&socket_id, &header_id) {
        (Ok(Some(socket)), Ok(Some(from_header))) if socket != from_header => {
            Err(ProxyError::IdentityMismatch {
                socket: socket.as_str().to_owned(),
                header: from_header.as_str().to_owned(),
            })
        }
        // The socket is the authority whenever it names an instance.
        (Ok(Some(socket)), _) => Ok(socket.clone()),
        // A path that names nothing (a host-side deployment, a test) may fall
        // back to the header.
        (_, Ok(Some(from_header))) => Ok(from_header.clone()),
        _ => Err(ProxyError::Identity {
            reason: unmatched(&socket_id, socket_peer, &header_id, header),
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

/// Explain a request that neither source could identify.
fn unmatched(
    socket_id: &std::result::Result<Option<ExternalId>, IdError>,
    peer: &PeerIdentity,
    header_id: &std::result::Result<Option<ExternalId>, IdError>,
    header: Option<&str>,
) -> String {
    let socket_note = match socket_id {
        Ok(Some(id)) => format!("socket names {}", id.as_str()),
        Ok(None) => format!("socket {} has no file stem", peer.socket.display()),
        Err(error) => format!("socket {} is not an instance id ({error})", peer.socket.display()),
    };
    let header_note = match header_id {
        Ok(_) => format!("no {INSTANCE_HEADER} header was sent"),
        Err(error) => format!(
            "{INSTANCE_HEADER} {:?} is not an instance id ({error})",
            header.unwrap_or_default()
        ),
    };
    format!("{socket_note}; {header_note}")
}

/// The container-side socket for an instance, reusing the domain naming function
/// so a second `format!("{id}.sock")` cannot drift from the supervisor's.
#[must_use]
pub fn socket_for(id: &ExternalId) -> std::path::PathBuf {
    provider_socket_path(id)
}

/// Host-side provider socket: `<dir>/<id>.sock`, inverting [`identity`]'s stem
/// rule. A host-side deployment cannot use [`socket_for`], which returns the
/// container-side path.
#[must_use]
pub fn host_socket_path(dir: &Path, id: &ExternalId) -> std::path::PathBuf {
    dir.join(format!("{}.sock", id.as_str()))
}

#[cfg(test)]
mod tests;
