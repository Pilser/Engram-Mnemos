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

use helix_db::dsl::prelude::*;
use mnemos_consolidation::ConsolidationPipeline;
use mnemos_contradiction::ContradictionDetector;
use mnemos_core::{
    ConsolidationReport, Domain, DomainPolicy, EngramId, EngramType, MemoryStats, MnemosError,
    ResonanceResult, Result, DOMAIN_SHARED, DOMAIN_UNSORTED,
};
use mnemos_ingestion::{
    classify_domain_route, domain_route_question, DomainRoute, IngestionPipeline,
    DEFAULT_TAU_ROUTE_IN, DEFAULT_TAU_ROUTE_OUT,
};
use mnemos_mitosis::MitosisSplitter;
use mnemos_retrieval::{RecallScope, RetrievalPipeline, SequenceInfo, SequenceWalk};
use mnemos_storage::Storage;
use tokio::sync::Mutex;

/// Count `Engram` / `Concept` / `Identity` nodes plus contradicted engrams
/// in a single read batch.
///
/// Every binding ends in the `.count()` terminal, so `HelixDB` returns one
/// scalar per binding under its variable name.
#[query]
fn get_memory_stats() {
    read_batch()
        .var_as("engrams", g().n_with_label("Engram").count())
        .var_as("concepts", g().n_with_label("Concept").count())
        .var_as("identities", g().n_with_label("Identity").count())
        .var_as(
            "contradicted",
            g().n_with_label("Engram")
                .where_(Predicate::eq("contradiction_flag", true))
                .count(),
        )
        .returning(["engrams", "concepts", "identities", "contradicted"])
}

/// Fetch concepts with high `source_count` for mitosis splitting.
#[query]
fn get_mitosis_candidates_cli(min_source_count: i64) {
    let _ = &min_source_count;
    read_batch()
        .var_as(
            "concepts",
            g().n_with_label("Concept")
                .where_(Predicate::gte("source_count", min_source_count))
                .value_map(Some(vec!["$id", "name", "source_count"])),
        )
        .returning(["concepts"])
}

/// Fetch concepts that could crystallize into identities (high `source_count`, not yet linked).
#[query]
fn get_concepts_for_identity(min_source_count: i64) {
    let _ = &min_source_count;
    read_batch()
        .var_as(
            "concepts",
            g().n_with_label("Concept")
                .where_(Predicate::gte("source_count", min_source_count))
                .value_map(Some(vec!["$id", "name", "confidence", "source_count"])),
        )
        .returning(["concepts"])
}

/// Read a Document's `HasChunk` targets in one ordered pass.
///
/// A `Document` node is created by WP-09; until then an unknown id simply
/// yields no rows (an empty feed, not an error).
#[query]
fn get_document_chunks(document_id: i64) {
    let _ = &document_id;
    read_batch()
        .var_as(
            "chunks",
            g().n(NodeRef::param("document_id"))
                .out_e(Some(mnemos_core::edges::HAS_CHUNK))
                .out_n()
                .value_map(Some(vec!["$id", "episode_raw", "chunk_ord", "seq_pos"])),
        )
        .returning(["chunks"])
}

/// Read a Document's scalar properties for `document info`.
#[query]
fn get_document_props(document_id: i64) {
    let _ = &document_id;
    read_batch()
        .var_as(
            "document",
            g().n(NodeRef::param("document_id")).value_map(Some(vec![
                "$id",
                "title",
                "description",
                "domain",
                "source_artifact",
                "chunk_count",
                "next_ord",
                "tail_id",
                "created_at",
                "updated_at",
            ])),
        )
        .returning(["document"])
}

/// One chunk of a document, in reading order.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FeedChunk {
    #[serde(rename = "$id")]
    pub engram_id: EngramId,
    #[serde(default)]
    pub episode_raw: String,
    pub chunk_ord: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_pos: Option<i64>,
}

/// One quarantined engram for `engram domain review`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DomainReview {
    pub engram_id: EngramId,
    /// No router answer was persisted when the gateway was unavailable; the
    /// string is present so a future routed store can fill it without a
    /// schema change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_guess: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    pub preview: String,
}

/// `engram document info` view, including the crash-resume fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DocumentInfo {
    pub document_id: u64,
    pub title: String,
    pub chunk_count: i64,
    /// Reconciled append position: never stale after a lost tail write.
    pub next_ord: i64,
    pub tail_id: Option<u64>,
    pub domain: String,
    /// Missing `chunk_ord` values in `0..next_ord`.
    pub ord_gaps: Vec<i64>,
}

// ---------------------------------------------------------------------------
// Graph mutation queries (WP-05). Kept here, alongside `connect_defines_edge`:
// every other mutation `#[query]` in the workspace lives in the crate that
// owns the facade, and splitting these into `mnemos-storage` would separate
// one concern across two crates.
// ---------------------------------------------------------------------------

/// Set an Artifact's title. One write, one property.
#[query]
fn set_artifact_title(artifact_id: i64, title: String) {
    let _ = (&artifact_id, &title);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("artifact_id"))
                .set_property("title", title),
        )
        .returning(["updated"])
}

/// Set an Artifact's description (the BM25 + embedded text).
#[query]
fn set_artifact_description(artifact_id: i64, description: String) {
    let _ = (&artifact_id, &description);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("artifact_id"))
                .set_property("description", description),
        )
        .returning(["updated"])
}

/// Set an Artifact's domain.
#[query]
fn set_artifact_domain(artifact_id: i64, domain: String) {
    let _ = (&artifact_id, &domain);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("artifact_id"))
                .set_property("domain", domain),
        )
        .returning(["updated"])
}

/// Replace an Artifact's tags. Tags are part of the embedded text, so this
/// mutation is reported as needing a re-embed.
#[query]
fn set_artifact_tags(artifact_id: i64, tags: Vec<String>) {
    let _ = (&artifact_id, &tags);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("artifact_id"))
                .set_property("tags", tags),
        )
        .returning(["updated"])
}

/// Set a Document's title.
#[query]
fn set_document_title(document_id: i64, title: String) {
    let _ = (&document_id, &title);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("document_id"))
                .set_property("title", title),
        )
        .returning(["updated"])
}

/// Set a Document's description.
#[query]
fn set_document_description(document_id: i64, description: String) {
    let _ = (&document_id, &description);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("document_id"))
                .set_property("description", description),
        )
        .returning(["updated"])
}

/// Set a Document's domain.
#[query]
fn set_document_domain(document_id: i64, domain: String) {
    let _ = (&document_id, &domain);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("document_id"))
                .set_property("domain", domain),
        )
        .returning(["updated"])
}

/// Set an Engram's domain.
#[query]
fn set_engram_domain(engram_id: i64, domain: String) {
    let _ = (&engram_id, &domain);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("domain", domain),
        )
        .returning(["updated"])
}

/// The label of one node, so `engram update <id>` can find its target type.
#[query]
fn get_node_labels(node_id: i64) {
    let _ = &node_id;
    read_batch()
        .var_as("labels", g().n(NodeRef::param("node_id")).label())
        .returning(["labels"])
}

/// Create an `AttachedTo` edge. The caption lives on the edge, not the file.
#[query]
fn link_attached_to(from_id: i64, to_id: i64, caption: String, ord: i64) {
    let _ = (&from_id, &to_id, &caption, &ord);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "AttachedTo",
                NodeRef::param("to_id"),
                vec![("caption", caption), ("ord", ord)],
            ),
        )
        .returning(["edge"])
}

/// Drop every `AttachedTo` edge from `from_id` to `to_id`.
#[query]
fn unlink_attached_to(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "AttachedTo"),
        )
        .returning(["dropped"])
}

/// Create a `RelatedTo` edge with its learned confidence.
#[query]
fn link_related_to(from_id: i64, to_id: i64, confidence: f64) {
    let _ = (&from_id, &to_id, &confidence);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "RelatedTo",
                NodeRef::param("to_id"),
                vec![("confidence", confidence)],
            ),
        )
        .returning(["edge"])
}

/// Drop every `RelatedTo` edge from `from_id` to `to_id`.
#[query]
fn unlink_related_to(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "RelatedTo"),
        )
        .returning(["dropped"])
}

/// Create a `Supersedes` edge (new content replaces old).
#[query]
fn link_supersedes(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "Supersedes",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Drop every `Supersedes` edge from `from_id` to `to_id`.
#[query]
fn unlink_supersedes(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "Supersedes"),
        )
        .returning(["dropped"])
}

/// Create a `References` edge.
#[query]
fn link_references(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "References",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Drop every `References` edge from `from_id` to `to_id`.
#[query]
fn unlink_references(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "References"),
        )
        .returning(["dropped"])
}

/// Create an `InDomain` edge after an update rewrites a node's domain.
#[query]
fn link_in_domain(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "InDomain",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Resolve a domain slug to its `Domain` node id (empty when absent).
#[query]
fn get_domain_id(name: String) {
    let _ = &name;
    read_batch()
        .var_as(
            "domain",
            g().n_with_label("Domain")
                .where_(Predicate::eq("name", name))
                .id(),
        )
        .returning(["domain"])
}

// ---------------------------------------------------------------------------
// Domain CRUD (WP-10). New mechanical queries only; existing graph mutations
// above are untouched.
// ---------------------------------------------------------------------------

/// Create one `Domain` node. `parent` is `""` for a top-level domain.
#[query]
fn create_domain(name: String, description: String, parent: String, quarantine: bool, created_at: String) {
    let _ = (&name, &parent, &quarantine);
    write_batch()
        .var_as(
            "domain",
            g().add_n(
                "Domain",
                vec![
                    ("name", name),
                    ("description", description),
                    ("parent", parent),
                    ("quarantine", quarantine),
                    ("created_at", created_at),
                ],
            ),
        )
        .returning(["domain"])
}

/// Resolve a domain slug to its full node.
#[query]
fn get_domain_by_name(name: String) {
    let _ = &name;
    read_batch()
        .var_as(
            "domain",
            g().n_with_label_where("Domain", Predicate::eq("name", name))
                .limit(1_i64)
                .value_map(Some(vec![
                    "$id",
                    "name",
                    "description",
                    "parent",
                    "quarantine",
                    "created_at",
                ])),
        )
        .returning(["domain"])
}

/// Every registered domain (the CLI filters `--quarantined` locally).
#[query]
fn list_domains() {
    read_batch()
        .var_as(
            "domains",
            g().n_with_label("Domain").value_map(Some(vec![
                "$id",
                "name",
                "description",
                "parent",
                "quarantine",
                "created_at",
            ])),
        )
        .returning(["domains"])
}

/// Quarantine a registered domain (excluded from default recall/find).
#[query]
fn set_domain_quarantine(name: String, quarantine: bool) {
    let _ = (&name, &quarantine);
    write_batch()
        .var_as(
            "domain",
            g().n_with_label_where("Domain", Predicate::eq("name", name))
                .set_property("quarantine", quarantine),
        )
        .returning(["domain"])
}

/// Read one `DomainPolicy` (thresholds + counters).
#[query]
fn get_domain_policy(domain: String) {
    let _ = &domain;
    read_batch()
        .var_as(
            "policy",
            g().n_with_label_where("DomainPolicy", Predicate::eq("domain", domain))
                .limit(1_i64)
                .value_map(Some(vec![
                    "$id",
                    "domain",
                    "tau_relevance",
                    "tau_abstain",
                    "tau_route_in",
                    "tau_route_out",
                    "sample_count",
                    "rewarded",
                    "unrewarded",
                    "updated_at",
                ])),
        )
        .returning(["policy"])
}

/// Store a new `DomainPolicy` with counters at zero.
#[query]
fn create_domain_policy(
    domain: String,
    tau_relevance: f64,
    tau_abstain: f64,
    tau_route_in: f64,
    tau_route_out: f64,
    updated_at: String,
) {
    let _ = (&domain, &tau_relevance, &tau_abstain, &tau_route_in, &tau_route_out);
    write_batch()
        .var_as(
            "policy",
            g().add_n(
                "DomainPolicy",
                vec![
                    ("domain", domain),
                    ("tau_relevance", tau_relevance),
                    ("tau_abstain", tau_abstain),
                    ("tau_route_in", tau_route_in),
                    ("tau_route_out", tau_route_out),
                    ("sample_count", Expr::val(0_i64)),
                    ("rewarded", Expr::val(0_i64)),
                    ("unrewarded", Expr::val(0_i64)),
                    ("updated_at", updated_at),
                ],
            ),
        )
        .returning(["policy"])
}

/// Update a stored policy's routing thresholds.
#[query]
fn set_domain_policy_routes(domain: String, tau_route_in: f64, tau_route_out: f64, updated_at: String) {
    let _ = (&domain, &tau_route_in, &tau_route_out);
    write_batch()
        .var_as(
            "policy",
            g().n_with_label_where("DomainPolicy", Predicate::eq("domain", domain))
                .set_property("tau_route_in", tau_route_in)
                .set_property("tau_route_out", tau_route_out)
                .set_property("updated_at", updated_at),
        )
        .returning(["policy"])
}

/// Engrams in the quarantine bucket, for `domain review`.
#[query]
fn list_unsorted_engrams(limit: i64) {
    let _ = &limit;
    read_batch()
        .var_as(
            "engrams",
            g().n_with_label_where("Engram", Predicate::eq("domain", DOMAIN_UNSORTED))
                .limit(limit)
                .value_map(Some(vec!["$id", "episode_raw", "domain"])),
        )
        .returning(["engrams"])
}

/// Move an engram AND all incident edges into a new domain in one write
/// batch. A node in the target domain with edges still tagged `unsorted`
/// recreates the leakage this work order removes, so node + outgoing edges +
/// incoming edges are rewritten together.
#[query]
fn promote_engram_domain(engram_id: i64, domain: String) {
    let _ = (&engram_id, &domain);
    write_batch()
        .var_as(
            "node",
            g().n(NodeRef::param("engram_id"))
                .set_property("domain", domain.clone()),
        )
        .var_as(
            "out_edges",
            g().n(NodeRef::param("engram_id"))
                .out_e(None::<String>)
                .set_property("domain", domain.clone()),
        )
        .var_as(
            "in_edges",
            g().n(NodeRef::param("engram_id"))
                .in_e(None::<String>)
                .set_property("domain", domain),
        )
        .returning(["node", "out_edges", "in_edges"])
}

/// Drop one edge by its own id — the only way to distinguish two `AttachedTo`
/// edges between the same pair of nodes.
#[query]
fn unlink_edge_by_id(edge_id: i64) {
    let _ = &edge_id;
    write_batch()
        .var_as("dropped", g().drop_edge_by_id(EdgeRef::param("edge_id")))
        .returning(["dropped"])
}

/// Drop every edge of any label from `from_id` to `to_id`.
// Kept as a primitive for callers that need an unlabeled sweep; the façade
// currently routes drops through the label-specific queries.
#[allow(dead_code)]
#[query]
fn drop_edge_to(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge(NodeRef::param("to_id")),
        )
        .returning(["dropped"])
}

/// Delete a node and (by cascade) every incident edge.
#[query]
fn drop_node(node_id: i64) {
    let _ = &node_id;
    write_batch()
        .var_as("deleted", g().n(NodeRef::param("node_id")).drop())
        .returning(["deleted"])
}

/// Project both directions of a node's edges. `edge_properties()` supplies
/// `$id`, `$from`, `$to`, and `$label` plus the edge's own properties
/// (`caption`, `ord`, `confidence`).
#[query]
fn list_edges_for(node_id: i64) {
    let _ = &node_id;
    read_batch()
        .var_as(
            "out",
            g().n(NodeRef::param("node_id"))
                .out_e(None::<String>)
                .edge_properties(),
        )
        .var_as(
            "in",
            g().n(NodeRef::param("node_id"))
                .in_e(None::<String>)
                .edge_properties(),
        )
        .returning(["out", "in"])
}

/// Count Artifact nodes sharing one content hash, before any node is deleted.
#[query]
fn count_artifacts_by_sha(sha: String) {
    let _ = &sha;
    read_batch()
        .var_as(
            "count",
            g().n_with_label("Artifact")
                .where_(Predicate::eq("sha256", sha))
                .count(),
        )
        .returning(["count"])
}

/// Read one Artifact's immutable `sha256` (CAS key).
#[query]
fn get_artifact_sha(artifact_id: i64) {
    let _ = &artifact_id;
    read_batch()
        .var_as(
            "artifact",
            g().n(NodeRef::param("artifact_id"))
                .value_map(Some(vec!["sha256"])),
        )
        .returning(["artifact"])
}

/// Ids of a Document's `HasChunk` targets, for `forget document --hard`.
#[query]
fn get_document_chunk_ids(document_id: i64) {
    let _ = &document_id;
    read_batch()
        .var_as(
            "chunks",
            g().n(NodeRef::param("document_id"))
                .out_e(Some(mnemos_core::edges::HAS_CHUNK))
                .out_n()
                .id(),
        )
        .returning(["chunks"])
}

/// Create an Identity trait node.
#[query]
fn create_identity(trait_name: String, value: f64, stability: f64, last_updated: String) {
    write_batch()
        .var_as(
            "identity",
            g().add_n(
                "Identity",
                vec![
                    ("trait", trait_name),
                    ("value", value),
                    ("stability", stability),
                    ("last_updated", last_updated),
                ],
            ),
        )
        .returning(["identity"])
}

/// Link Concept -> Identity via Defines edge.
#[query]
fn connect_defines_edge(concept_id: i64, identity_id: i64) {
    let _ = (&concept_id, &identity_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("concept_id")).add_e(
                "Defines",
                NodeRef::param("identity_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// One edge as seen from a node. Two `AttachedTo` edges between the same pair
/// of nodes are distinguishable only by `edge_id`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EdgeInfo {
    pub edge_id: u64,
    pub from: u64,
    pub to: u64,
    pub label: String,
}

/// Result of [`Cli::link`]. `already` is true when an identical edge existed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LinkOutcome {
    pub linked: bool,
    pub already: bool,
    pub edge_id: Option<u64>,
}

/// Result of [`Cli::update`]. `reembedded` is an honest cost signal: no
/// embedding call happens in this crate, but `true` means the changed fields
/// are part of the embedded text and the caller should re-embed once.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateOutcome {
    pub updated: bool,
    pub reembedded: bool,
}

/// Result of [`Cli::forget`]. A refusal never leaves a half-deleted CAS file:
/// `refused` explains why bytes were kept after the graph node was dropped.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForgetOutcome {
    pub deleted: bool,
    pub bytes_deleted: bool,
    pub refused: Option<String>,
}

/// Node an [`Cli::update`] patch applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateTarget {
    Artifact(u64),
    Document(u64),
    Engram(u64),
}

/// Fields an [`Cli::update`] patch may change. `None` means "leave alone".
#[derive(Debug, Clone, Default)]
pub struct UpdatePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub domain: Option<String>,
    pub tags: Option<Vec<String>>,
}

/// Node an [`Cli::forget`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgetTarget {
    Engram(u64),
    Document(u64),
    Artifact(u64),
}

/// Blast-radius switches for [`Cli::forget`]. `force` overrides refusals but
/// never turns a byte deletion on by itself — `delete_bytes` is the opt-in.
#[derive(Debug, Clone, Copy, Default)]
pub struct ForgetOptions {
    /// Document: also drop the `HasChunk` targets, not just the edges.
    pub hard: bool,
    /// Artifact: delete the CAS file when it is not shared.
    pub delete_bytes: bool,
    /// Override refusals (e.g. delete bytes even when the sha is shared).
    pub force: bool,
}

/// Schema version written into the index stamp by `mnemos-app`.
///
/// Bump when the index set in [`index_specs`] changes so first boot re-runs
/// setup (which is idempotent server-side).
pub const INDEX_VERSION: u32 = 2;

/// Outcome of [`Cli::ensure_indexes`], exposed so `setup`/`status` can show
/// what actually changed without querying the database.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexReport {
    /// Index schema version that was applied.
    pub version: u32,
    /// Names (`Label.property`) the server reported as newly created.
    pub created: Vec<String>,
    /// Names the server reported as already present.
    pub present: Vec<String>,
}

/// Current UTC time in RFC 3339 form.
///
/// Lives here because `chrono` is already a dependency of this crate; keeping
/// the stamp writer in `mnemos-app` dependency-free avoids adding a new dep.
#[must_use]
pub fn rfc3339_now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Build one index-creation request in plain Rust.
///
/// The `#[query]` macro is deliberately NOT used here: its codegen only
/// accepts `bool/i64/f64/String/Vec` params and has no `IndexSpec` /
/// `NonZeroUsize` conversion, while the index dimension is a runtime value
/// from env (`LlmConfig::embedding_dim`). `QueryRequest::write` +
/// `set_query_name` produce the identical request shape. Idempotent
/// server-side (`create_index_if_not_exists`).
fn create_index_request(spec: IndexSpec, name: &'static str) -> helix_db::QueryRequest {
    let batch = write_batch()
        .var_as("index", g().create_index_if_not_exists(spec))
        .returning(["index"]);
    let mut request = helix_db::QueryRequest::write(batch);
    request.set_query_name(name);
    request
}

/// Every index the engine needs, in the documented order.
///
/// `Concept.name` and `Concept.domain` are deliberately two single-property
/// equality indexes: this SDK has no composite index.
fn index_specs(dim: std::num::NonZeroUsize) -> Vec<(IndexSpec, &'static str)> {
    vec![
        (
            IndexSpec::node_vector(
                "Engram",
                "embedding",
                dim,
                VectorDistanceMetric::Cosine,
                None::<&str>,
            ),
            "Engram.embedding",
        ),
        (
            IndexSpec::node_equality("Engram", "domain"),
            "Engram.domain",
        ),
        (
            IndexSpec::node_equality("Engram", "document_id"),
            "Engram.document_id",
        ),
        (
            IndexSpec::node_equality("Engram", "seq_ord"),
            "Engram.seq_ord",
        ),
        (
            IndexSpec::node_vector(
                "Artifact",
                "embedding",
                dim,
                VectorDistanceMetric::Cosine,
                None::<&str>,
            ),
            "Artifact.embedding",
        ),
        (
            IndexSpec::node_text("Artifact", "description", None::<&str>),
            "Artifact.description",
        ),
        (
            IndexSpec::node_equality("Artifact", "sha256"),
            "Artifact.sha256",
        ),
        (
            IndexSpec::node_equality("Artifact", "domain"),
            "Artifact.domain",
        ),
        (IndexSpec::node_equality("Concept", "name"), "Concept.name"),
        (
            IndexSpec::node_equality("Concept", "domain"),
            "Concept.domain",
        ),
    ]
}

/// Whether one index call converged on an index that was already active.
///
/// Unknown response shapes are counted as `created`: the call succeeded and
/// this only affects the human-readable report, never correctness.
fn index_was_present(response: &serde_json::Value) -> bool {
    let receipt = response.get("index").unwrap_or(response);
    let receipt = match receipt {
        serde_json::Value::Array(items) => items.first().unwrap_or(receipt),
        other => other,
    };
    match serde_json::from_value::<helix_db::IndexDdlReceipt>(receipt.clone()) {
        Ok(helix_db::IndexDdlReceipt::AlreadyActive { .. }) => true,
        Ok(_) => false,
        Err(_) => receipt
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind == "already_active"),
    }
}

/// Unified CLI facade over all memory pipelines.
pub struct Cli {
    ingestion: IngestionPipeline,
    retrieval: Mutex<RetrievalPipeline>,
    consolidation: ConsolidationPipeline,
    storage: Storage,
    /// CAS root for `forget artifact --delete-bytes`; `None` until configured
    /// by the binary via [`Cli::with_artifact_dir`].
    artifact_dir: Option<std::path::PathBuf>,
    /// Optional contradiction detector for protocol flows.
    ///
    /// `None` by default; set via
    /// [`Cli::with_contradiction_detector`]. The detector is stored but not
    /// currently consulted by [`Cli`] itself: `contradiction_check` needs an
    /// embedder plus a detector plus storage-backed vector search, which
    /// [`Cli`] does not own (its embedder lives inside the ingestion and
    /// retrieval pipelines). That check is therefore implemented in the
    /// `mnemos-mcp-protocol` crate, which owns all three. This field exists
    /// so a detector handle can travel with the facade for future use.
    detector: Option<ContradictionDetector>,
    /// Optional mitosis splitter for aggressive consolidation.
    mitosis: Option<MitosisSplitter>,
    /// Last-seen `source_count` per concept id. A concept whose count hasn't
    /// grown since the previous aggressive cycle is skipped (no new engrams →
    /// no new clusters, identities, or contradictions to find), so steady-state
    /// 24/7 cycles cost ~zero LLM calls. Lives only while the daemon lives.
    seen_source_counts: Mutex<std::collections::HashMap<u64, i64>>,
    /// Concept ids already crystallized into identities this daemon lifetime.
    /// Prevents duplicate `Identity` nodes when a concept stays overloaded
    /// across cycles (its count keeps growing but it needs only one trait).
    crystallized: Mutex<std::collections::HashSet<u64>>,
}

impl Cli {
    /// Assemble the facade from its pipelines and a stats [`Storage`]
    /// handle. `retrieval` is wrapped in an async [`Mutex`] because
    /// [`RetrievalPipeline::recall`] and [`RetrievalPipeline::reward`] take
    /// `&mut self`.
    #[must_use]
    pub fn new(
        ingestion: IngestionPipeline,
        retrieval: RetrievalPipeline,
        consolidation: ConsolidationPipeline,
        storage: Storage,
    ) -> Self {
        Self {
            ingestion,
            retrieval: Mutex::new(retrieval),
            consolidation,
            storage,
            artifact_dir: None,
            detector: None,
            mitosis: None,
            seen_source_counts: Mutex::new(std::collections::HashMap::new()),
            crystallized: Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// Set the CAS root used by [`Cli::forget`] for `--delete-bytes`.
    ///
    /// The binary passes `config.artifacts.effective_dir(&config.storage)`,
    /// which honours a custom `MNEMOS_ARTIFACTS_DIR`. Without this builder,
    /// byte deletion refuses with a reason instead of guessing a path.
    #[must_use]
    pub fn with_artifact_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.artifact_dir = Some(dir);
        self
    }

    /// Attach a [`ContradictionDetector`] to the facade (builder style).
    ///
    /// Stored for future protocol flows; no existing method changes
    /// behaviour when it is present.
    #[must_use]
    pub fn with_contradiction_detector(mut self, d: ContradictionDetector) -> Self {
        self.detector = Some(d);
        self
    }

    /// Attach a [`MitosisSplitter`] for aggressive consolidation.
    #[must_use]
    pub fn with_mitosis_splitter(mut self, splitter: MitosisSplitter) -> Self {
        self.mitosis = Some(splitter);
        self
    }

    /// Register a domain. `parent` is the optional slug of a parent domain.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure and
    /// [`MnemosError::Internal`] when the slug is already registered — a
    /// silent second node would split the domain's policy and quarantine flag.
    pub async fn domain_add(
        &self,
        name: &str,
        description: &str,
        parent: Option<&str>,
    ) -> Result<u64> {
        let response = self
            .send(get_domain_by_name(name.to_string()).map_err(storage_error)?)
            .await?;
        if parse_domain(&response).is_some() {
            return Err(MnemosError::Internal(format!(
                "domain already registered: {name}"
            )));
        }
        let request = create_domain(
            name.to_string(),
            description.to_string(),
            parent.unwrap_or_default().to_string(),
            false,
            rfc3339_now(),
        )
        .map_err(storage_error)?;
        parse_node_id(&self.send(request).await?)
    }

    /// List registered domains, optionally only quarantined ones.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_list(&self, quarantined_only: bool) -> Result<Vec<Domain>> {
        let response = self.send(list_domains().map_err(storage_error)?).await?;
        Ok(parse_domains(&response)
            .into_iter()
            .filter(|domain| !quarantined_only || domain.quarantine)
            .collect())
    }

    /// Flip a domain's quarantine flag.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_set_quarantine(&self, name: &str, quarantine: bool) -> Result<()> {
        let request = set_domain_quarantine(name.to_string(), quarantine).map_err(storage_error)?;
        let _ = self.send(request).await?;
        Ok(())
    }

    /// Read a domain's policy, or the documented defaults when it is absent.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_policy(&self, domain: &str) -> Result<DomainPolicy> {
        let response = self
            .send(get_domain_policy(domain.to_string()).map_err(storage_error)?)
            .await?;
        Ok(policy_or_default(parse_domain_policy(&response), domain))
    }

    /// Store (or update) a domain's routing thresholds.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_set_policy(
        &self,
        domain: &str,
        tau_route_in: f64,
        tau_route_out: f64,
    ) -> Result<()> {
        if self.domain_policy(domain).await?.id.is_some() {
            let request = set_domain_policy_routes(
                domain.to_string(),
                tau_route_in,
                tau_route_out,
                rfc3339_now(),
            )
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
        } else {
            let policy = self.domain_policy(domain).await?;
            let request = create_domain_policy(
                domain.to_string(),
                policy.tau_relevance,
                policy.tau_abstain,
                tau_route_in,
                tau_route_out,
                rfc3339_now(),
            )
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
        }
        Ok(())
    }

    /// Quarantined engrams awaiting review (`engram domain review`).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure.
    pub async fn domain_review(&self, limit: usize) -> Result<Vec<DomainReview>> {
        let fetch = i64::try_from(limit).unwrap_or(i64::MAX).max(0);
        let response = self.send(list_unsorted_engrams(fetch).map_err(storage_error)?).await?;
        Ok(parse_domain_reviews(&response))
    }

    /// Promote one engram and every incident edge into `to` in one write
    /// batch, then record its `InDomain` edge. Promotion never merges with an
    /// existing concept or domain.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query/transport failure or id
    /// overflow, [`MnemosError::Internal`] if the target is not registered.
    pub async fn domain_promote(&self, engram_id: u64, to: &str) -> Result<()> {
        let registered = self
            .send(get_domain_by_name(to.to_string()).map_err(storage_error)?)
            .await?;
        let domain_id = parse_domain(&registered)
            .and_then(|d| d.id)
            .ok_or_else(|| MnemosError::Internal(format!("domain not registered: {to}")))?;
        let node = to_i64(engram_id, "engram id")?;
        let request = promote_engram_domain(node, to.to_string()).map_err(storage_error)?;
        let _ = self.send(request).await?;
        let domain_node = i64::try_from(domain_id)
            .map_err(|_| MnemosError::Storage(format!("domain id overflow: {domain_id}")))?;
        let request = link_in_domain(node, domain_node).map_err(storage_error)?;
        let _ = self.send(request).await?;
        mnemos_telemetry::global().record(
            "mnemos-cli",
            "domain.promote",
            true,
            &format!("engram_id={engram_id} to={to}"),
        );
        Ok(())
    }

    /// Ingest with an explicit `--domain`, or degrade to `unsorted` when no
    /// route was supplied. A `domain_route` question is built from the
    /// registered domains; this crate has no decision-gateway dependency yet,
    /// so no answer can reach it and routing is degraded by default (never a
    /// guessed merge into an existing domain, never a failed ingest).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when a provider fails or a `HelixDB` write fails.
    pub async fn ingest_with_domain(
        &self,
        text: &str,
        domain: Option<&str>,
    ) -> Result<EngramId> {
        let resolved = match domain {
            Some(slug) => Some(slug.to_string()),
            None => {
                let registered = self.domain_list(false).await.unwrap_or_default();
                let _question_available = domain_route_question(&registered).is_some();
                // No gateway wired: `None` is the documented degraded answer.
                let answer: Option<(&str, f64)> = None;
                let policy = match answer {
                    Some((slug, _)) => self.domain_policy(slug).await.ok(),
                    None => None,
                };
                let route: DomainRoute = classify_domain_route(answer, policy.as_ref());
                if route.degraded {
                    mnemos_telemetry::global().record(
                        "mnemos-cli",
                        "domain.route_degraded",
                        false,
                        "no gateway answer; routing to unsorted",
                    );
                } else if route.review {
                    mnemos_telemetry::global().record(
                        "mnemos-cli",
                        "domain.route_review",
                        true,
                        &format!("domain={} confidence={}", route.domain, route.confidence),
                    );
                }
                Some(route.domain)
            }
        };
        self.ingestion
            .ingest_with_domain(text, EngramType::Episodic, resolved)
            .await
    }

    /// Ingest one episodic memory.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails or when a `HelixDB`
    /// write fails.
    pub async fn ingest(&self, text: &str) -> Result<EngramId> {
        self.ingestion.ingest(text, EngramType::Episodic).await
    }

    /// Ingest one memory as part of a sequential chain (`TemporalSequence`).
    ///
    /// `prev_id` links `prev → new` when `Some`; `seq_pos` (optional) is stored
    /// as edge property `"pos"` allowing fan-out at same logical position.
    /// Returns the new engram id for chaining.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails or HelixDB fails.
    pub async fn ingest_sequential(
        &self,
        text: &str,
        prev_id: Option<EngramId>,
        seq_pos: Option<i64>,
    ) -> Result<EngramId> {
        self.ingestion
            .ingest_sequential(text, EngramType::Episodic, None, prev_id, seq_pos)
            .await
    }

    /// Sequential info for one engram (best-effort, via retrieval pipeline).
    pub async fn sequence_info(
        &self,
        engram_id: EngramId,
    ) -> Option<mnemos_retrieval::SequenceInfo> {
        self.retrieval.lock().await.sequence_info(engram_id).await
    }

    /// Follow a sequential chain (`TemporalSequence`) from `start_id`.
    ///
    /// Keeps the flat `Vec<EngramId>` contract (five callers depend on it);
    /// fan-out siblings are now included in order instead of dropped.
    pub async fn follow_sequence(
        &self,
        start_id: EngramId,
        depth: usize,
        dir: &str,
    ) -> Result<Vec<EngramId>> {
        self.retrieval
            .lock()
            .await
            .follow_sequence(start_id, depth, dir)
            .await
    }

    /// Leveled sequential walk, preserving fan-out siblings per position.
    pub async fn follow_sequence_leveled(
        &self,
        start_id: EngramId,
        depth: usize,
        dir: &str,
    ) -> Result<SequenceWalk> {
        self.retrieval
            .lock()
            .await
            .follow_sequence_leveled(start_id, depth, dir)
            .await
    }

    /// Read a document's chunks in `chunk_ord` order, starting at `from`.
    ///
    /// Pure ordered read: no vector search, no reranker, no LLM. An unknown
    /// document id (WP-09 has not created it yet) returns an empty list.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on id overflow, query build or
    /// transport failure.
    pub async fn feed(
        &self,
        document_id: u64,
        from: usize,
        limit: usize,
    ) -> Result<Vec<FeedChunk>> {
        let id = i64::try_from(document_id).map_err(|_| {
            MnemosError::Storage(format!("document id overflow: {document_id}"))
        })?;
        let request = get_document_chunks(id).map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        Ok(parse_feed_chunks(&response)
            .into_iter()
            .filter(|chunk| {
                usize::try_from(chunk.chunk_ord).unwrap_or(usize::MAX) >= from
            })
            .take(limit)
            .collect())
    }

    /// Create an empty Document and return its node id.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on id overflow or a failed write.
    pub async fn document_create(
        &self,
        title: &str,
        description: &str,
        domain: &str,
        source_artifact: Option<u64>,
    ) -> Result<u64> {
        self.ingestion
            .create_document(title, description, domain, source_artifact)
            .await
    }

    /// Document info with a reconciled `next_ord` and explicit `ord_gaps`.
    ///
    /// When the linked chunk list is longer than the maintained `chunk_count`,
    /// the tail write was lost (crash between chunk and tail); the list wins
    /// so a resumed agent never appends onto an existing ord.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::NotFound`] when the document does not exist and
    /// [`MnemosError::Storage`] on id overflow or query failure.
    pub async fn document_info(&self, document_id: u64) -> Result<DocumentInfo> {
        let id = to_i64(document_id, "document id")?;
        let request = get_document_props(id).map_err(storage_error)?;
        let response = self.send(request).await?;
        let props = parse_document_props(&response).ok_or_else(|| {
            MnemosError::NotFound(format!("document {document_id} not found"))
        })?;

        let max_chunks = mnemos_core::DocumentsConfig::from_env().max_chunks.max(0);
        let limit = usize::try_from(max_chunks).unwrap_or(usize::MAX);
        let request = get_document_chunks(id).map_err(storage_error)?;
        let response = self.send(request).await?;
        let chunk_ords: Vec<i64> = parse_feed_chunks(&response)
            .into_iter()
            .take(limit)
            .map(|chunk| chunk.chunk_ord)
            .collect();

        let next_ord = reconcile_next_ord(props.chunk_count, props.next_ord, &chunk_ords);
        Ok(DocumentInfo {
            document_id,
            title: props.title,
            chunk_count: props.chunk_count,
            next_ord,
            tail_id: props.tail_id,
            domain: props.domain,
            ord_gaps: ord_gaps(&chunk_ords, next_ord),
        })
    }

    /// Forget a Document through the shared WP-05 mutation path.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on query or transport failure.
    pub async fn document_forget(&self, document_id: u64, hard: bool) -> Result<ForgetOutcome> {
        self.forget(
            ForgetTarget::Document(document_id),
            ForgetOptions {
                hard,
                delete_bytes: false,
                force: false,
            },
        )
        .await
    }

    /// Append one chunk to a document, returning `(engram_id, chunk_ord)`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::NotFound`] when the document does not exist,
    /// [`MnemosError::Internal`] at the configured chunk cap, and
    /// [`MnemosError::Storage`] on ML or storage failure.
    pub async fn ingest_chunk(
        &self,
        text: &str,
        document_id: u64,
        at: Option<i64>,
        attach: &[(u64, String)],
    ) -> Result<(EngramId, i64)> {
        self.ingestion
            .ingest_chunk(text, EngramType::Episodic, None, document_id, at, attach)
            .await
    }

    /// Send one already-built query and return its raw JSON response.
    async fn send(&self, request: helix_db::QueryRequest) -> Result<serde_json::Value> {
        self.storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)
    }

    /// List every edge incident on `id`, in both directions.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on id overflow, query build or
    /// transport failure.
    pub async fn links(&self, id: u64) -> Result<Vec<EdgeInfo>> {
        let node_id = to_i64(id, "node id")?;
        Ok(self
            .edge_rows(node_id)
            .await?
            .into_iter()
            .filter_map(|row| {
                Some(EdgeInfo {
                    edge_id: u64::try_from(row.edge_id).ok()?,
                    from: u64::try_from(row.from).ok()?,
                    to: u64::try_from(row.to).ok()?,
                    label: row.label,
                })
            })
            .collect())
    }

    /// Read the raw edge projections for one node (includes `caption`, `ord`,
    /// and `confidence`, which [`Cli::links`] does not expose).
    async fn edge_rows(&self, node_id: i64) -> Result<Vec<EdgeRow>> {
        let request = list_edges_for(node_id).map_err(storage_error)?;
        let response = self.send(request).await?;
        let mut rows = parse_edge_rows(&response, "out");
        rows.extend(parse_edge_rows(&response, "in"));
        Ok(rows)
    }

    /// The primary graph label of one node, used by the CLI to pick an
    /// [`UpdateTarget`] from a bare id.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on overflow, build or transport error,
    /// and [`MnemosError::NotFound`] when the id has no node.
    pub async fn node_label(&self, id: u64) -> Result<String> {
        let node_id = to_i64(id, "node id")?;
        let request = get_node_labels(node_id).map_err(storage_error)?;
        let response = self.send(request).await?;
        response_strings(&response, "labels")
            .into_iter()
            .next()
            .ok_or_else(|| MnemosError::NotFound(format!("node {id} not found")))
    }

    /// Create one edge, refusing an exact duplicate.
    ///
    /// `ord == 0` means "append": `max(existing ord for this source and label)
    /// + 1`. Two edges with different captions between the same pair are
    /// allowed — that is how one file carries two captions — but an identical
    /// `(to, label, caption)` is returned as `already: true` without a write.
    /// The DSL has no unique edge constraint, so this check is ours.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Internal`] for an unknown label and
    /// [`MnemosError::Storage`] on overflow, build or transport failure.
    pub async fn link(
        &self,
        from: u64,
        to: u64,
        label: &str,
        caption: &str,
        ord: i64,
    ) -> Result<LinkOutcome> {
        let from_id = to_i64(from, "from id")?;
        let to_id = to_i64(to, "to id")?;
        if !link_labels().contains(&label) {
            return Err(MnemosError::Internal(format!(
                "unknown edge label {label:?}; valid labels: {}",
                link_labels().join(", ")
            )));
        }
        let rows = self.edge_rows(from_id).await?;
        // Only outgoing edges can be duplicates of an edge *we* would write;
        // incoming edges merely share the end point.
        let outgoing: Vec<&EdgeRow> = rows.iter().filter(|row| row.from == from_id).collect();
        let duplicate = outgoing
            .iter()
            .find(|row| row.to == to_id && row.label == label && row.caption == caption);
        if let Some(row) = duplicate {
            return Ok(LinkOutcome {
                linked: true,
                already: true,
                edge_id: u64::try_from(row.edge_id).ok(),
            });
        }
        let ord = if ord == 0 {
            next_ord(
                &outgoing
                    .iter()
                    .filter(|row| row.label == label)
                    .map(|row| row.ord)
                    .collect::<Vec<_>>(),
            )
        } else {
            ord
        };
        let request = match label {
            mnemos_core::edges::ATTACHED_TO => {
                link_attached_to(from_id, to_id, caption.to_string(), ord)
            }
            // `caption` is the only free-text field on the link command; when
            // it parses as a number it carries the confidence of a RelatedTo
            // edge, otherwise the edge defaults to certain (1.0).
            mnemos_core::edges::RELATED_TO => link_related_to(
                from_id,
                to_id,
                caption.trim().parse::<f64>().unwrap_or(1.0),
            ),
            mnemos_core::edges::SUPERSEDES => link_supersedes(from_id, to_id),
            mnemos_core::edges::REFERENCES => link_references(from_id, to_id),
            other => {
                return Err(MnemosError::Internal(format!(
                    "edge label {other:?} has no write query"
                )));
            }
        }
        .map_err(storage_error)?;
        let response = self.send(request).await?;
        Ok(LinkOutcome {
            linked: true,
            already: false,
            edge_id: parse_node_id(&response).ok(),
        })
    }

    /// Remove edges between two nodes. With `edge_id`, only that exact edge is
    /// removed (so "remove Figure 6, keep Figure 1" works); without it, every
    /// edge of `label` between the pair goes.
    ///
    /// Returns `false` when no matching edge existed.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Internal`] for an unknown label and
    /// [`MnemosError::Storage`] on overflow, build or transport failure.
    pub async fn unlink(&self, from: u64, to: u64, label: &str, edge_id: Option<u64>) -> Result<bool> {
        let from_id = to_i64(from, "from id")?;
        let to_id = to_i64(to, "to id")?;
        if !link_labels().contains(&label) {
            return Err(MnemosError::Internal(format!(
                "unknown edge label {label:?}; valid labels: {}",
                link_labels().join(", ")
            )));
        }
        let rows = self.edge_rows(from_id).await?;
        let request = if let Some(id) = edge_id {
            let id_i64 = to_i64(id, "edge id")?;
            if !rows.iter().any(|row| row.edge_id == id_i64) {
                return Ok(false);
            }
            unlink_edge_by_id(id_i64).map_err(storage_error)?
        } else {
            if !rows.iter().any(|row| {
                row.from == from_id && row.to == to_id && row.label == label
            }) {
                return Ok(false);
            }
            match label {
                mnemos_core::edges::ATTACHED_TO => unlink_attached_to(from_id, to_id),
                mnemos_core::edges::RELATED_TO => unlink_related_to(from_id, to_id),
                mnemos_core::edges::SUPERSEDES => unlink_supersedes(from_id, to_id),
                mnemos_core::edges::REFERENCES => unlink_references(from_id, to_id),
                other => {
                    return Err(MnemosError::Internal(format!(
                        "edge label {other:?} has no drop query"
                    )));
                }
            }
            .map_err(storage_error)?
        };
        let _ = self.send(request).await?;
        Ok(true)
    }

    /// Apply one field patch to an Artifact, Document, or Engram.
    ///
    /// `reembedded` is true only when `description` or `tags` changed: those
    /// are part of the embedded text. A title change alone is reported as not
    /// requiring a re-embed, and this method never calls an embedder itself.
    /// A `domain` change also rewrites `InDomain`: old edges from the node are
    /// dropped and a new one is added if a matching `Domain` node exists.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Internal`] when a field is not allowed on the
    /// target, and [`MnemosError::Storage`] on build or transport failure.
    pub async fn update(&self, target: UpdateTarget, patch: UpdatePatch) -> Result<UpdateOutcome> {
        let reembedded = matches!(target, UpdateTarget::Artifact(_))
            && (patch.description.is_some() || patch.tags.is_some());
        let mut updated = false;

        if let Some(title) = patch.title {
            let request = match target {
                UpdateTarget::Artifact(id) => {
                    set_artifact_title(to_i64(id, "artifact id")?, title)
                }
                UpdateTarget::Document(id) => {
                    set_document_title(to_i64(id, "document id")?, title)
                }
                UpdateTarget::Engram(_) => {
                    return Err(MnemosError::Internal(
                        "title is not mutable on Engram".to_string(),
                    ));
                }
            }
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
            updated = true;
        }
        if let Some(description) = patch.description {
            let request = match target {
                UpdateTarget::Artifact(id) => {
                    set_artifact_description(to_i64(id, "artifact id")?, description)
                }
                UpdateTarget::Document(id) => {
                    set_document_description(to_i64(id, "document id")?, description)
                }
                UpdateTarget::Engram(_) => {
                    return Err(MnemosError::Internal(
                        "description is not mutable on Engram".to_string(),
                    ));
                }
            }
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
            updated = true;
        }
        if let Some(tags) = patch.tags {
            let UpdateTarget::Artifact(id) = target else {
                return Err(MnemosError::Internal(
                    "tags are only mutable on Artifact".to_string(),
                ));
            };
            let request = set_artifact_tags(to_i64(id, "artifact id")?, tags).map_err(storage_error)?;
            let _ = self.send(request).await?;
            updated = true;
        }
        if let Some(domain) = patch.domain {
            let id = match target {
                UpdateTarget::Artifact(id) => to_i64(id, "artifact id")?,
                UpdateTarget::Document(id) => to_i64(id, "document id")?,
                UpdateTarget::Engram(id) => to_i64(id, "engram id")?,
            };
            let request = match target {
                UpdateTarget::Artifact(_) => set_artifact_domain(id, domain.clone()),
                UpdateTarget::Document(_) => set_document_domain(id, domain.clone()),
                UpdateTarget::Engram(_) => set_engram_domain(id, domain.clone()),
            }
            .map_err(storage_error)?;
            let _ = self.send(request).await?;
            updated = true;

            // Exactly one InDomain edge: drop all of this node's, then re-add.
            let old_edges: Vec<i64> = self
                .edge_rows(id)
                .await?
                .into_iter()
                .filter(|row| {
                    row.from == id && row.label == mnemos_core::edges::IN_DOMAIN
                })
                .filter_map(|row| i64::try_from(row.edge_id).ok())
                .collect();
            for edge_id in old_edges {
                let request = unlink_edge_by_id(edge_id).map_err(storage_error)?;
                let _ = self.send(request).await?;
            }
            let request = get_domain_id(domain).map_err(storage_error)?;
            let response = self.send(request).await?;
            if let Some(domain_id) = response_ids(&response, "domain").into_iter().next() {
                let request = link_in_domain(id, to_i64(domain_id, "domain id")?)
                    .map_err(storage_error)?;
                let _ = self.send(request).await?;
            }
        }
        Ok(UpdateOutcome {
            updated,
            reembedded,
        })
    }

    /// Remove one node with its incident edges. Byte deletion is explicit
    /// (`ForgetOptions::delete_bytes`) and is never a side effect.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on overflow, build or transport
    /// failure, and [`MnemosError::NotFound`] when an Artifact has no sha256.
    pub async fn forget(&self, target: ForgetTarget, opts: ForgetOptions) -> Result<ForgetOutcome> {
        let mut outcome = ForgetOutcome {
            deleted: false,
            bytes_deleted: false,
            refused: None,
        };
        match target {
            ForgetTarget::Engram(id) => {
                let request = drop_node(to_i64(id, "engram id")?).map_err(storage_error)?;
                let _ = self.send(request).await?;
                outcome.deleted = true;
            }
            ForgetTarget::Document(id) => {
                let id_i64 = to_i64(id, "document id")?;
                // Read chunk ids BEFORE dropping the Document: the `HasChunk`
                // edges cascade away with the node.
                let request = get_document_chunk_ids(id_i64).map_err(storage_error)?;
                let response = self.send(request).await?;
                let chunk_ids = response_ids(&response, "chunks");
                let request = drop_node(id_i64).map_err(storage_error)?;
                let _ = self.send(request).await?;
                outcome.deleted = true;
                if opts.hard {
                    for chunk in chunk_ids {
                        let request =
                            drop_node(to_i64(chunk, "chunk id")?).map_err(storage_error)?;
                        let _ = self.send(request).await?;
                    }
                }
            }
            ForgetTarget::Artifact(id) => {
                let id_i64 = to_i64(id, "artifact id")?;
                let request = get_artifact_sha(id_i64).map_err(storage_error)?;
                let response = self.send(request).await?;
                let sha = parse_sha(&response).ok_or_else(|| {
                    MnemosError::NotFound(format!("artifact {id} has no sha256"))
                })?;

                // Count BEFORE the drop: afterwards a shared sha would read 1.
                let mut refuse_bytes = false;
                let mut refuse_reason = String::new();
                if opts.delete_bytes {
                    let request = count_artifacts_by_sha(sha.clone()).map_err(storage_error)?;
                    let response = self.send(request).await?;
                    let count = count_binding(&response, "count");
                    if count > 1 && !opts.force {
                        refuse_bytes = true;
                        refuse_reason = format!("bytes shared by {count} artifacts");
                    }
                }

                let request = drop_node(id_i64).map_err(storage_error)?;
                let _ = self.send(request).await?;
                outcome.deleted = true;

                if opts.delete_bytes {
                    if refuse_bytes {
                        outcome.refused = Some(refuse_reason);
                    } else {
                        match self.delete_cas_file(&sha) {
                            Ok(true) => outcome.bytes_deleted = true,
                            Ok(false) => {
                                outcome.refused = Some(format!("CAS file for {sha} not found"));
                            }
                            Err(reason) => outcome.refused = Some(reason.to_string()),
                        }
                    }
                }
            }
        }
        Ok(outcome)
    }

    /// Remove `<artifact_dir>/<sha[0..2]>/<sha[2..4]>/<sha>`. The hash is
    /// validated first so a malformed sha cannot escape the CAS root.
    fn delete_cas_file(&self, sha: &str) -> Result<bool> {
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(MnemosError::Storage(format!(
                "refusing unsafe sha256 {sha:?}"
            )));
        }
        let Some(root) = &self.artifact_dir else {
            return Err(MnemosError::Storage(
                "artifact directory is not configured".to_string(),
            ));
        };
        let path = root.join(&sha[0..2]).join(&sha[2..4]).join(sha);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(MnemosError::Storage(format!(
                "failed to delete {}: {error}",
                path.display()
            ))),
        }
    }

    /// Ingest one memory with an explicit type and optional importance
    /// override (protocol `store` path).
    ///
    /// Delegates to the frozen ingestion contract
    /// `IngestionPipeline::ingest_with_importance(&self, text, engram_type,
    /// importance: Option<f64>) -> Result<EngramId>`, which is landing in
    /// parallel: `Some(score)` skips the scorer, `None` lets the pipeline
    /// score it. If that method is absent on disk this crate fails to
    /// compile by design — no alternate ingestion path is attempted here.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails or when a `HelixDB`
    /// write fails.
    pub async fn ingest_full(
        &self,
        text: &str,
        engram_type: EngramType,
        importance: Option<f64>,
    ) -> Result<EngramId> {
        let start = std::time::Instant::now();
        let out = self
            .ingestion
            .ingest_with_importance(text, engram_type, importance)
            .await;
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match &out {
            Ok(_) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "ingest_full",
                true,
                "",
                ms,
            ),
            Err(e) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "ingest_full",
                false,
                &e.to_string(),
                ms,
            ),
        }
        out
    }

    /// Recall the top-`limit` memories for `query`.
    ///
    /// Always routes through the spreading activation wave
    /// (`recall_stimulated`: seed CRR → spread across
    /// `Reinforces`/`TemporalSequence`/`Contradicts` via learned edge weights
    /// → merge real rows) so rewarded weights visibly shape ranking.
    /// Set `MNEMOS_RECALL_WAVE=0/false/no/off` to revert to single-pass CRR.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, query building, the vector
    /// search, or candidate decoding fails.
    pub async fn recall(&self, query: &str, limit: usize) -> Result<Vec<ResonanceResult>> {
        self.recall_scoped(query, limit, &RecallScope::default()).await
    }

    /// Domain-scoped recall, used by `--domain` / `--cross-domain`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, the vector search, or candidate
    /// decoding fails.
    pub async fn recall_scoped(
        &self,
        query: &str,
        limit: usize,
        scope: &RecallScope,
    ) -> Result<Vec<ResonanceResult>> {
        if Self::wave_enabled() {
            self.retrieval
                .lock()
                .await
                .recall_stimulated_scoped(query, limit, scope)
                .await
        } else {
            self.retrieval
                .lock()
                .await
                .recall_scoped(query, limit, scope)
                .await
        }
    }

    /// Convenience for the CLI `--domain d1,d2 [--cross-domain]` flags.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] on recall failure.
    pub async fn recall_with_domains(
        &self,
        query: &str,
        limit: usize,
        domains: Vec<String>,
        cross_domain: bool,
    ) -> Result<Vec<ResonanceResult>> {
        self.recall_scoped(
            query,
            limit,
            &RecallScope {
                domains,
                cross_domain,
                include_shared: true,
            },
        )
        .await
    }

    /// Protocol `recall`: oversampled recall formatted as memory snippets.
    ///
    /// Fetches `limit * 2` candidates via [`Cli::recall`] (oversample for
    /// resonance scoring, per the Tool-Call Protocol doc), truncates to
    /// `limit`, and formats each as:
    /// `[Memory: {first 60 chars} (relevance: {resonance:.2})]\n{episode}
    /// [importance: {x:.2}]`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, the vector search, or
    /// candidate decoding fails.
    pub async fn recall_protocol(&self, query: &str, limit: usize) -> Result<String> {
        let start = std::time::Instant::now();
        let out = self.recall_protocol_inner(query, limit).await;
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match &out {
            Ok(_) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "recall_protocol",
                true,
                "",
                ms,
            ),
            Err(e) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "recall_protocol",
                false,
                &e.to_string(),
                ms,
            ),
        }
        out
    }

    /// Inner recall-protocol implementation (kept separate so telemetry
    /// wraps exactly one call site).
    async fn recall_protocol_inner(&self, query: &str, limit: usize) -> Result<String> {
        let oversampled = self.recall(query, limit.saturating_mul(2)).await?;
        let top: Vec<_> = oversampled.into_iter().take(limit).collect();
        // No memory clears the relevance floor: answer honestly instead of
        // returning an empty string.
        if top.is_empty() {
            return Ok("I don't know".to_string());
        }
        // Read the compat flag once per render, not per row, and branch only
        // here in the CLI renderer — never in the retrieval pipeline.
        let flat = seq_flat_enabled();
        let mut out = String::new();
        for r in top {
            let snippet: String = r.episode_raw.chars().take(60).collect();
            out.push_str(&format!(
                "[Memory: {} (relevance: {:.2})]\n{} [importance: {:.2}]\n",
                snippet, r.resonance_score, r.episode_raw, r.importance_score
            ));
            if let Some(annotation) = render_row_annotation(&r, flat) {
                // Order is on the row now: zero extra DB reads for this hit.
                out.push_str(&annotation);
            } else if let Some(seq) = self.sequence_info(r.engram_id).await {
                // Legacy rows have no stored order: the walk path still
                // annotates them (best-effort, no error).
                out.push_str(&render_legacy_annotation(&seq));
            }
        }
        Ok(out)
    }

    // NOTE: `Cli` intentionally exposes NO `contradiction_check` method.
    // Checking a claim needs a claim embedding (embedder) + an emotional
    // tone tag (tagger) + storage-backed vector search + a
    // `ContradictionDetector`, and `Cli` owns none of the three providers
    // directly (its embedder/tagger handles live inside the ingestion and
    // retrieval pipelines). The protocol `contradiction_check` tool is
    // therefore implemented in the `mnemos-mcp-protocol` crate, which owns
    // `detector + embedder + tagger + storage` and calls into [`Cli`]
    // only for recall/consolidation. See that crate's docs.

    /// Apply a scalar reward `score` to edge weights via Adam.
    ///
    /// An empty `attributions` slice falls back to the seed contributions
    /// recorded by the latest [`Cli::recall`].
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] for forward compatibility with fallible
    /// weight stores (currently infallible).
    pub async fn reward(&self, attributions: &[f64], score: f64) -> Result<()> {
        self.retrieval.lock().await.reward(attributions, score).await
    }

    /// Parallel-safe reward via ledger `recall_id` (always on).
    ///
    /// The `recall_id` must be from a prior `recall`/`recall_protocol` in this
    /// process. Falls back to `reward([], score)` when the id is unknown.
    pub async fn reward_with_id(&self, recall_id: u64, score: f64) -> Result<()> {
        self.retrieval.lock().await.reward_with_id(recall_id, score).await
    }

    /// Last ledger recall id, if at least one `recall` ran (always on now).
    pub async fn last_recall_id(&self) -> Option<u64> {
        self.retrieval.lock().await.last_recall_id()
    }

    /// Whether spreading-activation recall is enabled (always on unless
    /// `MNEMOS_RECALL_WAVE=0/false/no/off` explicitly disables it).
    fn wave_enabled() -> bool {
        match std::env::var("MNEMOS_RECALL_WAVE").ok().as_deref().map(str::trim) {
            None | Some("") => true,
            Some(v) => !matches!(
                v.to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            ),
        }
    }

    /// Run one consolidation ("sleep") cycle.
    ///
    /// Runs the aggressive path (mitosis splits + contradiction resolution +
    /// identity crystallization) so capabilities stay utilized. Use
    /// `consolidation.consolidate()` directly for decay-only.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when any `HelixDB` query fails.
    pub async fn consolidate(&self) -> Result<ConsolidationReport> {
        self.consolidate_aggressive(true).await
    }

    /// Protocol `consolidate` with an `aggressive` flag.
    ///
    /// When `aggressive` is false, identical to [`Cli::consolidate`].
    /// When true, also runs mitosis splitting (via [`MitosisSplitter`]
    /// if attached) and identity crystallization for overloaded concepts.
    /// Contradiction resolution is best-effort when a detector is attached.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when any `HelixDB` query fails.
    pub async fn consolidate_aggressive(
        &self,
        aggressive: bool,
    ) -> Result<ConsolidationReport> {
        let start = std::time::Instant::now();
        let out = self.consolidate_aggressive_inner(aggressive).await;
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match &out {
            Ok(_) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "consolidate_aggressive",
                true,
                "",
                ms,
            ),
            Err(e) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "consolidate_aggressive",
                false,
                &e.to_string(),
                ms,
            ),
        }
        out
    }

    async fn consolidate_aggressive_inner(&self, aggressive: bool) -> Result<ConsolidationReport> {
        let mut report = self.consolidation.consolidate().await?;
        if !aggressive {
            return Ok(report);
        }
        // Aggressive extras: mitosis + identity + contradiction scan (all best-effort).
        // Cost guard: concepts whose source_count hasn't grown since the last
        // cycle are skipped — no new engrams means no new clusters, identities,
        // or contradictions, so steady-state 24/7 cycles spend ~zero LLM calls.
        let candidates = self.fetch_mitosis_candidates(10).await.unwrap_or_default();
        let mut mitosis_children = 0u64;
        let mut identities_created = 0u64;
        let mut skipped_unchanged = 0u64;
        for cand in &candidates {
            {
                let seen = self.seen_source_counts.lock().await;
                if seen.get(&cand.id).copied().unwrap_or(-1) >= cand.source_count {
                    skipped_unchanged += 1;
                    continue;
                }
            }
            // Mitosis splitting if splitter attached.
            if let Some(splitter) = &self.mitosis {
                match splitter
                    .split_concept(&self.storage, cand.id, &cand.name, 3, 5)
                    .await
                {
                    Ok(r) => mitosis_children += r.children_created,
                    Err(e) => {
                        mnemos_telemetry::global().record(
                            "mnemos-cli",
                            "consolidate_aggressive.mitosis",
                            false,
                            &e.to_string(),
                        );
                    }
                }
            }
            // Identity crystallization: once per concept per daemon lifetime
            // (no duplicate traits when a concept stays overloaded).
            if self.crystallized.lock().await.insert(cand.id) {
                if let Ok(identity_id) = self.crystallize_identity(cand).await {
                    // Link concept -> identity if we created one.
                    let _ = self.link_defines(cand.id, identity_id).await;
                    identities_created += 1;
                }
            }
            // Contradiction scan if detector attached.
            if let Some(detector) = &self.detector {
                if let Err(e) = detector.scan_concept(&self.storage, cand.id).await {
                    mnemos_telemetry::global().record(
                        "mnemos-cli",
                        "consolidate_aggressive.contradiction",
                        false,
                        &e.to_string(),
                    );
                } else {
                    // Re-count contradictions after scan for report.
                    if let Ok(stats) = self.stats().await {
                        report.contradictions_linked = stats.contradictions;
                    }
                }
            }
            // Remember this count so unchanged concepts skip LLM work next cycle.
            self.seen_source_counts
                .lock()
                .await
                .insert(cand.id, cand.source_count);
        }
        mnemos_telemetry::global().record(
            "mnemos-cli",
            "consolidate_aggressive",
            true,
            &format!(
                "candidates={} mitosis_children={} identities={} skipped_unchanged={}",
                candidates.len(),
                mitosis_children,
                identities_created,
                skipped_unchanged,
            ),
        );
        Ok(report)
    }

    async fn fetch_mitosis_candidates(
        &self,
        min_source_count: i64,
    ) -> Result<Vec<ConceptCandidate>> {
        let request = get_mitosis_candidates_cli(min_source_count)
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        Ok(response_rows_concept(&response, "concepts"))
    }

    async fn crystallize_identity(&self, cand: &ConceptCandidate) -> Result<u64> {
        let trait_name = cand.name.clone();
        let value = (0.5 + cand.confidence * 0.5).clamp(0.0, 1.0);
        let stability: f64 = 0.6;
        let last_updated = chrono::Utc::now().to_rfc3339();
        let request = create_identity(trait_name, value, stability, last_updated)
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        parse_node_id(&response)
    }

    async fn link_defines(&self, concept_id: u64, identity_id: u64) -> Result<()> {
        let cid = i64::try_from(concept_id)
            .map_err(|_| MnemosError::Storage(format!("concept id overflow: {concept_id}")))?;
        let iid = i64::try_from(identity_id)
            .map_err(|_| MnemosError::Storage(format!("identity id overflow: {identity_id}")))?;
        let request = connect_defines_edge(cid, iid).map_err(|e| MnemosError::Storage(e.to_string()))?;
        let _: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Create all ten indexes the engine needs (one-time / upgrade setup).
    ///
    /// Idempotent server-side (`create_index_if_not_exists`). Requests are
    /// sent sequentially because this SDK has no batch-wide index call. A
    /// vector-index failure is fatal — recall cannot work without it — while
    /// other failures are collected so the remaining indexes still get a
    /// chance to be created.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] naming the failed index when a vector
    /// index fails, or listing every non-vector index that failed.
    pub async fn ensure_indexes(&self, dim: std::num::NonZeroUsize) -> Result<IndexReport> {
        let start = std::time::Instant::now();
        let mut report = IndexReport {
            version: INDEX_VERSION,
            created: Vec::new(),
            present: Vec::new(),
        };
        let mut failures: Vec<String> = Vec::new();

        for (spec, name) in index_specs(dim) {
            let is_vector = matches!(&spec, IndexSpec::NodeVector { .. });
            let request = create_index_request(spec, name);
            let response: serde_json::Value = match self
                .storage
                .client()
                .query(request)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    let detail = format!("{name}: {error}");
                    if is_vector {
                        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                        mnemos_telemetry::global().record_with_latency(
                            "mnemos-cli",
                            "ensure_indexes",
                            false,
                            &detail,
                            ms,
                        );
                        return Err(MnemosError::Storage(format!(
                            "index setup failed for {detail}; recall cannot work without the vector index"
                        )));
                    }
                    failures.push(detail);
                    continue;
                }
            };
            if index_was_present(&response) {
                report.present.push(name.to_string());
            } else {
                report.created.push(name.to_string());
            }
        }

        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        if failures.is_empty() {
            mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "ensure_indexes",
                true,
                &format!("dim={dim}"),
                ms,
            );
            Ok(report)
        } else {
            let detail = failures.join("; ");
            mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "ensure_indexes",
                false,
                &detail,
                ms,
            );
            Err(MnemosError::Storage(format!(
                "index setup failed for: {detail}"
            )))
        }
    }

    /// Thin wrapper around [`Cli::ensure_indexes`], kept for the `/setup`
    /// HTTP route and the `engram setup` command.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when `dimension` is 0 or index setup
    /// fails.
    pub async fn setup_vector_index(&self, dimension: usize) -> Result<String> {
        let start = std::time::Instant::now();
        let dim = match std::num::NonZeroUsize::new(dimension) {
            Some(dim) => dim,
            None => {
                let error = format!("dimension must be > 0: {dimension}");
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-cli",
                    "setup_vector_index",
                    false,
                    &error,
                    0,
                );
                return Err(MnemosError::Storage(error));
            }
        };
        match self.ensure_indexes(dim).await {
            Ok(report) => {
                let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-cli",
                    "setup_vector_index",
                    true,
                    &format!("dimension={dimension}"),
                    ms,
                );
                Ok(format!(
                    "indexes v{} (dim {dimension}): created=[{}] present=[{}]",
                    report.version,
                    report.created.join(", "),
                    report.present.join(", "),
                ))
            }
            Err(error) => {
                let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                mnemos_telemetry::global().record_with_latency(
                    "mnemos-cli",
                    "setup_vector_index",
                    false,
                    &error.to_string(),
                    ms,
                );
                Err(error)
            }
        }
    }

    /// Aggregate node counts via the single [`get_memory_stats`] query
    /// against the facade's own [`Storage`] handle.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when the query fails to build or
    /// the `HelixDB` request fails.
    pub async fn stats(&self) -> Result<MemoryStats> {
        let start = std::time::Instant::now();
        let request = get_memory_stats().map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let stats = MemoryStats {
            total_engrams: count_binding(&response, "engrams"),
            contradictions: count_binding(&response, "contradicted"),
            concepts: count_binding(&response, "concepts"),
            identities: count_binding(&response, "identities"),
        };
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        mnemos_telemetry::global().record_with_latency("mnemos-cli", "stats", true, &format!("engrams={} concepts={}", stats.total_engrams, stats.concepts), ms);
        mnemos_telemetry::global().record_system_stats(serde_json::to_value(&stats).unwrap_or_default());
        Ok(stats)
    }
}

/// Extract one `.count()` binding as `u64`.
///
/// Tolerates the scalar arriving bare (`{"engrams": 5}`), wrapped in a
/// single-element array, or nested under a `"count"` key; anything else
/// (missing, null, multi-row arrays) falls back to the array length or `0`
/// so stats never fail on response-shape drift.
fn count_binding(response: &serde_json::Value, key: &str) -> u64 {
    count_value(response.get(key).unwrap_or(&serde_json::Value::Null))
}

/// Coerce one count-shaped JSON value to `u64`.
fn count_value(value: &serde_json::Value) -> u64 {
    match value {
        serde_json::Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().and_then(|i| u64::try_from(i).ok()))
            .unwrap_or(0),
        serde_json::Value::Array(items) => match items.as_slice() {
            [] => 0,
            [single] => count_value(single),
            many => u64::try_from(many.len()).unwrap_or(0),
        },
        serde_json::Value::Object(map) => map.get("count").map_or(0, count_value),
        _ => 0,
    }
}

/// `MNEMOS_SEQ_FLAT=1` restores the old flat annotation shape. Parsed once
/// per render by the caller; the pipeline never sees this flag.
fn seq_flat_enabled() -> bool {
    let value = std::env::var("MNEMOS_SEQ_FLAT").unwrap_or_default();
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Render order straight from a surfaced row: no storage read, no walk.
/// `flattened` uses the legacy `[sequential: pos head prev next]` text shape;
/// prev/next are not on the row, so they show as `-`.
fn render_row_annotation(r: &ResonanceResult, flattened: bool) -> Option<String> {
    let pos = r.seq_pos?;
    let head = r
        .seq_head
        .map_or_else(|| "-".to_string(), |id| id.to_string());
    if flattened {
        return Some(format!(
            "[sequential: pos={pos} head={head} prev=- next=-]\n"
        ));
    }
    let chunk = r
        .chunk_ord
        .map(|ord| format!(" chunk_ord={ord}"))
        .unwrap_or_default();
    Some(format!(
        "[sequential: pos={pos} head={head}{chunk}]\n"
    ))
}

/// Legacy annotation from the existing head walk (prev/next are available
/// there, unlike on a modern row).
fn render_legacy_annotation(seq: &SequenceInfo) -> String {
    format!(
        "[sequential: pos={} head={} prev={} next={}]\n",
        seq.position,
        seq.head_id.map_or("-".to_string(), |id| id.to_string()),
        seq.prev_id.map_or("-".to_string(), |id| id.to_string()),
        if seq.next_ids.is_empty() {
            "-".to_string()
        } else {
            seq.next_ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        }
    )
}

#[derive(Debug, Clone, serde::Deserialize)]
struct FeedRow {
    #[serde(rename = "$id", default)]
    id: Option<EngramId>,
    #[serde(default)]
    episode_raw: String,
    #[serde(default)]
    chunk_ord: Option<i64>,
    #[serde(default)]
    seq_pos: Option<i64>,
}

/// Parse and order a `get_document_chunks` response. Rows with a sentinel
/// (`-1`) chunk order are not chunks and are skipped.
fn parse_feed_chunks(response: &serde_json::Value) -> Vec<FeedChunk> {
    let rows: &[serde_json::Value] = match response.get("chunks") {
        Some(serde_json::Value::Array(items)) => items,
        Some(item) if item.is_object() => std::slice::from_ref(item),
        _ => return Vec::new(),
    };
    let mut chunks: Vec<FeedChunk> = rows
        .iter()
        .filter_map(|item| serde_json::from_value::<FeedRow>(item.clone()).ok())
        .filter_map(|row| {
            let chunk_ord = row.chunk_ord.filter(|ord| *ord >= 0)?;
            Some(FeedChunk {
                engram_id: row.id?,
                episode_raw: row.episode_raw,
                chunk_ord,
                seq_pos: row.seq_pos.filter(|pos| *pos >= 0),
            })
        })
        .collect();
    chunks.sort_by_key(|chunk| chunk.chunk_ord);
    chunks
}

/// HelixDB projects node ids as `$id`; the core types call the same field
/// `id`. Copy it across before deserializing a typed row.
fn projected_row(row: &serde_json::Value) -> serde_json::Value {
    let mut row = row.clone();
    if let Some(id) = row.get("$id").cloned() {
        if let Some(map) = row.as_object_mut() {
            map.insert("id".to_string(), id);
        }
    }
    row
}

/// Rows projected by a domain query (a single object counts as one row).
fn response_rows(response: &serde_json::Value, key: &str) -> Vec<serde_json::Value> {
    match response.get(key) {
        Some(serde_json::Value::Array(items)) => items.clone(),
        Some(item) if item.is_object() => vec![item.clone()],
        _ => Vec::new(),
    }
}

fn parse_domains(response: &serde_json::Value) -> Vec<Domain> {
    response_rows(response, "domains")
        .iter()
        .filter_map(|row| serde_json::from_value::<Domain>(projected_row(row)).ok())
        .collect()
}

fn parse_domain(response: &serde_json::Value) -> Option<Domain> {
    let row = response.get("domain")?;
    let row = match row {
        serde_json::Value::Array(items) => items.first()?.clone(),
        other => other.clone(),
    };
    serde_json::from_value::<Domain>(projected_row(&row)).ok()
}

fn parse_domain_policy(response: &serde_json::Value) -> Option<DomainPolicy> {
    let row = response.get("policy")?;
    let row = match row {
        serde_json::Value::Array(items) => items.first()?.clone(),
        other => other.clone(),
    };
    serde_json::from_value::<DomainPolicy>(projected_row(&row)).ok()
}

fn parse_domain_reviews(response: &serde_json::Value) -> Vec<DomainReview> {
    let preview_len = 80;
    response_rows(response, "engrams")
        .iter()
        .filter_map(|row| {
            let id = row
                .get("$id")
                .or_else(|| row.get("id"))
                .and_then(json_id)?;
            let raw = row
                .get("episode_raw")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            Some(DomainReview {
                engram_id: id,
                best_guess: row
                    .get("domain")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                confidence: None,
                preview: raw.chars().take(preview_len).collect(),
            })
        })
        .collect()
}

/// A stored policy, or the documented defaults when none exists yet.
fn policy_or_default(policy: Option<DomainPolicy>, domain: &str) -> DomainPolicy {
    policy.unwrap_or_else(|| DomainPolicy {
        id: None,
        domain: domain.to_string(),
        tau_relevance: 0.7,
        tau_abstain: 0.3,
        tau_route_in: DEFAULT_TAU_ROUTE_IN,
        tau_route_out: DEFAULT_TAU_ROUTE_OUT,
        sample_count: 0,
        rewarded: 0,
        unrewarded: 0,
        updated_at: rfc3339_now(),
    })
}

/// Missing `chunk_ord` values in `0..next_ord`, in ascending order.
fn ord_gaps(chunk_ords: &[i64], next_ord: i64) -> Vec<i64> {
    if next_ord <= 0 {
        return Vec::new();
    }
    (0..next_ord).filter(|ord| !chunk_ords.contains(ord)).collect()
}

/// Crash-resume reconciliation: when the linked chunk list is longer than the
/// maintained `chunk_count`, the tail write was lost — trust the list and
/// advance past its highest ord. Otherwise the maintained counter wins.
fn reconcile_next_ord(chunk_count: i64, next_ord: i64, chunk_ords: &[i64]) -> i64 {
    let observed = i64::try_from(chunk_ords.len()).unwrap_or(i64::MAX);
    if observed <= chunk_count {
        return next_ord;
    }
    chunk_ords
        .iter()
        .copied()
        .max()
        .map_or(next_ord, |ord| ord.saturating_add(1))
        .max(next_ord)
}

/// Scalar columns read for `document info`.
#[derive(Debug, Clone)]
struct DocumentProps {
    title: String,
    chunk_count: i64,
    next_ord: i64,
    tail_id: Option<u64>,
    domain: String,
}

/// Parse one `get_document_props` response; `None` means no such document.
fn parse_document_props(response: &serde_json::Value) -> Option<DocumentProps> {
    let row = match response.get("document") {
        Some(serde_json::Value::Array(items)) => items.first()?,
        Some(row) if row.is_object() => row,
        _ => return None,
    };
    let text = |key: &str| {
        row.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let number = |key: &str| {
        row.get(key)
            .and_then(|value| {
                value
                    .as_i64()
                    .or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok()))
            })
            .unwrap_or(0)
    };
    let tail_id = row
        .get("tail_id")
        .and_then(serde_json::Value::as_i64)
        .filter(|id| *id >= 0)
        .and_then(|id| u64::try_from(id).ok());
    let domain = text("domain");
    Some(DocumentProps {
        title: text("title"),
        chunk_count: number("chunk_count"),
        next_ord: number("next_ord"),
        tail_id,
        domain: if domain.is_empty() {
            mnemos_core::shared_domain()
        } else {
            domain
        },
    })
}

#[derive(Debug, Clone, serde::Deserialize)]
struct ConceptCandidate {
    #[serde(rename = "$id")]
    id: u64,
    name: String,
    #[serde(default)]
    confidence: f64,
    #[serde(default)]
    source_count: i64,
}

fn response_rows_concept(response: &serde_json::Value, key: &str) -> Vec<ConceptCandidate> {
    match response.get(key) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|item| serde_json::from_value(item.clone()).ok())
            .collect(),
        Some(item) if item.is_object() => serde_json::from_value(item.clone())
            .ok()
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

fn json_id(value: &serde_json::Value) -> Option<u64> {
    if let Some(id) = value.as_u64() {
        return Some(id);
    }
    if let Some(id) = value.as_i64() {
        return u64::try_from(id).ok();
    }
    if let Some(text) = value.as_str() {
        return text.parse::<u64>().ok();
    }
    None
}

fn parse_node_id(response: &serde_json::Value) -> Result<u64> {
    if let Some(id) = response.get("$id").and_then(json_id) {
        return Ok(id);
    }
    if let Some(id) = response.get("id").and_then(json_id) {
        return Ok(id);
    }
    if let Some(object) = response.as_object() {
        for value in object.values() {
            if let Some(id) = value.get("$id").and_then(json_id) {
                return Ok(id);
            }
            if let Some(items) = value.as_array() {
                for item in items {
                    if let Some(id) = item.get("$id").and_then(json_id) {
                        return Ok(id);
                    }
                }
            }
        }
    }
    Err(MnemosError::Storage(format!(
        "response missing node $id: {response}"
    )))
}

/// Convert a public `u64` id to the `i64` the `#[query]` macro accepts.
fn to_i64(id: u64, what: &str) -> Result<i64> {
    i64::try_from(id).map_err(|_| MnemosError::Storage(format!("{what} overflow: {id}")))
}

fn storage_error<E: std::fmt::Display>(error: E) -> MnemosError {
    MnemosError::Storage(error.to_string())
}

/// The only edge labels the link/unlink commands may write. Every constant
/// comes from `mnemos_core::edges`; typos elsewhere are invisible until a
/// traversal silently returns nothing, so this is the only allow-list.
pub fn link_labels() -> &'static [&'static str] {
    &[
        mnemos_core::edges::ATTACHED_TO,
        mnemos_core::edges::RELATED_TO,
        mnemos_core::edges::SUPERSEDES,
        mnemos_core::edges::REFERENCES,
    ]
}

/// The raw edge projection plus the properties the dedupe check needs.
#[derive(Debug, Clone, serde::Deserialize)]
struct EdgeRow {
    #[serde(rename = "$id", default)]
    edge_id: i64,
    #[serde(rename = "$from", default)]
    from: i64,
    #[serde(rename = "$to", default)]
    to: i64,
    #[serde(rename = "$label", default)]
    label: String,
    #[serde(default)]
    caption: String,
    #[serde(default)]
    ord: i64,
}

fn parse_edge_rows(response: &serde_json::Value, key: &str) -> Vec<EdgeRow> {
    match response.get(key) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|item| serde_json::from_value(item.clone()).ok())
            .collect(),
        Some(item) if item.is_object() => serde_json::from_value(item.clone())
            .ok()
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// Next order value for one source + label. Empty means the first edge is 0.
fn next_ord(ords: &[i64]) -> i64 {
    ords.iter()
        .copied()
        .max()
        .unwrap_or(-1)
        .saturating_add(1)
}

fn response_ids(response: &serde_json::Value, key: &str) -> Vec<u64> {
    match response.get(key) {
        Some(serde_json::Value::Array(items)) => items.iter().filter_map(json_id).collect(),
        Some(item) => json_id(item).into_iter().collect(),
        None => Vec::new(),
    }
}

fn response_strings(response: &serde_json::Value, key: &str) -> Vec<String> {
    let value = response.get(key).unwrap_or(&serde_json::Value::Null);
    let values: Vec<&serde_json::Value> = match value {
        serde_json::Value::Array(items) => items.iter().collect(),
        single => vec![single],
    };
    values
        .into_iter()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_string)
        .collect()
}

fn parse_sha(response: &serde_json::Value) -> Option<String> {
    let binding = response.get("artifact")?;
    let item = match binding {
        serde_json::Value::Array(items) => items.first()?,
        single => single,
    };
    item.get("sha256")?.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use mnemos_core::{ConsolidationConfig, ExtractedConcept, StimulationConfig};
    use mnemos_edge_weights::EdgeWeights;
    use mnemos_embedding_trait::EmbeddingProvider;
    use mnemos_ml_trait::{ConceptExtractor, EmotionalTagger, ImportanceScorer};
    use mnemos_stimulation::StimulationEngine;
    use serde_json::json;

    #[test]
    fn next_ord_appends_after_the_highest_existing_order() {
        assert_eq!(next_ord(&[]), 0);
        assert_eq!(next_ord(&[0, 1, 5]), 6);
        assert_eq!(next_ord(&[-4, -2]), -1);
    }

    #[test]
    fn edge_rows_read_projected_ids_labels_and_caption() {
        let response = json!({"out": [
            {"$id": 9, "$from": 1, "$to": 2, "$label": "AttachedTo", "caption": "Fig 1", "ord": 3},
            {"$id": 10, "$from": 1, "$to": 2, "$label": "AttachedTo", "caption": "Fig 6", "ord": 4}
        ], "in": []});
        let rows = parse_edge_rows(&response, "out");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].edge_id, 9);
        assert_eq!(rows[1].caption, "Fig 6");
        assert_eq!(rows[1].ord, 4);
        assert!(parse_edge_rows(&response, "in").is_empty());
    }

    #[test]
    fn mutation_queries_build_without_a_db() {
        let read = list_edges_for(1).expect("list_edges_for builds");
        assert!(matches!(
            read.request_type(),
            helix_db::QueryRequestType::Read
        ));
        let write = link_attached_to(1, 2, "Fig 1".to_string(), 3).expect("link builds");
        assert!(matches!(
            write.request_type(),
            helix_db::QueryRequestType::Write
        ));
        let drop = drop_node(1).expect("drop_node builds");
        assert!(matches!(
            drop.request_type(),
            helix_db::QueryRequestType::Write
        ));
    }

    #[test]
    fn link_labels_are_all_from_mnemos_core_edges() {
        assert_eq!(
            link_labels(),
            &[
                mnemos_core::edges::ATTACHED_TO,
                mnemos_core::edges::RELATED_TO,
                mnemos_core::edges::SUPERSEDES,
                mnemos_core::edges::REFERENCES,
            ]
        );
    }

    #[test]
    fn parse_sha_accepts_bare_and_array_bindings() {
        let sha = "ab".repeat(32);
        assert_eq!(
            parse_sha(&json!({"artifact": [{"sha256": sha.clone()}]})),
            Some(sha)
        );
        assert_eq!(parse_sha(&json!({})), None);
    }

    struct MockTagger;
    struct MockScorer;
    struct MockExtractor;
    struct MockEmbedder;

    #[async_trait]
    impl EmotionalTagger for MockTagger {
        async fn tag(&self, _text: &str) -> Result<f64> {
            Ok(0.25)
        }
    }

    #[async_trait]
    impl ImportanceScorer for MockScorer {
        async fn score(&self, _text: &str) -> Result<f64> {
            Ok(0.8)
        }
    }

    #[async_trait]
    impl ConceptExtractor for MockExtractor {
        async fn extract(&self, _text: &str) -> Result<Vec<ExtractedConcept>> {
            Ok(vec![ExtractedConcept {
                name: "sky".to_string(),
                confidence: 0.9,
            }])
        }
    }

    #[async_trait]
    impl EmbeddingProvider for MockEmbedder {
        async fn embed(&self, _text: &str) -> Result<Vec<f32>> {
            Ok(vec![0.1; 8])
        }
    }

    /// Build a facade over mock providers. `Storage::new` performs no
    /// network I/O, so this is a pure constructor with no live DB.
    fn test_cli() -> Cli {
        let ingestion = IngestionPipeline::new(
            Box::new(MockTagger),
            Box::new(MockScorer),
            Box::new(MockExtractor),
            Box::new(MockEmbedder),
            Storage::new("http://localhost:6969", "mnemos").expect("storage builds"),
        );
        let retrieval = RetrievalPipeline::new(
            Storage::new("http://localhost:6969", "mnemos").expect("storage builds"),
            StimulationEngine::new(StimulationConfig::default(), EdgeWeights::defaults()),
            EdgeWeights::defaults(),
            Box::new(MockEmbedder),
        );
        let consolidation = ConsolidationPipeline::new(
            Storage::new("http://localhost:6969", "mnemos").expect("storage builds"),
            ConsolidationConfig::default(),
        );
        Cli::new(
            ingestion,
            retrieval,
            consolidation,
            Storage::new("http://localhost:6969", "mnemos").expect("storage builds"),
        )
    }

    #[test]
    fn constructs_with_mock_providers_without_db() {
        let _cli = test_cli();
    }

    #[test]
    fn memory_stats_query_builds() {
        // No live DB: proves the #[query] wiring (name + read kind).
        let request = get_memory_stats().expect("stats query builds");
        assert_eq!(request.query_name(), Some("get_memory_stats"));
        assert!(matches!(
            request.request_type(),
            helix_db::QueryRequestType::Read
        ));
    }

    #[test]
    fn ten_index_specs_are_ordered_and_unique() {
        let dim = std::num::NonZeroUsize::new(384).expect("384 is nonzero");
        let specs = index_specs(dim);
        let names: Vec<&'static str> = specs.iter().map(|(_, name)| *name).collect();
        assert_eq!(
            names,
            vec![
                "Engram.embedding",
                "Engram.domain",
                "Engram.document_id",
                "Engram.seq_ord",
                "Artifact.embedding",
                "Artifact.description",
                "Artifact.sha256",
                "Artifact.domain",
                "Concept.name",
                "Concept.domain",
            ]
        );
        assert_eq!(names.len(), 10);
        let mut seen = std::collections::HashSet::new();
        for name in names {
            assert!(seen.insert(name), "duplicate index name: {name}");
        }
        let vector_count = specs
            .iter()
            .filter(|(spec, _)| matches!(spec, IndexSpec::NodeVector { .. }))
            .count();
        assert_eq!(vector_count, 2);
    }

    #[test]
    fn create_index_request_builds_named_write_request() {
        let dim = std::num::NonZeroUsize::new(384).expect("384 is nonzero");
        for (spec, name) in index_specs(dim) {
            let request = create_index_request(spec, name);
            assert_eq!(request.query_name(), Some(name));
            assert!(matches!(
                request.request_type(),
                helix_db::QueryRequestType::Write
            ));
        }
    }

    #[test]
    fn index_was_present_reads_ddl_receipt() {
        let active = json!({"index": {"kind": "already_active", "index_id": "1", "generation": "1"}});
        assert!(index_was_present(&active));
        let accepted = json!({"index": {"kind": "accepted", "operation_id": "07070707-0707-0707-0707-070707070707", "index_id": "1", "generation": "1"}});
        assert!(!index_was_present(&accepted));
        assert!(!index_was_present(&json!({"index": {"unknown": true}})));
    }

    #[test]
    fn count_binding_handles_response_shapes() {
        assert_eq!(count_binding(&json!({"engrams": 5}), "engrams"), 5);
        assert_eq!(count_binding(&json!({"engrams": [7]}), "engrams"), 7);
        assert_eq!(
            count_binding(&json!({"engrams": [{"count": 3}]}), "engrams"),
            3
        );
        assert_eq!(
            count_binding(&json!({"engrams": {"count": 4}}), "engrams"),
            4
        );
        assert_eq!(count_binding(&json!({}), "engrams"), 0);
        assert_eq!(count_binding(&json!({"engrams": null}), "engrams"), 0);
    }

    fn order_result(
        seq_pos: Option<i64>,
        seq_head: Option<EngramId>,
        chunk_ord: Option<i64>,
    ) -> ResonanceResult {
        ResonanceResult {
            engram_id: 7,
            resonance_score: 0.9,
            episode_raw: "episode".to_string(),
            emotional_charge: 0.0,
            importance_score: 0.5,
            identity_alignment: 1.0,
            semantic_sim: 0.9,
            recency_weight: 1.0,
            reward_score: 0.0,
            reward_factor: 1.0,
            seq_head,
            seq_pos,
            document_id: None,
            chunk_ord,
            domain: None,
            artifacts: Vec::new(),
            documents: Vec::new(),
        }
    }

    #[test]
    fn row_annotation_renders_from_row_without_a_walk() {
        let modern = order_result(Some(3), Some(1), Some(4));
        let text = render_row_annotation(&modern, false).expect("modern row annotates");
        assert_eq!(text, "[sequential: pos=3 head=1 chunk_ord=4]\n");

        // The flat compat shape drops row-only extras and keeps old fields.
        let flat = render_row_annotation(&modern, true).expect("flat row annotates");
        assert_eq!(flat, "[sequential: pos=3 head=1 prev=- next=-]\n");

        // A legacy row has no order on the row, so the caller falls back to
        // the walk path instead of rendering a bogus position.
        let legacy = order_result(None, None, None);
        assert!(render_row_annotation(&legacy, false).is_none());
    }

    #[test]
    fn legacy_annotation_keeps_walk_fields() {
        let seq = SequenceInfo {
            sequential: true,
            position: 2,
            head_id: Some(1),
            prev_id: Some(2),
            next_ids: vec![4, 5],
        };
        assert_eq!(
            render_legacy_annotation(&seq),
            "[sequential: pos=2 head=1 prev=2 next=4,5]\n"
        );
    }

    #[test]
    fn feed_rows_sorted_with_sentinels_skipped() {
        let response = json!({"chunks": [
            {"$id": 3, "episode_raw": "third", "chunk_ord": 2, "seq_pos": 2},
            {"$id": 1, "episode_raw": "first", "chunk_ord": 0, "seq_pos": 0},
            {"$id": 2, "episode_raw": "not a chunk", "chunk_ord": -1, "seq_pos": -1}
        ]});
        let chunks = parse_feed_chunks(&response);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].chunk_ord, 0);
        assert_eq!(chunks[0].seq_pos, Some(0));
        assert_eq!(chunks[1].engram_id, 3);
        assert_eq!(chunks[1].chunk_ord, 2);
    }

    #[test]
    fn ord_gaps_finds_holes_but_not_beyond_next_ord() {
        assert_eq!(ord_gaps(&[0, 1, 3], 4), vec![2]);
        assert!(ord_gaps(&[0, 1, 2], 3).is_empty());
        assert!(ord_gaps(&[], 0).is_empty());
        // An ord at or past next_ord is not a "gap" inside 0..next_ord.
        assert_eq!(ord_gaps(&[0, 5], 2), vec![1]);
    }

    #[test]
    fn next_ord_reconciles_when_list_outgrows_counter() {
        // Stale counter after a lost tail write: trust the three linked rows.
        assert_eq!(reconcile_next_ord(2, 2, &[0, 1, 2]), 3);
        // A gap still advances past the highest observed ord.
        assert_eq!(reconcile_next_ord(2, 2, &[0, 1, 3]), 4);
        // Healthy counter: keep the maintained value.
        assert_eq!(reconcile_next_ord(3, 3, &[0, 1, 2]), 3);
    }

    #[test]
    fn document_info_query_builds_and_props_parse() {
        let request = get_document_props(41).expect("props query builds");
        assert_eq!(request.query_name(), Some("get_document_props"));
        assert!(matches!(
            request.request_type(),
            helix_db::QueryRequestType::Read
        ));

        let response = json!({"document": [{
            "$id": 41,
            "title": "Paper",
            "domain": "ml",
            "source_artifact": -1,
            "chunk_count": 2,
            "next_ord": 2,
            "tail_id": -1,
            "created_at": "t0",
            "updated_at": "t1"
        }]});
        let props = parse_document_props(&response).expect("props parse");
        assert_eq!(props.title, "Paper");
        assert_eq!(props.domain, "ml");
        assert_eq!(props.chunk_count, 2);
        assert_eq!(props.tail_id, None);
        assert!(parse_document_props(&json!({"document": []})).is_none());
    }

    #[tokio::test]
    #[ignore = "needs live HelixDB at http://localhost:6969"]
    async fn live_ingest_roundtrip() {
        let cli = test_cli();
        let _id = cli.ingest("The sky is blue.").await.expect("ingest");
    }

    #[tokio::test]
    #[ignore = "needs live HelixDB at http://localhost:6969"]
    async fn live_recall_and_reward() {
        let cli = test_cli();
        let results = cli.recall("blue sky", 5).await.expect("recall");
        assert!(results.len() <= 5);
        cli.reward(&[0.5; 8], 1.0).await.expect("explicit reward");
        cli.reward(&[], 1.0).await.expect("fallback reward");
    }

    #[tokio::test]
    #[ignore = "needs live HelixDB at http://localhost:6969"]
    async fn live_consolidate_reports() {
        let cli = test_cli();
        let report = cli.consolidate().await.expect("consolidate");
        assert_eq!(report.contradictions_linked, 0);
    }

    #[tokio::test]
    #[ignore = "needs live HelixDB at http://localhost:6969"]
    async fn live_stats_counts() {
        let cli = test_cli();
        let stats = cli.stats().await.expect("stats");
        let _ = stats.total_engrams;
    }
}
