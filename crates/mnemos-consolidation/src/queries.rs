//! HelixDB `#[query]` builders for the consolidation sweeps.
//!
//! Params are `Expr` inside the body, so literals sharing a `vec!` with a
//! param are wrapped in `Expr::val(...)`, and every param is referenced with
//! `let _ = &param;` to satisfy the macro's unused-ident check.

use helix_db::dsl::prelude::*;

/// Fetch raw engrams (`compression_level == 0`) for the unscoped decay check.
/// Kept separate from the domain-scoped query so an unscoped sweep issues
/// exactly the request it always did.
#[query]
pub(crate) fn get_engrams_for_decay_check() -> ReadBatch {
    read_batch()
        .var_as(
            "engrams",
            g().n_with_label("Engram")
                .where_(Predicate::eq("compression_level", 0_i64))
                .value_map(Some(vec![
                    "$id",
                    "decay_rate",
                    "activation_count",
                    "timestamp",
                    "importance_score",
                    "episode_raw",
                ])),
        )
        .returning(["engrams"])
}

/// Fetch raw engrams in one domain for the decay check.
#[query]
pub(crate) fn get_engrams_for_decay_check_in_domain(domain: String) -> ReadBatch {
    let _ = &domain;
    read_batch()
        .var_as(
            "engrams",
            g().n_with_label("Engram")
                .where_(Predicate::and(vec![
                    Predicate::eq("compression_level", Expr::val(0_i64)),
                    Predicate::eq("domain", domain),
                ]))
                .value_map(Some(vec![
                    "$id",
                    "decay_rate",
                    "activation_count",
                    "timestamp",
                    "importance_score",
                    "episode_raw",
                    "domain",
                ])),
        )
        .returning(["engrams"])
}

/// Delete an engram (prune path).
#[query]
pub(crate) fn prune_engram(engram_id: i64) -> WriteBatch {
    // Reference the ident so the macro-generated binding is used; the value
    // reaches HelixDB as the named param behind `NodeRef::param`.
    let _ = &engram_id;
    write_batch()
        .var_as("pruned", g().n(NodeRef::param("engram_id")).drop())
        .returning(["pruned"])
}

/// Flag an old, low-importance engram for later compaction review.
///
/// Only `compression_level` flips to `1`: `episode_raw` is NOT rewritten,
/// because this crate has no LLM provider to summarise with (BUG-001). The
/// name is kept so the generated query name stays stable; `compressed` in the
/// report counts these flags, not completed summarisations.
#[query]
pub(crate) fn compress_engram(engram_id: i64) -> WriteBatch {
    // See `prune_engram`: keep the macro-generated binding used.
    let _ = &engram_id;
    write_batch()
        .var_as(
            "compressed",
            g().n(NodeRef::param("engram_id"))
                .set_property("compression_level", 1_i64),
        )
        .returning(["compressed"])
}

/// Promote an engram to semantic memory (`engram_type = semantic`,
/// `compression_level = 2` — crystallized).
#[query]
pub(crate) fn promote_to_semantic(engram_id: i64) -> WriteBatch {
    // See `prune_engram`: keep the macro-generated binding used.
    let _ = &engram_id;
    write_batch()
        .var_as(
            "promoted",
            g().n(NodeRef::param("engram_id"))
                .set_property("engram_type", "semantic")
                .set_property("compression_level", 2_i64),
        )
        .returning(["promoted"])
}

/// Fetch concepts recalled by at least `min_engrams` engrams.
#[query]
pub(crate) fn get_mitosis_candidates(min_engrams: i64) -> ReadBatch {
    let _ = &min_engrams;
    read_batch()
        .var_as(
            "concepts",
            g().n_with_label("Concept")
                .where_(Predicate::gte("source_count", min_engrams))
                .value_map(Some(vec!["$id", "name", "source_count"])),
        )
        .returning(["concepts"])
}
