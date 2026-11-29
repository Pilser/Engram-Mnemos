use helix_db::dsl::prelude::*;

/// Create one `Concept` node for an extracted concept.
///
/// `source_count` starts at `0`; the caller bumps it to `1` after linking
/// both edges (see `IngestionPipeline::bump_source_count`), so fresh and
/// reused concepts share one increment path.
#[query]
pub(crate) fn create_concept(
    name: String,
    confidence: f64,
    formation_date: String,
    source_count: i64,
    domain: String,
) {
    let _ = (&name, &domain);
    write_batch()
        .var_as(
            "concept",
            g().add_n(
                "Concept",
                vec![
                    ("name", name),
                    ("confidence", confidence),
                    ("formation_date", formation_date),
                    ("source_count", source_count),
                    ("domain", domain),
                ],
            ),
        )
        .returning(["concept"])
}

/// Look up one `Concept` by `(domain, name)` — the ONLY concept identity.
///
/// DSL methods grep-verified in `helix-ast 0.1.0` (`traversal.rs`):
/// `n_with_label_where` (label + `SourcePredicate`, a `Predicate` alias),
/// `Predicate::and` / `Predicate::eq` (`expr.rs`), `limit`
/// (`i64: Into<StreamBound>`) and a `value_map` projection.
/// `#[query]` params are `i64`, never `u64`.
#[query]
pub(crate) fn get_concept_by_domain_and_name(domain: String, name: String) {
    let _ = (&domain, &name);
    read_batch()
        .var_as(
            "concept",
            g().n_with_label_where(
                "Concept",
                Predicate::and(vec![
                    Predicate::eq("domain", domain),
                    Predicate::eq("name", name),
                ]),
            )
            .limit(1_i64)
            .value_map(Some(vec!["$id", "name", "domain", "source_count"])),
        )
        .returning(["concept"])
}

/// Read back one concept's `source_count` (dedup-increment fallback when
/// the get/create response did not already carry it).
#[query]
pub(crate) fn get_concept_source_count(concept_id: i64) {
    // See `get_engram_activation` in mnemos-retrieval: the binding keeps
    // the macro-generated ident used; the value travels as `NodeRef::param`.
    let _ = &concept_id;
    read_batch()
        .var_as(
            "concept",
            g().n(NodeRef::param("concept_id"))
                .value_map(Some(vec!["$id", "source_count"])),
        )
        .returning(["concept"])
}

/// Write back one concept's `source_count` (dedup increment).
#[query]
pub(crate) fn set_concept_source_count(concept_id: i64, source_count: i64) {
    // See `get_concept_source_count` for the binding note.
    let _ = &concept_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("concept_id"))
                .set_property("source_count", source_count),
        )
        .returning(["updated"])
}
