use crate::seq::SEQ_ABSENT;
use helix_db::dsl::prelude::*;

// ---------------------------------------------------------------------------
// Document queries (WP-09). Engram stores the chunks an agent already read;
// there is no parser, chunker or `--index` flag in this crate.
// ---------------------------------------------------------------------------

/// Create an empty `Document`. `source_artifact` and `tail_id` use the
/// [`SEQ_ABSENT`] sentinel for "absent"; `updated_at` starts at `created_at`.
#[query]
pub(crate) fn create_document(
    title: String,
    description: String,
    domain: String,
    source_artifact: i64,
    created_at: String,
) {
    let _ = (&title, &description, &domain, &source_artifact, &created_at);
    write_batch()
        .var_as(
            "document",
            g().add_n(
                "Document",
                vec![
                    ("title", title),
                    ("description", description),
                    ("domain", domain),
                    ("source_artifact", source_artifact),
                    ("chunk_count", Expr::val(0_i64)),
                    ("next_ord", Expr::val(0_i64)),
                    ("tail_id", Expr::val(SEQ_ABSENT)),
                    ("created_at", created_at.clone()),
                    ("updated_at", created_at),
                ],
            ),
        )
        .returning(["document"])
}

/// Read every `Document` property for `document info`.
#[query]
pub(crate) fn get_document(document_id: i64) {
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

/// Advance a document's tail after a successful append.
#[query]
pub(crate) fn set_document_tail(
    document_id: i64,
    tail_id: i64,
    next_ord: i64,
    chunk_count: i64,
    updated_at: String,
) {
    let _ = (&document_id, &tail_id, &next_ord, &chunk_count, &updated_at);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("document_id"))
                .set_property("tail_id", tail_id)
                .set_property("next_ord", next_ord)
                .set_property("chunk_count", chunk_count)
                .set_property("updated_at", updated_at),
        )
        .returning(["updated"])
}

/// Document → Engram, with `chunk_ord` duplicated on the edge so a `HasChunk`
/// traversal is sortable without a second projection.
#[query]
pub(crate) fn connect_has_chunk(document_id: i64, engram_id: i64, chunk_ord: i64) {
    let _ = (&document_id, &engram_id, &chunk_ord);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("document_id")).add_e(
                "HasChunk",
                NodeRef::param("engram_id"),
                vec![("chunk_ord", chunk_ord)],
            ),
        )
        .returning(["edge"])
}

/// Engram → Document, the inverse of [`connect_has_chunk`].
#[query]
pub(crate) fn connect_chunk_of(engram_id: i64, document_id: i64, chunk_ord: i64) {
    let _ = (&engram_id, &document_id, &chunk_ord);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("engram_id")).add_e(
                "ChunkOf",
                NodeRef::param("document_id"),
                vec![("chunk_ord", chunk_ord)],
            ),
        )
        .returning(["edge"])
}

/// A document's chunks via `HasChunk`, bounded by `limit`.
#[query]
pub(crate) fn list_chunks(document_id: i64, limit: i64) {
    let _ = (&document_id, &limit);
    read_batch()
        .var_as(
            "chunks",
            g().n(NodeRef::param("document_id"))
                .out_e(Some(mnemos_core::edges::HAS_CHUNK))
                .out_n()
                .limit(limit)
                .value_map(Some(vec!["$id", "chunk_ord"])),
        )
        .returning(["chunks"])
}

/// Artifact → Engram with the caption and chunk ord on the edge (mirrors
/// `mnemos-artifacts::connect_attached_to`; ingestion cannot depend on that
/// crate, so the same static label gets its own query here).
#[query]
pub(crate) fn connect_attached_to(artifact_id: i64, engram_id: i64, caption: String, ord: i64) {
    let _ = (&artifact_id, &engram_id, &caption, &ord);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("artifact_id")).add_e(
                "AttachedTo",
                NodeRef::param("engram_id"),
                vec![("caption", caption), ("ord", ord)],
            ),
        )
        .returning(["edge"])
}
