use helix_db::dsl::prelude::*;

/// Read a Document's `HasChunk` targets in one ordered pass.
///
/// A `Document` node is created by WP-09; until then an unknown id simply
/// yields no rows (an empty feed, not an error).
#[query]
pub(crate) fn get_document_chunks(document_id: i64) {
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
pub(crate) fn get_document_props(document_id: i64) {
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

/// Set a Document's title.
#[query]
pub(crate) fn set_document_title(document_id: i64, title: String) {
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
pub(crate) fn set_document_description(document_id: i64, description: String) {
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
pub(crate) fn set_document_domain(document_id: i64, domain: String) {
    let _ = (&document_id, &domain);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("document_id"))
                .set_property("domain", domain),
        )
        .returning(["updated"])
}

/// Ids of a Document's `HasChunk` targets, for `forget document --hard`.
#[query]
pub(crate) fn get_document_chunk_ids(document_id: i64) {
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
