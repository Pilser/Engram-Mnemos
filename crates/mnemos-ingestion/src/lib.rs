#![recursion_limit = "256"]
//! mnemos-ingestion: full ingestion pipeline.
//!
//! `IngestionPipeline` runs emotional tagging → importance scoring →
//! embedding → [`Storage`] writes: one `Engram` node (embedding stored
//! directly on the node) plus one `Concept` node per extracted concept,
//! linked by `Recalls` and `AbstractsTo` edges.
//!
//! All `HelixDB` queries are built with the `#[query]` macro from
//! `helix_db::dsl::prelude::*` and executed via
//! `storage.client().query(request).send().await`. Responses are parsed
//! as `serde_json::Value` with the node `$id` extracted by pointer;
//! failures map to [`mnemos_core::MnemosError::Storage`].
//!
//! Grounded in `helix-db 3.0.0` / `helix-ast 0.1.0` SDK surface
//! (`g().add_n`, `g().n(...).add_e`, `NodeRef::param`, `write_batch`):
//! edge labels are static AST strings, so each label gets its own
//! `#[query]` fn and the private `connect_edge` helper dispatches on the
//! label. `#[query]` params support `i64` but not `u64`, hence the
//! `u64` → `i64` conversion at the helper boundary.

mod concepts;
mod decisions;
mod dedupe;
mod document;
#[cfg(test)]
mod invariant_tests;
mod ingest;
mod ingest_importance;
mod parse;
mod pipeline;
mod queries;
mod routing;
mod seq;

pub use ingest::{COMPRESSION_LEVEL_RAW, DEFAULT_DECAY_RATE, INITIAL_ACTIVATION_COUNT};
pub use pipeline::IngestionPipeline;
pub use routing::{
    classify_dedupe, classify_domain_route, domain_route_question, resolve_domain_route,
    DedupeVerdict, DomainRoute, DomainRouteQuestion, DEFAULT_TAU_DEDUPE_DUPLICATE,
    DEFAULT_TAU_DEDUPE_REVIEW, DEFAULT_TAU_ROUTE_IN, DEFAULT_TAU_ROUTE_OUT,
};
pub use seq::{ResolvedSeqFields, SeqFields, SEQ_ABSENT};
