//! L2 — the only harness crate that knows Turso, SQL, and migrations.
//!
//! The registry maps `external_id → container + data root`. It is deliberately
//! not a memory store: no engrams, no vectors and no artifact bytes live here.
//! One connection per file, held behind a `tokio::sync::Mutex`, and every
//! aggregate signature uses `engram_harness_domain` types.

mod convert;
mod error;
mod migrate;
mod open;
mod repo;
mod schema;

#[cfg(test)]
mod tests;

pub use error::StoreError;
pub use open::HarnessStore;
