//! mnemos-core: canonical types, config, errors.
//!
//! Pure logic, minimal deps. Every other crate depends on these
//! definitions — do not change field names without updating all
//! downstream crates.

pub mod config;
pub mod error;
pub mod types;

/// Every edge label the engine writes. The DSL needs static strings, so each
/// label still gets its own `#[query]` fn; these constants keep the *names* in
/// one place and make the dispatch `match` exhaustive.
pub mod edges {
    // existing
    pub const RECALLS: &str = "Recalls";
    pub const ABSTRACTS_TO: &str = "AbstractsTo";
    pub const REINFORCES: &str = "Reinforces";
    pub const CONTRADICTS: &str = "Contradicts";
    pub const DEFINES: &str = "Defines";
    pub const SPAWNED_FROM: &str = "SpawnedFrom";
    pub const TEMPORAL_SEQUENCE: &str = "TemporalSequence";
    // new (05 documents, 04 artifacts, 07 domains)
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
}

pub use config::*;
pub use error::*;
pub use types::*;
