use crate::seq::SEQ_ABSENT;
use mnemos_core::{Document, Domain, EngramId, MnemosError};

/// Map any displayable query/client failure into `MnemosError::Storage`.
pub(crate) fn storage_error<E: std::fmt::Display>(error: E) -> MnemosError {
    MnemosError::Storage(error.to_string())
}

/// Convert a node id to the `i64` query param the `#[query]` macro accepts
/// (the macro rejects `u64`; `HelixDB` ids always fit in `i64`).
pub(crate) fn to_i64(id: u64) -> mnemos_core::Result<i64> {
    i64::try_from(id)
        .map_err(|_| MnemosError::Internal(format!("node id overflow: {id}")))
}

/// Clamp an explicit importance override into `[0, 1]`; `NaN` maps to
/// `0.0` (`None` never reaches this helper — it takes the scorer path).
pub(crate) fn clamp_importance(override_score: f64) -> f64 {
    if override_score.is_nan() {
        0.0
    } else {
        override_score.clamp(0.0, 1.0)
    }
}

/// Coerce a JSON id (`u64`, `i64`, or numeric string) to `u64`.
pub(crate) fn json_id(value: &serde_json::Value) -> Option<u64> {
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

/// Extract a created node's id from a `HelixDB` JSON response.
///
/// Handles `{"$id": …}` directly as well as batched shapes like
/// `{"engram": [{"$id": …}]}`, falling back to `"id"` keys.
pub(crate) fn parse_node_id(response: &serde_json::Value) -> mnemos_core::Result<EngramId> {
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
            if let Some(id) = value.get("id").and_then(json_id) {
                return Ok(id);
            }
            if let Some(items) = value.as_array() {
                for item in items {
                    if let Some(id) = item.get("$id").and_then(json_id) {
                        return Ok(id);
                    }
                    if let Some(id) = item.get("id").and_then(json_id) {
                        return Ok(id);
                    }
                }
            }
        }
    }
    if let Some(items) = response.as_array() {
        for item in items {
            if let Some(id) = item.get("$id").and_then(json_id) {
                return Ok(id);
            }
        }
    }
    Err(MnemosError::Storage(format!(
        "response missing node $id: {response}"
    )))
}

/// Coerce an optional JSON integer property, mapping the -1 sentinel to
/// `None`. Real zeroes (`seq_pos = 0`, `chunk_ord = 0`) are preserved.
pub(crate) fn json_optional_i64(value: &serde_json::Value) -> Option<i64> {
    if value.as_i64() == Some(SEQ_ABSENT) {
        return None;
    }
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    value
        .as_u64()
        .and_then(|n| i64::try_from(n).ok())
        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
}

/// Parse one `get_document` row; `None` means the id has no `Document` node.
/// Absent-id properties use the [`SEQ_ABSENT`] sentinel, while real zeroes
/// (`chunk_count = 0`, `next_ord = 0`) are kept.
pub(crate) fn parse_document(response: &serde_json::Value) -> Option<Document> {
    let row = match response.get("document") {
        Some(serde_json::Value::Array(items)) => items.first()?,
        Some(row) if row.is_object() => row,
        _ => return None,
    };
    let text = |key: &str| {
        row.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let number = |key: &str| row.get(key).and_then(json_optional_i64).unwrap_or(0);
    let opt_id = |key: &str| {
        row.get(key)
            .and_then(json_optional_i64)
            .and_then(|value| u64::try_from(value).ok())
    };
    let domain = text("domain");
    Some(Document {
        id: row.get("$id").and_then(json_id),
        title: text("title"),
        description: text("description"),
        domain: if domain.is_empty() {
            mnemos_core::shared_domain()
        } else {
            domain
        },
        source_artifact: opt_id("source_artifact"),
        chunk_count: number("chunk_count"),
        next_ord: number("next_ord"),
        tail_id: opt_id("tail_id"),
        created_at: text("created_at"),
        updated_at: text("updated_at"),
    })
}

/// Parse `list_domains` rows into `Domain` values for the route question's
/// option map. Malformed rows are skipped: a missing option merely narrows the
/// choice, it never blocks the write.
pub(crate) fn parse_domain_rows(response: &serde_json::Value) -> Vec<Domain> {
    let rows: &[serde_json::Value] = match response.get("domains") {
        Some(serde_json::Value::Array(items)) => items,
        Some(row) if row.is_object() => std::slice::from_ref(row),
        _ => return Vec::new(),
    };
    let text = |row: &serde_json::Value, key: &str| {
        row.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    rows.iter()
        .filter_map(|row| {
            let name = text(row, "name");
            if name.is_empty() {
                return None;
            }
            Some(Domain {
                id: row.get("$id").and_then(json_id).or_else(|| row.get("id").and_then(json_id)),
                name,
                description: text(row, "description"),
                parent: row
                    .get("parent")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                embedding: None,
                quarantine: row
                    .get("quarantine")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                created_at: text(row, "created_at"),
            })
        })
        .collect()
}

/// Parse `list_chunks` rows into `(engram_id, chunk_ord)`, skipping absent
/// (`-1`) orders so a sentinel can never become a chain head.
pub(crate) fn parse_chunk_rows(response: &serde_json::Value) -> Vec<(EngramId, i64)> {
    let rows: &[serde_json::Value] = match response.get("chunks") {
        Some(serde_json::Value::Array(items)) => items,
        Some(item) if item.is_object() => std::slice::from_ref(item),
        _ => return Vec::new(),
    };
    rows.iter()
        .filter_map(|row| {
            let id = row.get("$id").and_then(json_id)?;
            let chunk_ord = row.get("chunk_ord").and_then(json_optional_i64)?;
            Some((id, chunk_ord))
        })
        .collect()
}

/// Coerce a JSON `source_count` (`i64`, `u64`, or finite `f64`) to `i64`.
pub(crate) fn json_source_count(value: &serde_json::Value) -> Option<i64> {
    if let Some(count) = value.as_i64() {
        return Some(count);
    }
    if let Some(count) = value.as_u64() {
        return i64::try_from(count).ok();
    }
    if let Some(count) = value.as_f64() {
        if count.is_finite() {
            return Some(count as i64);
        }
    }
    None
}

/// Extract the first `Concept` row (`$id` + optional `source_count`) from a
/// `get_concept_by_domain_and_name` response; `None` means "no such concept".
///
/// Handles `{"concept": [{...}]}`, a bare `{"concept": {...}}` object, and
/// empty/missing/null bindings (→ `None`).
pub(crate) fn parse_concept_lookup(response: &serde_json::Value) -> Option<(EngramId, Option<i64>)> {
    let row = match response.get("concept") {
        Some(serde_json::Value::Array(items)) => items.first()?,
        Some(row) if row.is_object() => row,
        _ => return None,
    };
    let id = row
        .get("$id")
        .and_then(json_id)
        .or_else(|| row.get("id").and_then(json_id))?;
    Some((id, row.get("source_count").and_then(json_source_count)))
}

/// Extract `source_count` from a `get_concept_source_count` (or fresh
/// `create_concept`) response; `None` when the property is absent.
pub(crate) fn parse_source_count(response: &serde_json::Value) -> Option<i64> {
    match response.get("concept") {
        Some(serde_json::Value::Array(items)) => items
            .first()
            .and_then(|row| row.get("source_count"))
            .and_then(json_source_count),
        Some(row) if row.is_object() => {
            row.get("source_count").and_then(json_source_count)
        }
        _ => response
            .get("source_count")
            .and_then(json_source_count),
    }
}

#[cfg(test)]
mod tests;
