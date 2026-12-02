//! The single error type returned by every store operation.
//!
//! No `turso::` type appears in a public signature: the underlying error is
//! wrapped here and every caller sees only [`StoreError`].

use thiserror::Error;

/// Errors produced by opening, migrating, or querying the registry.
#[derive(Debug, Error)]
pub enum StoreError {
    /// A duplicate external id was submitted. The existing row is left untouched.
    #[error("instance already exists: {0}")]
    Exists(String),
    /// A lifecycle update did not match the row's current state.
    #[error("invalid state transition")]
    InvalidTransition,
    /// The underlying database rejected an operation.
    #[error("database error: {0}")]
    Turso(#[from] turso::Error),
    /// A filesystem operation (creating a parent directory, building a path) failed.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A stored value could not be decoded into a domain type.
    #[error("corrupt row: {0}")]
    Decode(String),
    /// A required row was missing.
    #[error("not found: {0}")]
    NotFound(String),
    /// A connection lock could not be acquired by a synchronous caller.
    ///
    /// All repository methods take the infallible `Mutex::lock().await`, so no
    /// current path produces this variant. It exists so a future `try_lock`
    /// path maps its failure to a typed error rather than an `unwrap`.
    #[error("connection lock unavailable: {0}")]
    Lock(&'static str),
}

/// Translate a tokio `try_lock` failure into the typed error above.
///
/// Kept as the single place a synchronous caller can turn a failed lock into
/// [`StoreError::Lock`]; no caller may unwrap a lock result instead.
#[allow(dead_code)] // reserved for the synchronous introspection path
pub(crate) fn lock_acquired<T>(
    result: Result<T, tokio::sync::TryLockError>,
    name: &'static str,
) -> Result<T, StoreError> {
    result.map_err(|_| StoreError::Lock(name))
}
