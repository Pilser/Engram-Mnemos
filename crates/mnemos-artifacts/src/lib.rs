#![recursion_limit = "256"]
//! mnemos-artifacts: content-addressed file store and artifact registration.
//!
//! Bytes live on disk in a CAS (`root/ab/cd/<sha256>`); the graph holds
//! metadata only. Registering the same bytes twice yields one CAS file and
//! one node, and the second registration never calls the embedding provider.
//!
//! Crash invariant: bytes are written and synced before the `Artifact` node
//! exists, so a node can never reference missing bytes. `tmp` lives under the
//! CAS root so the final rename never crosses a filesystem (`EXDEV`).
//!
//! `#[query]` params are `Expr` inside the body, so edge labels and property
//! names are static strings and every distinct label/property gets its own
//! query function. `u64` never crosses that boundary — see [`to_i64`].

use mnemos_core::{MnemosError, Result};

mod cas;
mod download;
mod find;
#[cfg(test)]
mod invariant_tests;
mod mime;
mod queries;
mod queries_find;
mod register;
mod rows;
mod size_limit;
mod source;

pub use cas::{Cas, StagedWrite, StoredFile};
pub use download::{content_disposition, etag_for, etag_matches};
pub use find::{FindHit, FindQuery};
pub use register::{RegisterRequest, RegisterOutcome, ArtifactRegistry};
pub use source::{resolve_byte_path, ArtifactDownload, ArtifactDownloads};

/// Map any displayable query/client failure into `MnemosError::Storage`.
fn storage_error<E: std::fmt::Display>(error: E) -> MnemosError {
    MnemosError::Storage(error.to_string())
}

/// Convert a node id to the `i64` the `#[query]` macro accepts.
fn to_i64(id: u64) -> Result<i64> {
    i64::try_from(id)
        .map_err(|_| MnemosError::Internal(format!("node id overflow: {id}")))
}
