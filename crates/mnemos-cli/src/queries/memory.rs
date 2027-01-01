use helix_db::dsl::prelude::*;

/// Count `Engram` / `Concept` / `Identity` nodes plus contradicted engrams
/// in a single read batch.
///
/// Every binding ends in the `.count()` terminal, so `HelixDB` returns one
/// scalar per binding under its variable name.
#[query]
pub(crate) fn get_memory_stats() {
    read_batch()
        .var_as("engrams", g().n_with_label("Engram").count())
        .var_as("concepts", g().n_with_label("Concept").count())
        .var_as("identities", g().n_with_label("Identity").count())
        .var_as(
            "contradicted",
            g().n_with_label("Engram")
                .where_(Predicate::eq("contradiction_flag", true))
                .count(),
        )
        .returning(["engrams", "concepts", "identities", "contradicted"])
}

/// Point-read one engram's stored `domain` (for ingest replies that echo
/// where the memory actually landed).
#[query]
pub(crate) fn get_engram_domain(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id"))
                .value_map(Some(vec!["$id", "domain"])),
        )
        .returning(["engram"])
}

/// Fetch concepts with high `source_count` for mitosis splitting.
#[query]
pub(crate) fn get_mitosis_candidates_cli(min_source_count: i64) {
    let _ = &min_source_count;
    read_batch()
        .var_as(
            "concepts",
            g().n_with_label("Concept")
                .where_(Predicate::gte("source_count", min_source_count))
                .value_map(Some(vec!["$id", "name", "source_count"])),
        )
        .returning(["concepts"])
}

/// Fetch concepts that could crystallize into identities (high `source_count`, not yet linked).
#[query]
pub(crate) fn get_concepts_for_identity(min_source_count: i64) {
    let _ = &min_source_count;
    read_batch()
        .var_as(
            "concepts",
            g().n_with_label("Concept")
                .where_(Predicate::gte("source_count", min_source_count))
                .value_map(Some(vec!["$id", "name", "confidence", "source_count"])),
        )
        .returning(["concepts"])
}

/// Create an Identity trait node.
#[query]
pub(crate) fn create_identity(trait_name: String, value: f64, stability: f64, last_updated: String) {
    write_batch()
        .var_as(
            "identity",
            g().add_n(
                "Identity",
                vec![
                    ("trait", trait_name),
                    ("value", value),
                    ("stability", stability),
                    ("last_updated", last_updated),
                ],
            ),
        )
        .returning(["identity"])
}

/// Link Concept -> Identity via Defines edge.
#[query]
pub(crate) fn connect_defines_edge(concept_id: i64, identity_id: i64) {
    let _ = (&concept_id, &identity_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("concept_id")).add_e(
                "Defines",
                NodeRef::param("identity_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}
