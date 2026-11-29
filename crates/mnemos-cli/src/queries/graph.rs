use helix_db::dsl::prelude::*;

// ---------------------------------------------------------------------------
// Graph mutation queries (WP-05). Kept here, alongside `connect_defines_edge`:
// every other mutation `#[query]` in the workspace lives in the crate that
// owns the facade, and splitting these into `mnemos-storage` would separate
// one concern across two crates.
// ---------------------------------------------------------------------------

/// Set an Engram's domain.
#[query]
pub(crate) fn set_engram_domain(engram_id: i64, domain: String) {
    let _ = (&engram_id, &domain);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("domain", domain),
        )
        .returning(["updated"])
}

/// The label of one node, so `engram update <id>` can find its target type.
#[query]
pub(crate) fn get_node_labels(node_id: i64) {
    let _ = &node_id;
    read_batch()
        .var_as("labels", g().n(NodeRef::param("node_id")).label())
        .returning(["labels"])
}

/// Create an `AttachedTo` edge. The caption lives on the edge, not the file.
#[query]
pub(crate) fn link_attached_to(from_id: i64, to_id: i64, caption: String, ord: i64) {
    let _ = (&from_id, &to_id, &caption, &ord);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "AttachedTo",
                NodeRef::param("to_id"),
                vec![("caption", caption), ("ord", ord)],
            ),
        )
        .returning(["edge"])
}

/// Drop every `AttachedTo` edge from `from_id` to `to_id`.
#[query]
pub(crate) fn unlink_attached_to(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "AttachedTo"),
        )
        .returning(["dropped"])
}

/// Create a `RelatedTo` edge with its learned confidence.
#[query]
pub(crate) fn link_related_to(from_id: i64, to_id: i64, confidence: f64) {
    let _ = (&from_id, &to_id, &confidence);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "RelatedTo",
                NodeRef::param("to_id"),
                vec![("confidence", confidence)],
            ),
        )
        .returning(["edge"])
}

/// Drop every `RelatedTo` edge from `from_id` to `to_id`.
#[query]
pub(crate) fn unlink_related_to(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "RelatedTo"),
        )
        .returning(["dropped"])
}

/// Create a `Supersedes` edge (new content replaces old).
#[query]
pub(crate) fn link_supersedes(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "Supersedes",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Drop every `Supersedes` edge from `from_id` to `to_id`.
#[query]
pub(crate) fn unlink_supersedes(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "Supersedes"),
        )
        .returning(["dropped"])
}

/// Create a `References` edge.
#[query]
pub(crate) fn link_references(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "References",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Drop every `References` edge from `from_id` to `to_id`.
#[query]
pub(crate) fn unlink_references(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "References"),
        )
        .returning(["dropped"])
}

/// Create an `InDomain` edge after an update rewrites a node's domain.
#[query]
pub(crate) fn link_in_domain(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "InDomain",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Drop one edge by its own id — the only way to distinguish two `AttachedTo`
/// edges between the same pair of nodes.
#[query]
pub(crate) fn unlink_edge_by_id(edge_id: i64) {
    let _ = &edge_id;
    write_batch()
        .var_as("dropped", g().drop_edge_by_id(EdgeRef::param("edge_id")))
        .returning(["dropped"])
}

/// Drop every edge of any label from `from_id` to `to_id`.
// Kept as a primitive for callers that need an unlabeled sweep; the façade
// currently routes drops through the label-specific queries.
#[allow(dead_code)]
#[query]
pub(crate) fn drop_edge_to(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge(NodeRef::param("to_id")),
        )
        .returning(["dropped"])
}

/// Delete a node and (by cascade) every incident edge.
#[query]
pub(crate) fn drop_node(node_id: i64) {
    let _ = &node_id;
    write_batch()
        .var_as("deleted", g().n(NodeRef::param("node_id")).drop())
        .returning(["deleted"])
}

/// Project both directions of a node's edges. `edge_properties()` supplies
/// `$id`, `$from`, `$to`, and `$label` plus the edge's own properties
/// (`caption`, `ord`, `confidence`).
#[query]
pub(crate) fn list_edges_for(node_id: i64) {
    let _ = &node_id;
    read_batch()
        .var_as(
            "out",
            g().n(NodeRef::param("node_id"))
                .out_e(None::<String>)
                .edge_properties(),
        )
        .var_as(
            "in",
            g().n(NodeRef::param("node_id"))
                .in_e(None::<String>)
                .edge_properties(),
        )
        .returning(["out", "in"])
}
