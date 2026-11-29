use helix_db::dsl::prelude::*;

use mnemos_core::DOMAIN_UNSORTED;

/// Resolve a domain slug to its `Domain` node id (empty when absent).
#[query]
pub(crate) fn get_domain_id(name: String) {
    let _ = &name;
    read_batch()
        .var_as(
            "domain",
            g().n_with_label("Domain")
                .where_(Predicate::eq("name", name))
                .id(),
        )
        .returning(["domain"])
}

// ---------------------------------------------------------------------------
// Domain CRUD (WP-10). New mechanical queries only; existing graph mutations
// above are untouched.
// ---------------------------------------------------------------------------

/// Create one `Domain` node. `parent` is `""` for a top-level domain.
#[query]
pub(crate) fn create_domain(name: String, description: String, parent: String, quarantine: bool, created_at: String) {
    let _ = (&name, &parent, &quarantine);
    write_batch()
        .var_as(
            "domain",
            g().add_n(
                "Domain",
                vec![
                    ("name", name),
                    ("description", description),
                    ("parent", parent),
                    ("quarantine", quarantine),
                    ("created_at", created_at),
                ],
            ),
        )
        .returning(["domain"])
}

/// Resolve a domain slug to its full node.
#[query]
pub(crate) fn get_domain_by_name(name: String) {
    let _ = &name;
    read_batch()
        .var_as(
            "domain",
            g().n_with_label_where("Domain", Predicate::eq("name", name))
                .limit(1_i64)
                .value_map(Some(vec![
                    "$id",
                    "name",
                    "description",
                    "parent",
                    "quarantine",
                    "created_at",
                ])),
        )
        .returning(["domain"])
}

/// Every registered domain (the CLI filters `--quarantined` locally).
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

/// Quarantine a registered domain (excluded from default recall/find).
#[query]
pub(crate) fn set_domain_quarantine(name: String, quarantine: bool) {
    let _ = (&name, &quarantine);
    write_batch()
        .var_as(
            "domain",
            g().n_with_label_where("Domain", Predicate::eq("name", name))
                .set_property("quarantine", quarantine),
        )
        .returning(["domain"])
}

/// Read one `DomainPolicy` (thresholds + counters).
#[query]
pub(crate) fn get_domain_policy(domain: String) {
    let _ = &domain;
    read_batch()
        .var_as(
            "policy",
            g().n_with_label_where("DomainPolicy", Predicate::eq("domain", domain))
                .limit(1_i64)
                .value_map(Some(vec![
                    "$id",
                    "domain",
                    "tau_relevance",
                    "tau_abstain",
                    "tau_route_in",
                    "tau_route_out",
                    "sample_count",
                    "rewarded",
                    "unrewarded",
                    "updated_at",
                ])),
        )
        .returning(["policy"])
}

/// Store a new `DomainPolicy` with counters at zero.
#[query]
pub(crate) fn create_domain_policy(
    domain: String,
    tau_relevance: f64,
    tau_abstain: f64,
    tau_route_in: f64,
    tau_route_out: f64,
    updated_at: String,
) {
    let _ = (&domain, &tau_relevance, &tau_abstain, &tau_route_in, &tau_route_out);
    write_batch()
        .var_as(
            "policy",
            g().add_n(
                "DomainPolicy",
                vec![
                    ("domain", domain),
                    ("tau_relevance", tau_relevance),
                    ("tau_abstain", tau_abstain),
                    ("tau_route_in", tau_route_in),
                    ("tau_route_out", tau_route_out),
                    ("sample_count", Expr::val(0_i64)),
                    ("rewarded", Expr::val(0_i64)),
                    ("unrewarded", Expr::val(0_i64)),
                    ("updated_at", updated_at),
                ],
            ),
        )
        .returning(["policy"])
}

/// Update a stored policy's routing thresholds.
#[query]
pub(crate) fn set_domain_policy_routes(domain: String, tau_route_in: f64, tau_route_out: f64, updated_at: String) {
    let _ = (&domain, &tau_route_in, &tau_route_out);
    write_batch()
        .var_as(
            "policy",
            g().n_with_label_where("DomainPolicy", Predicate::eq("domain", domain))
                .set_property("tau_route_in", tau_route_in)
                .set_property("tau_route_out", tau_route_out)
                .set_property("updated_at", updated_at),
        )
        .returning(["policy"])
}

/// Engrams in the quarantine bucket, for `domain review`.
#[query]
pub(crate) fn list_unsorted_engrams(limit: i64) {
    let _ = &limit;
    read_batch()
        .var_as(
            "engrams",
            g().n_with_label_where("Engram", Predicate::eq("domain", DOMAIN_UNSORTED))
                .limit(limit)
                .value_map(Some(vec!["$id", "episode_raw", "domain"])),
        )
        .returning(["engrams"])
}

/// Move an engram AND all incident edges into a new domain in one write
/// batch. A node in the target domain with edges still tagged `unsorted`
/// recreates the leakage this work order removes, so node + outgoing edges +
/// incoming edges are rewritten together.
#[query]
pub(crate) fn promote_engram_domain(engram_id: i64, domain: String) {
    let _ = (&engram_id, &domain);
    write_batch()
        .var_as(
            "node",
            g().n(NodeRef::param("engram_id"))
                .set_property("domain", domain.clone()),
        )
        .var_as(
            "out_edges",
            g().n(NodeRef::param("engram_id"))
                .out_e(None::<String>)
                .set_property("domain", domain.clone()),
        )
        .var_as(
            "in_edges",
            g().n(NodeRef::param("engram_id"))
                .in_e(None::<String>)
                .set_property("domain", domain),
        )
        .returning(["node", "out_edges", "in_edges"])
}
