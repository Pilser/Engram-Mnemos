//! Every edge label the engine writes.
//!
//! The DSL needs static strings, so each label still gets its own `#[query]`
//! fn; these constants keep the *names* in one place and make the dispatch
//! `match` exhaustive. A duplicated label silently merges two edge types, so
//! `nodes/tests.rs` asserts they are unique.

// Original memory model.
pub const RECALLS: &str = "Recalls";
pub const ABSTRACTS_TO: &str = "AbstractsTo";
pub const REINFORCES: &str = "Reinforces";
pub const CONTRADICTS: &str = "Contradicts";
pub const DEFINES: &str = "Defines";
pub const SPAWNED_FROM: &str = "SpawnedFrom";
pub const TEMPORAL_SEQUENCE: &str = "TemporalSequence";

// Documents, artifacts, domains, cross-domain entities.
pub const HAS_CHUNK: &str = "HasChunk";
pub const CHUNK_OF: &str = "ChunkOf";
pub const REFERENCES: &str = "References";
pub const ATTACHED_TO: &str = "AttachedTo";
pub const MENTIONS: &str = "Mentions";
pub const IN_DOMAIN: &str = "InDomain";
pub const DERIVED_FROM: &str = "DerivedFrom";
pub const RELATED_TO: &str = "RelatedTo";
pub const SUPERSEDES: &str = "Supersedes";
pub const SAME_AS: &str = "SameAs";
pub const RELATED_ACROSS: &str = "RelatedAcross";
