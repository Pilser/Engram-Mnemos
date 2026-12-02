use helix_db::dsl::prelude::*;

// ---------------------------------------------------------------------------
// Queries — one function per static label/property shape.
// ---------------------------------------------------------------------------

/// All metadata fields of an `Artifact` node. `document_id` uses `-1` for
/// absent because `Option<u64>` is not a `#[query]` parameter type.
#[query]
pub(crate) fn create_artifact(
    sha256: String,
    storage: String,
    locator: String,
    size_bytes: i64,
    mime: String,
    kind: String,
    title: String,
    description: String,
    tags: Vec<String>,
    document_id: i64,
    domain: String,
    embedding: Vec<f32>,
    created_at: String,
    source_uri: String,
) {
    let _ = &sha256;
    let _ = &storage;
    let _ = &locator;
    let _ = &size_bytes;
    let _ = &mime;
    let _ = &kind;
    let _ = &title;
    let _ = &description;
    let _ = &tags;
    let _ = &document_id;
    let _ = &domain;
    let _ = &embedding;
    let _ = &created_at;
    let _ = &source_uri;
    write_batch()
        .var_as(
            "artifact",
            g().add_n(
                "Artifact",
                vec![
                    ("sha256", sha256),
                    ("storage", storage),
                    ("locator", locator),
                    ("size_bytes", size_bytes),
                    ("mime", mime),
                    ("kind", kind),
                    ("title", title),
                    ("description", description),
                    ("tags", tags),
                    ("document_id", document_id),
                    ("domain", domain),
                    ("embedding", embedding),
                    ("created_at", created_at),
                    ("source_uri", source_uri),
                ],
            ),
        )
        .returning(["artifact"])
}

#[query]
pub(crate) fn get_artifact(artifact_id: i64) {
    let _ = &artifact_id;
    read_batch()
        .var_as(
            "artifact",
            g().n(NodeRef::param("artifact_id")).value_map(Some(vec![
                "$id",
                "sha256",
                "storage",
                "locator",
                "size_bytes",
                "mime",
                "kind",
                "title",
                "description",
                "tags",
                "document_id",
                "domain",
                "embedding",
                "created_at",
                "source_uri",
            ])),
        )
        .returning(["artifact"])
}

#[query]
pub(crate) fn get_artifact_by_sha(sha256: String) {
    let _ = &sha256;
    read_batch()
        .var_as(
            "artifact",
            g().n_with_label_where("Artifact", SourcePredicate::eq("sha256", sha256))
                .limit(1_i64)
                .value_map(Some(vec!["$id", "sha256", "kind", "title"])),
        )
        .returning(["artifact"])
}

/// `storage=url` / `storage=file` dedupe key.
#[query]
pub(crate) fn get_artifact_by_locator(locator: String) {
    let _ = &locator;
    read_batch()
        .var_as(
            "artifact",
            g().n_with_label_where("Artifact", SourcePredicate::eq("locator", locator))
                .limit(1_i64)
                .value_map(Some(vec!["$id", "locator", "kind", "title"])),
        )
        .returning(["artifact"])
}

/// Resolve a domain slug to its `Domain` node id (empty when absent).
#[query]
pub(crate) fn get_domain_id(name: String) {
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

/// From the engram, traverse incoming `AttachedTo` edges to the artifacts.
#[query]
pub(crate) fn list_artifacts_for_engram(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "artifacts",
            g().n(NodeRef::param("engram_id"))
                .in_(Some("AttachedTo"))
                .value_map(Some(vec![
                    "$id",
                    "sha256",
                    "storage",
                    "locator",
                    "size_bytes",
                    "mime",
                    "kind",
                    "title",
                    "description",
                    "tags",
                    "document_id",
                    "domain",
                    "embedding",
                    "created_at",
                    "source_uri",
                ])),
        )
        .returning(["artifacts"])
}

/// Engrams pointing at one artifact through `AttachedTo` edges (the reverse
/// direction of [`list_artifacts_for_engram`]). Static label, no caller text
/// in the traversal.
#[query]
pub(crate) fn list_engrams_for_artifact(artifact_id: i64) {
    let _ = &artifact_id;
    read_batch()
        .var_as(
            "engrams",
            g().n(NodeRef::param("artifact_id"))
                .out(Some("AttachedTo"))
                .id(),
        )
        .returning(["engrams"])
}

/// Caption and ordinal live on the edge, allowing one file to be "Figure 1"
/// in one chunk and "Figure A" in another.
#[query]
pub(crate) fn connect_attached_to(artifact_id: i64, engram_id: i64, caption: String, ord: i64) {
    let _ = &artifact_id;
    let _ = &engram_id;
    let _ = &caption;
    let _ = &ord;
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("artifact_id")).add_e(
                "AttachedTo",
                NodeRef::param("engram_id"),
                vec![("caption".to_string(), caption), ("ord".to_string(), ord)],
            ),
        )
        .returning(["edge"])
}

#[query]
pub(crate) fn connect_in_domain(artifact_id: i64, domain_id: i64) {
    let _ = &artifact_id;
    let _ = &domain_id;
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("artifact_id")).add_e(
                "InDomain",
                NodeRef::param("domain_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

#[query]
pub(crate) fn connect_supersedes(new_id: i64, old_id: i64) {
    let _ = &new_id;
    let _ = &old_id;
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("new_id")).add_e(
                "Supersedes",
                NodeRef::param("old_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

#[query]
pub(crate) fn count_artifacts_by_sha(sha256: String) {
    let _ = &sha256;
    read_batch()
        .var_as(
            "count",
            g().n_with_label_where("Artifact", SourcePredicate::eq("sha256", sha256))
                .count(),
        )
        .returning(["count"])
}
