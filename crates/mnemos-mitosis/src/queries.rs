//! HelixDB `#[query]` builders and the shared response/id helpers.
//!
//! Params are `Expr` inside the body, so every ident is referenced with
//! `let _ = &param;` to satisfy the macro's unused-ident check.

use helix_db::dsl::prelude::*;
use mnemos_core::{EngramId, MnemosError, Result};
use serde::Deserialize;

// ---------------------------------------------------------------------------
// HelixDB queries
// ---------------------------------------------------------------------------

/// Fetch engrams recalling `concept_id` with embeddings + `episode_raw`.
///
/// Traverses incoming `Recalls` edges from the concept (edge direction is
/// `Engram -Recalls-> Concept`, see `mnemos-ingestion`).
#[query]
pub(crate) fn get_engrams_recalling_concept_with_embeddings(concept_id: i64) {
    let _ = &concept_id;
    read_batch()
        .var_as(
            "engrams",
            g().n(NodeRef::param("concept_id"))
                .in_(Some("Recalls"))
                .value_map(Some(vec!["$id", "episode_raw", "embedding"])),
        )
        .returning(["engrams"])
}

/// Create a child `Concept` with a centroid `embedding`.
#[query]
pub(crate) fn create_child_concept(
    name: String,
    confidence: f64,
    formation_date: String,
    source_count: i64,
    embedding: Vec<f32>,
) {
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
                    ("embedding", embedding),
                ],
            ),
        )
        .returning(["concept"])
}

/// Create a `SpawnedFrom` edge: parent `Concept` → child `Concept`.
#[query]
pub(crate) fn connect_spawned_from_edge(parent_id: i64, child_id: i64) {
    let _ = (&parent_id, &child_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("parent_id")).add_e(
                "SpawnedFrom",
                NodeRef::param("child_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Create a `Recalls` edge: engram → concept.
#[query]
pub(crate) fn connect_recalls_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "Recalls",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Create an `AbstractsTo` edge: engram → concept.
#[query]
pub(crate) fn connect_abstracts_to_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "AbstractsTo",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Drop the `Recalls` edge from `from_id` to `to_id`.
///
/// Grep-verified in `helix-ast 0.1.0/src/traversal.rs`:
/// `drop_edge_labeled(to, label)` on `Traversal<OnNodes, M>`.
#[query]
pub(crate) fn drop_recalls_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "Recalls"),
        )
        .returning(["dropped"])
}

/// Drop the `AbstractsTo` edge from `from_id` to `to_id`.
#[query]
pub(crate) fn drop_abstracts_to_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "dropped",
            g().n(NodeRef::param("from_id"))
                .drop_edge_labeled(NodeRef::param("to_id"), "AbstractsTo"),
        )
        .returning(["dropped"])
}

/// Read back one concept's `source_count`.
#[query]
pub(crate) fn get_concept_source_count(concept_id: i64) {
    let _ = &concept_id;
    read_batch()
        .var_as(
            "concept",
            g().n(NodeRef::param("concept_id"))
                .value_map(Some(vec!["$id", "source_count"])),
        )
        .returning(["concept"])
}

/// Write back one concept's `source_count`.
#[query]
pub(crate) fn set_concept_source_count(concept_id: i64, source_count: i64) {
    let _ = &concept_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("concept_id"))
                .set_property("source_count", source_count),
        )
        .returning(["updated"])
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Map any displayable query/client failure into `MnemosError::Storage`.
pub(crate) fn storage_error<E: std::fmt::Display>(error: E) -> MnemosError {
    MnemosError::Storage(error.to_string())
}

/// Convert a node id to the `i64` query param the `#[query]` macro accepts.
pub(crate) fn to_i64(id: u64) -> Result<i64> {
    i64::try_from(id).map_err(|_| MnemosError::Internal(format!("node id overflow: {id}")))
}

/// Coerce a JSON id (`u64`, `i64`, or numeric string) to `u64`.
fn json_id(value: &serde_json::Value) -> Option<u64> {
    if let Some(id) = value.as_u64() {
        return Some(id);
    }
    if let Some(id) = value.as_i64() {
        return u64::try_from(id).ok();
    }
    if let Some(text) = value.as_str() {
        return text.parse::<u64>().ok();
    }
    None
}

/// Extract a created node's id from a HelixDB JSON response.
pub(crate) fn parse_node_id(response: &serde_json::Value) -> Result<EngramId> {
    if let Some(id) = response.get("$id").and_then(json_id) {
        return Ok(id);
    }
    if let Some(id) = response.get("id").and_then(json_id) {
        return Ok(id);
    }
    if let Some(object) = response.as_object() {
        for value in object.values() {
            if let Some(id) = value.get("$id").and_then(json_id) {
                return Ok(id);
            }
            if let Some(items) = value.as_array() {
                for item in items {
                    if let Some(id) = item.get("$id").and_then(json_id) {
                        return Ok(id);
                    }
                }
            }
        }
    }
    Err(MnemosError::Storage(format!(
        "response missing node $id: {response}"
    )))
}

/// Deserialize the row array under `key` (tolerates a single object, missing,
/// or null bindings by yielding zero or more rows).
pub(crate) fn response_rows<T>(response: &serde_json::Value, key: &str) -> Vec<T>
where
    T: for<'de> Deserialize<'de>,
{
    match response.get(key) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|item| serde_json::from_value(item.clone()).ok())
            .collect(),
        Some(item) if item.is_object() => serde_json::from_value(item.clone())
            .ok()
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_builders_produce_requests() {
        let req = get_engrams_recalling_concept_with_embeddings(7).expect("builds");
        assert_eq!(
            req.query_name(),
            Some("get_engrams_recalling_concept_with_embeddings")
        );
        assert!(matches!(
            req.request_type(),
            helix_db::QueryRequestType::Read
        ));

        let req = create_child_concept(
            "child".to_string(),
            0.8,
            "2026-09-03T00:00:00Z".to_string(),
            5,
            vec![0.1, 0.2],
        )
        .expect("builds");
        assert_eq!(req.query_name(), Some("create_child_concept"));

        let req = connect_spawned_from_edge(1, 2).expect("builds");
        assert_eq!(req.query_name(), Some("connect_spawned_from_edge"));

        let req = drop_recalls_edge(1, 2).expect("builds");
        assert_eq!(req.query_name(), Some("drop_recalls_edge"));

        let req = drop_abstracts_to_edge(1, 2).expect("builds");
        assert_eq!(req.query_name(), Some("drop_abstracts_to_edge"));

        let req = set_concept_source_count(7, 3).expect("builds");
        assert_eq!(req.query_name(), Some("set_concept_source_count"));
        let params = req.parameters().expect("params");
        assert!(matches!(
            params.get("source_count"),
            Some(helix_db::QueryValue::I64(3))
        ));
    }
}
