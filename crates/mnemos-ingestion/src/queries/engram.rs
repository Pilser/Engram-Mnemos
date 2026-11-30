use helix_db::dsl::prelude::*;

/// Create the full `Engram` node: all scalar properties plus the embedding
/// vector stored directly on the node.
///
/// Order/membership sentinels: `seq_head`, `seq_pos`, `seq_ord`, `document_id`
/// and `chunk_ord` use `-1` for "absent" (never `0`: node id 0 and chunk 0 are
/// real), and `domain` uses `""`. Readers map the sentinels back to `None`.
/// `seq_ord` is written with the sentinel here and set to the assigned node id
/// by `set_engram_seq_ord` in the same ingest (ids are monotonic, so no max
/// scan is needed).
#[query]
pub(crate) fn create_full_engram(
    episode_raw: String,
    emotional_charge: f64,
    importance_score: f64,
    embedding: Vec<f32>,
    timestamp: String,
    engram_type: String,
    activation_count: i64,
    contradiction_flag: bool,
    decay_rate: f64,
    compression_level: i64,
    seq_head: i64,
    seq_pos: i64,
    seq_ord: i64,
    document_id: i64,
    chunk_ord: i64,
    domain: String,
) {
    write_batch()
        .var_as(
            "engram",
            g().add_n(
                "Engram",
                vec![
                    ("episode_raw", episode_raw),
                    ("emotional_charge", emotional_charge),
                    ("importance_score", importance_score),
                    ("embedding", embedding),
                    ("timestamp", timestamp),
                    ("engram_type", engram_type),
                    ("activation_count", activation_count),
                    ("contradiction_flag", contradiction_flag),
                    ("decay_rate", decay_rate),
                    ("compression_level", compression_level),
                    ("seq_head", seq_head),
                    ("seq_pos", seq_pos),
                    ("seq_ord", seq_ord),
                    ("document_id", document_id),
                    ("chunk_ord", chunk_ord),
                    ("domain", domain),
                ],
            ),
        )
        .returning(["engram"])
}

/// Read the order state of a predecessor so a chained ingest can extend the
/// chain with one point read instead of a scan.
#[query]
pub(crate) fn get_seq_state(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "prev",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id",
                "seq_head",
                "seq_pos",
                "seq_ord",
                "document_id",
                "domain",
            ])),
        )
        .returning(["prev"])
}

/// Vector search for dedupe candidates, filtered to one domain afterwards.
///
/// The predicate is **not** pushed into the vector search. `where_(...)` on
/// `vector_search_nodes_with` makes the engine return nothing at all, and the
/// caller treats an empty candidate list as "this memory is new" — so every
/// ingest looked unique and dedupe never fired (five identical statements
/// produced five engrams). Recall's query has the same note: no predicate can
/// be pushed into the vector index, so oversample and filter below.
///
/// The domain is therefore selected as a field and filtered in Rust by
/// [`crate::dedupe::candidates`]; `k` is widened by the caller's pool for that.
#[query]
pub(crate) fn search_engrams_in_domain(query_embedding: Vec<f32>, k: i64) {
    read_batch()
        .var_as(
            "candidates",
            g()
                .vector_search_nodes_with("Engram", "embedding", query_embedding, k, None)
                .value_map(Some(vec![
                    "$id",
                    "$distance",
                    "episode_raw",
                    "domain",
                    "activation_count",
                ])),
        )
        .returning(["candidates"])
}

/// Read one engram's activation before a dedupe bump.
#[query]
pub(crate) fn get_engram_activation(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id"))
                .value_map(Some(vec!["$id", "activation_count"])),
        )
        .returning(["engram"])
}

/// Write back one engram's activation after a dedupe bump.
#[query]
pub(crate) fn set_engram_activation(engram_id: i64, activation_count: i64) {
    let _ = &engram_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("activation_count", activation_count),
        )
        .returning(["updated"])
}

/// Set `seq_ord` to the assigned (monotonic) node id.
#[query]
pub(crate) fn set_engram_seq_ord(engram_id: i64, seq_ord: i64) {
    let _ = &engram_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("seq_ord", seq_ord),
        )
        .returning(["updated"])
}
