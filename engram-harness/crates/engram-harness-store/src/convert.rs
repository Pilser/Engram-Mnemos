//! The only place where `turso::Row` values are touched.
//!
//! Every failure is a typed [`StoreError::Decode`], never a panic, and no
//! `turso::` type leaves this module.

use chrono::{DateTime, Utc};
use engram_harness_domain::{validate_external_id, InstanceRow, InstanceState};

use crate::error::StoreError;

// `INSTANCE_COLUMNS` is referenced in the doc comment below as the column
// contract; it is not imported here because `repo` builds the SELECT.

// ---------------------------------------------------------------------------
// Primitive column reads.
// ---------------------------------------------------------------------------

/// A required TEXT column.
pub(crate) fn text(row: &turso::Row, idx: usize) -> Result<String, StoreError> {
    match row.get_value(idx)? {
        turso::Value::Text(value) => Ok(value),
        other => Err(StoreError::Decode(format!(
            "column {idx}: expected TEXT, got {other:?}"
        ))),
    }
}

/// A nullable TEXT column.
pub(crate) fn opt_text(row: &turso::Row, idx: usize) -> Result<Option<String>, StoreError> {
    match row.get_value(idx)? {
        turso::Value::Null => Ok(None),
        turso::Value::Text(value) => Ok(Some(value)),
        other => Err(StoreError::Decode(format!(
            "column {idx}: expected TEXT or NULL, got {other:?}"
        ))),
    }
}

/// A required INTEGER column.
pub(crate) fn integer(row: &turso::Row, idx: usize) -> Result<i64, StoreError> {
    match row.get_value(idx)? {
        turso::Value::Integer(value) => Ok(value),
        other => Err(StoreError::Decode(format!(
            "column {idx}: expected INTEGER, got {other:?}"
        ))),
    }
}

/// A nullable INTEGER column.
pub(crate) fn opt_integer(row: &turso::Row, idx: usize) -> Result<Option<i64>, StoreError> {
    match row.get_value(idx)? {
        turso::Value::Null => Ok(None),
        turso::Value::Integer(value) => Ok(Some(value)),
        other => Err(StoreError::Decode(format!(
            "column {idx}: expected INTEGER or NULL, got {other:?}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Domain value decoding.
// ---------------------------------------------------------------------------

/// Decode a `state` column. The words are `InstanceState::as_str()`.
pub(crate) fn state(word: &str) -> Result<InstanceState, StoreError> {
    match word {
        "creating" => Ok(InstanceState::Creating),
        "running" => Ok(InstanceState::Running),
        "stopping" => Ok(InstanceState::Stopping),
        "starting" => Ok(InstanceState::Starting),
        "failed" => Ok(InstanceState::Failed),
        other => Err(StoreError::Decode(format!("unknown state value {other:?}"))),
    }
}

/// Column order matches [`INSTANCE_COLUMNS`]:
/// `external_id, state, docker_name, created_at, restarts, last_error, exit_code`.
pub(crate) fn decode_instance(row: &turso::Row) -> Result<InstanceRow, StoreError> {
    let raw_id = text(row, 0)?;
    let id = validate_external_id(&raw_id)
        .map_err(|error| StoreError::Decode(format!("invalid external_id: {error}")))?;
    let state = state(&text(row, 1)?)?;
    let docker_name = text(row, 2)?;

    let raw_created = text(row, 3)?;
    let created_at = DateTime::parse_from_rfc3339(&raw_created)
        .map_err(|error| StoreError::Decode(format!("invalid created_at: {error}")))?
        .with_timezone(&Utc);

    let restarts = u32::try_from(integer(row, 4)?)
        .map_err(|_| StoreError::Decode("restarts is out of range for u32".to_owned()))?;
    let last_error = opt_text(row, 5)?;
    let exit_code = opt_integer(row, 6)?;

    Ok(InstanceRow {
        id,
        state,
        docker_name,
        created_at,
        restarts,
        last_error,
        exit_code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_words_round_trip() -> Result<(), StoreError> {
        for value in [
            InstanceState::Creating,
            InstanceState::Running,
            InstanceState::Stopping,
            InstanceState::Starting,
            InstanceState::Failed,
        ] {
            assert_eq!(state(value.as_str())?, value);
        }
        assert!(state("bogus").is_err());
        Ok(())
    }
}
