use helix_db::dsl::prelude::*;

/// Every registered `Domain`, so the batched `domain_route` question can carry
/// the registry's slugs and descriptions (plus `shared`, added by
/// `domain_route_question`). Read-only; quarantine is filtered by the caller.
#[query]
pub(crate) fn list_domains() {
    read_batch()
        .var_as(
            "domains",
            g().n_with_label("Domain").value_map(Some(vec![
                "$id",
                "name",
                "description",
                "parent",
                "quarantine",
                "created_at",
            ])),
        )
        .returning(["domains"])
}
