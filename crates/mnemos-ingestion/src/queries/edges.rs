use crate::parse::{storage_error, to_i64};
use helix_db::dsl::prelude::*;
use mnemos_core::MnemosError;
use mnemos_storage::Storage;

/// Create a `Recalls` edge from an engram to a concept.
///
/// Node refs bind by request-parameter name (`NodeRef::param`); the
/// generated `Expr` bindings are referenced by those names, hence the
/// explicit use below.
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

/// Create an `AbstractsTo` edge from an engram to a concept.
///
/// See [`connect_recalls_edge`] for the parameter-binding note.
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

/// Create a `Reinforces` edge between two engrams.
///
/// Used by ingest dedupe only: reinforcement never deletes or rewrites text.
/// A self-edge records that the surviving engram absorbed another statement.
#[query]
pub(crate) fn connect_reinforces_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "Reinforces",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Create a `TemporalSequence` edge between two engrams (earlier → later).
///
/// This is the sequential/story chain. Edges are property-less today;
/// `pos` grouping is tracked via caller-side `seq_pos` if needed (see
/// `connect_temporal_sequence_edge_with_pos`). The label is queried by
/// `StimulationEngine::neighbors` / `recall_stimulated` wave (`temporal_seq`
/// weight `0.30`).
#[query]
pub(crate) fn connect_temporal_sequence_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "TemporalSequence",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Create a `TemporalSequence` edge with an explicit position number.
///
/// `pos` allows many engrams to share the same logical position before the
/// next position goes down (fan-out at a level). Stored as edge property
/// `"pos"`.
#[query]
pub(crate) fn connect_temporal_sequence_edge_with_pos(from_id: i64, to_id: i64, pos: i64) {
    let _ = (&from_id, &to_id, &pos);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "TemporalSequence",
                NodeRef::param("to_id"),
                vec![("pos".to_string(), pos)],
            ),
        )
        .returning(["edge"])
}

/// Dispatch an engram → concept edge write by label.
///
/// `add_e` labels are static AST strings, so this plain (non-`#[query]`)
/// helper routes to the matching `#[query]` fn. Only `"Recalls"` and
/// `"AbstractsTo"` are supported.
///
/// # Errors
///
/// Returns [`mnemos_core::MnemosError`] on unknown labels, id overflow,
/// or `HelixDB` request failure.
pub(crate) async fn connect_edge(
    storage: &Storage,
    from_id: u64,
    to_id: u64,
    label: &str,
) -> mnemos_core::Result<()> {
    let request = match label {
        "Recalls" => connect_recalls_edge(to_i64(from_id)?, to_i64(to_id)?),
        "AbstractsTo" => connect_abstracts_to_edge(to_i64(from_id)?, to_i64(to_id)?),
        "Reinforces" => connect_reinforces_edge(to_i64(from_id)?, to_i64(to_id)?),
        other => {
            return Err(MnemosError::Internal(format!(
                "unknown edge label: {other}"
            )));
        }
    }
    .map_err(storage_error)?;
    let _: serde_json::Value = storage
        .client()
        .query(request)
        .send()
        .await
        .map_err(storage_error)?;
    Ok(())
}
