use helix_db::dsl::prelude::*;

/// Fetch direct `TemporalSequence` successors of an engram.
#[query]
pub(crate) fn get_temporal_next(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "next",
            g().n(NodeRef::param("engram_id"))
                .out(Some("TemporalSequence"))
                .id(),
        )
        .returning(["next"])
}

/// Fetch direct `TemporalSequence` predecessors of an engram.
#[query]
pub(crate) fn get_temporal_prev(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "prev",
            g().n(NodeRef::param("engram_id"))
                .in_(Some("TemporalSequence"))
                .id(),
        )
        .returning(["prev"])
}

/// Successors with their on-node order fields.
///
/// `out_e(...).out_n()` lands back on nodes, so the projection reads the
/// node's own `seq_pos` / `seq_ord` (the authority for readers) while the wave
/// keeps using the edge property. `out_e` yields `OnEdges`, `out_n` returns
/// `OnNodes` (helix-ast `traversal.rs`:1942/2362).
#[query]
pub(crate) fn get_temporal_next_pos(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "next",
            g().n(NodeRef::param("engram_id"))
                .out_e(Some("TemporalSequence"))
                .out_n()
                .value_map(Some(vec!["$id", "seq_pos", "seq_ord"])),
        )
        .returning(["next"])
}

/// Predecessors with their on-node order fields (see `get_temporal_next_pos`).
///
/// `in_e` yields the incoming edges; `in_n` resolves each edge to its SOURCE
/// node (the predecessor). `out_n` would resolve to the target — this node
/// itself — so it is deliberately not used here (helix-ast `traversal.rs`:2362
/// `out_n` = target, `:2367` `in_n` = source; the vendor's own
/// "incoming_source" fixture uses `in_e(...).in_n()`).
#[query]
pub(crate) fn get_temporal_prev_pos(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "prev",
            g().n(NodeRef::param("engram_id"))
                .in_e(Some("TemporalSequence"))
                .in_n()
                .value_map(Some(vec!["$id", "seq_pos", "seq_ord"])),
        )
        .returning(["prev"])
}

/// One engram's stored order/membership fields (absent on legacy rows).
#[query]
pub(crate) fn get_order_state(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id",
                "seq_head",
                "seq_pos",
                "seq_ord",
                "document_id",
                "chunk_ord",
                "domain",
            ])),
        )
        .returning(["engram"])
}
