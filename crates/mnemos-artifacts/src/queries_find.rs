use helix_db::dsl::prelude::*;

// ---------------------------------------------------------------------------
// Read-only discovery queries. One function per static label/property shape.
// ---------------------------------------------------------------------------

/// BM25 text search over `Artifact.description`. `$score` is the virtual
/// BM25 score; it is normalised in `crate::find` before any fusion.
#[query]
pub(crate) fn search_artifacts_text(query: String, k: i64) {
    let _ = &query;
    let _ = &k;
    read_batch()
        .var_as(
            "hits",
            g()
                .text_search_nodes_with("Artifact", "description", query, k, None)
                .value_map(Some(vec![
                    "$id",
                    "$score",
                    "title",
                    "description",
                    "kind",
                    "domain",
                    "sha256",
                ])),
        )
        .returning(["hits"])
}

/// Cosine vector search over `Artifact.embedding`. `$distance` is consumed
/// only as a rank signal — it is never compared with a raw BM25 number.
#[query]
pub(crate) fn search_artifacts_vector(query_embedding: Vec<f32>, k: i64) {
    let _ = &query_embedding;
    let _ = &k;
    read_batch()
        .var_as(
            "hits",
            g()
                .vector_search_nodes_with("Artifact", "embedding", query_embedding, k, None)
                .value_map(Some(vec![
                    "$id",
                    "$distance",
                    "title",
                    "description",
                    "kind",
                    "domain",
                    "sha256",
                ])),
        )
        .returning(["hits"])
}

/// Artifacts attached to surfaced engrams, with the edge's caption/ord.
///
/// `NodeRef::param` accepts a list of ids, so this is one batched read. The
/// response rows do not carry the origin engram id; callers that need the
/// pairing pass one id per call (see `ArtifactRegistry::artifacts_for`).
#[query]
pub(crate) fn artifacts_for_engrams(engram_ids: Vec<i64>) {
    let _ = &engram_ids;
    read_batch()
        .var_as(
            "artifacts",
            g()
                .n(NodeRef::param("engram_ids"))
                .in_(Some("AttachedTo"))
                .value_map(Some(vec![
                    "$id",
                    "title",
                    "kind",
                    "mime",
                    "size_bytes",
                    "ord",
                    "caption",
                ])),
        )
        .returning(["artifacts"])
}
