use helix_db::dsl::prelude::*;

/// Vector search over `Engram.embedding`, projecting every field
/// [`compute_resonance`] needs plus `$id` / `$distance`.
///
/// See the crate docs for why this uses `vector_search_nodes_with` instead
/// of the doc's `g().vector_search_with(...)` spelling.
#[query]
pub(crate) fn search_engrams_full(query_embedding: Vec<f32>, limit: i64) {
    read_batch()
        .var_as(
            "candidates",
            g()
                .vector_search_nodes_with("Engram", "embedding", query_embedding, limit, None)
                .value_map(Some(vec![
                    "$id",
                    "$distance",
                    "episode_raw",
                    "emotional_charge",
                    "importance_score",
                    "decay_rate",
                    "activation_count",
                    "timestamp",
                    "engram_type",
                    "compression_level",
                    "contradiction_flag",
                    "reward_score",
                    "reward_context",
                    "reward_updated_at",
                    "seq_head",
                    "seq_pos",
                    "seq_ord",
                    "document_id",
                    "chunk_ord",
                    "domain",
                ])),
        )
        .returning(["candidates"])
}

/// Read back one engram's `activation_count` (recall activation bump).
#[query]
pub(crate) fn get_engram_activation(engram_id: i64) {
    // `engram_id` binds via `NodeRef::param("engram_id")` below; the macro's
    // `Expr` binding is only referenced here to silence `unused_variables`.
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id"))
                .value_map(Some(vec!["$id", "activation_count"])),
        )
        .returning(["engram"])
}

/// Read one full engram row (wave-merge phase of `recall_stimulated`).
///
/// Projects every field [`compute_resonance_with_alignment`] needs so
/// wave-discovered engrams score with real data, never synthetic placeholders.
#[query]
pub(crate) fn get_engram_full(engram_id: i64) {
    // See `get_engram_activation` for why this binding is referenced.
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id",
                "episode_raw",
                "emotional_charge",
                "importance_score",
                "decay_rate",
                "activation_count",
                "timestamp",
                "engram_type",
                "compression_level",
                "contradiction_flag",
                "reward_score",
                "reward_context",
                "reward_updated_at",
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

/// Write back one engram's `activation_count` (recall activation bump).
#[query]
pub(crate) fn set_engram_activation(engram_id: i64, activation_count: i64) {
    // See `get_engram_activation` for why this binding is referenced.
    let _ = &engram_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("activation_count", activation_count),
        )
        .returning(["updated"])
}

/// Read back one engram's learned reward state.
#[query]
pub(crate) fn get_engram_reward(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id",
                "reward_score",
                "reward_context",
                "reward_updated_at",
            ])),
        )
        .returning(["engram"])
}

/// Write back one engram's learned reward state (score + context + time).
#[query]
pub(crate) fn set_engram_reward(
    engram_id: i64,
    reward_score: f64,
    reward_context: Vec<f32>,
    reward_updated_at: String,
) {
    let _ = (&engram_id, &reward_score);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("reward_score", reward_score)
                .set_property("reward_context", reward_context)
                .set_property("reward_updated_at", reward_updated_at),
        )
        .returning(["updated"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_query_builds_typed_read_request() {
        // No live DB: proves the #[query] wiring (params, kind, name).
        let req = search_engrams_full(vec![0.1, 0.2], 5).expect("builds");
        assert_eq!(req.query_name(), Some("search_engrams_full"));
        assert!(matches!(
            req.request_type(),
            helix_db::QueryRequestType::Read
        ));
        let params = req.parameters().expect("parameters present");
        assert!(matches!(
            params.get("limit"),
            Some(helix_db::QueryValue::I64(5))
        ));
        assert!(matches!(
            params.get("query_embedding"),
            Some(helix_db::QueryValue::Array(v)) if v.len() == 2
        ));
    }
}
