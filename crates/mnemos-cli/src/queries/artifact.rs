use helix_db::dsl::prelude::*;

/// Set an Artifact's title. One write, one property.
#[query]
pub(crate) fn set_artifact_title(artifact_id: i64, title: String) {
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
pub(crate) fn set_artifact_description(artifact_id: i64, description: String) {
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
pub(crate) fn set_artifact_domain(artifact_id: i64, domain: String) {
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
pub(crate) fn set_artifact_tags(artifact_id: i64, tags: Vec<String>) {
    let _ = (&artifact_id, &tags);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("artifact_id"))
                .set_property("tags", tags),
        )
        .returning(["updated"])
}

/// Count Artifact nodes sharing one content hash, before any node is deleted.
#[query]
pub(crate) fn count_artifacts_by_sha(sha: String) {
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
pub(crate) fn get_artifact_sha(artifact_id: i64) {
    let _ = &artifact_id;
    read_batch()
        .var_as(
            "artifact",
            g().n(NodeRef::param("artifact_id"))
                .value_map(Some(vec!["sha256"])),
        )
        .returning(["artifact"])
}
