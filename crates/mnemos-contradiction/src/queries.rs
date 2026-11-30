//! HelixDB `#[query]` builders for contradiction write-back.
//!
//! Params are `Expr` inside the body, so each parameter ident is referenced
//! with `let _ = &param;` to satisfy the macro's unused-ident check.

use helix_db::dsl::prelude::*;

/// Fetch engrams recalling a concept, with the fields the embedding filter
/// needs: `$id`, `episode_raw`, and the on-node `embedding` vector.
#[query]
pub(crate) fn engrams_recalling_concept(concept_id: i64) -> ReadBatch {
    // `concept_id` binds via `NodeRef::param("concept_id")` below; the
    // macro's `Expr` binding is only referenced here to silence
    // `unused_variables`.
    let _ = &concept_id;
    read_batch()
        .var_as(
            "engrams",
            g().n(NodeRef::param("concept_id"))
                .in_(Some("Recalls"))
                .value_map(Some(vec![
                    "$id",
                    "episode_raw",
                    "emotional_charge",
                    "embedding",
                ])),
        )
        .returning(["engrams"])
}

/// Create a `Contradicts` edge from one engram to another.
///
/// Edge labels are static AST strings, so the label is baked in (cf.
/// `mnemos-ingestion`'s per-label `connect_*_edge` fns).
#[query]
pub(crate) fn connect_contradicts_edge(from_id: i64, to_id: i64) -> WriteBatch {
    // See `engrams_recalling_concept` for why these bindings are referenced.
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "Contradicts",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Set `contradiction_flag = true` on one engram.
#[query]
pub(crate) fn set_contradiction_flag(engram_id: i64) -> WriteBatch {
    // See `engrams_recalling_concept` for why this binding is referenced.
    let _ = &engram_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("contradiction_flag", true),
        )
        .returning(["updated"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_builders_produce_typed_requests() {
        let req = engrams_recalling_concept(7).expect("builds");
        assert_eq!(req.query_name(), Some("engrams_recalling_concept"));
        assert!(matches!(
            req.request_type(),
            helix_db::QueryRequestType::Read
        ));

        let req = connect_contradicts_edge(1, 2).expect("builds");
        assert_eq!(req.query_name(), Some("connect_contradicts_edge"));
        assert!(matches!(
            req.request_type(),
            helix_db::QueryRequestType::Write
        ));

        let req = set_contradiction_flag(3).expect("builds");
        assert_eq!(req.query_name(), Some("set_contradiction_flag"));
        assert!(matches!(
            req.request_type(),
            helix_db::QueryRequestType::Write
        ));
    }
}
