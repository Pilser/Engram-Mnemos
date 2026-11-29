use helix_db::dsl::prelude::*;

/// Cognitive chain for one engram: `Engram -Recalls-> Concept -Defines->
/// Identity`, projecting each linked trait's `value` + `stability`.
///
/// Single chained traversal (no intermediate round-trips). Chainability is
/// grep-verified in `helix-ast`'s `traversal.rs`: `Traversal<OnNodes>::out`
/// returns `Traversal<OnNodes>`, so `.out(..).out(..)` chains, and
/// `value_map` is the terminal. Edge labels are static strings baked into
/// the AST (`out` takes `Option<impl Into<String>>`), so `Some("Recalls")` /
/// `Some("Defines")` are used directly; only the node id crosses the query
/// boundary as `i64` (see crate docs).
#[query]
pub(crate) fn engram_identity_traits(engram_id: i64) {
    // `engram_id` binds via `NodeRef::param("engram_id")` below; the macro's
    // `Expr` binding is only referenced here to silence `unused_variables`.
    let _ = &engram_id;
    read_batch()
        .var_as(
            "traits",
            g().n(NodeRef::param("engram_id"))
                .out(Some("Recalls"))
                .out(Some("Defines"))
                .value_map(Some(vec!["value", "stability"])),
        )
        .returning(["traits"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_traits_query_builds_typed_read_request() {
        // No live DB: proves the cognitive-chain #[query] wiring (params,
        // kind, name). Node ids cross the query boundary as i64.
        let req = engram_identity_traits(7).expect("builds");
        assert_eq!(req.query_name(), Some("engram_identity_traits"));
        assert!(matches!(
            req.request_type(),
            helix_db::QueryRequestType::Read
        ));
        let params = req.parameters().expect("parameters present");
        assert!(matches!(
            params.get("engram_id"),
            Some(helix_db::QueryValue::I64(7))
        ));
    }
}
