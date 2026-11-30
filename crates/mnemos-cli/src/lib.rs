#![recursion_limit = "256"]
//! `mnemos-cli`: unified facade over the ingestion, retrieval, and
//! consolidation pipelines plus aggregate memory statistics.
//!
//! [`Cli`] owns one [`IngestionPipeline`], one [`RetrievalPipeline`] (behind
//! an async [`Mutex`] because `recall`/`reward` take `&mut self`), one
//! [`ConsolidationPipeline`], and its own [`Storage`] handle, which is the
//! only backend [`Cli::stats`] queries.
//!
//! All `HelixDB` access goes through [`Storage::client`] (the `helix-db 3.0.0`
//! HTTP client). The stats query is built with the `#[query]` macro from
//! `helix_db::dsl::prelude::*` and uses the `.count()` terminal
//! (grep-verified in `helix-ast-0.1.0/src/traversal.rs` as
//! `pub fn count(self) -> Traversal<Terminal, M>`). `#[query]` params
//! support `i64` but not `u64`; [`get_memory_stats`] takes no params, so no
//! id conversion is needed at this boundary.

mod artifact;
mod cli;
mod consolidation;
mod document;
mod domain;
mod graph;
mod help;
mod index;
mod memory;
mod parse;
mod queries;
mod types;

#[cfg(test)]
mod tests;

pub use artifact::{AttachOutcome, AttachRequest, FindOptions};
pub use cli::Cli;
pub use help::link_labels;
pub use index::{ensure_indexes, index_names, rfc3339_now};
pub use types::*;

pub(crate) use cli::{storage_error, to_i64};
pub(crate) use help::next_ord;
pub(crate) use index::{create_index_request, index_specs, index_was_present};
pub(crate) use parse::*;
pub(crate) use queries::*;
