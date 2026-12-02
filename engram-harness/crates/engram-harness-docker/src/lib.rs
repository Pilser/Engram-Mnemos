//! WP-H03 — the only crate that talks to Docker.
//!
//! It owns the single-writer invariant (no two containers on one data root),
//! the readiness gate (a real `/cli stats` call, not a payload field), and the
//! three-step restart (stop → confirm exit → start). Domain naming, labels and
//! env rendering are reused from `engram-harness-domain`; no name or env key is
//! rendered twice.

mod client;
mod create;
mod data_root;
mod error;
mod inspect;
mod lifecycle;
mod ready;

pub use client::{Docker, DockerConfig};
pub use create::{create_body, Created};
pub use data_root::{absolute_path, prepare_data_root};
pub use error::DockerError;
pub use inspect::Inspected;
pub use ready::Ready;
