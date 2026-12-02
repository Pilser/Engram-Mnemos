use mnemos_core::{Artifact, MnemosError, Result};

/// Coerce a JSON id (`u64`, `i64`, or numeric string) to `u64`.
pub(crate) fn json_id(value: &serde_json::Value) -> Option<u64> {
    if let Some(id) = value.as_u64() {
        return Some(id);
    }
    if let Some(id) = value.as_i64() {
        return u64::try_from(id).ok();
    }
    value.as_str().and_then(|text| text.parse::<u64>().ok())
}

/// First row of one `var_as` binding; tolerates both `{"k": {...}}` and
/// `{"k": [{...}]}` response shapes.
pub(crate) fn first_row<'a>(
    response: &'a serde_json::Value,
    key: &str,
) -> Option<&'a serde_json::Value> {
    let value = response.get(key)?;
    match value {
        serde_json::Value::Array(items) => items.first(),
        serde_json::Value::Null => None,
        other => Some(other),
    }
}

/// Extract a created node's id from a `HelixDB` response.
pub(crate) fn parse_node_id(response: &serde_json::Value) -> Result<u64> {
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
    Err(MnemosError::Storage(format!(
        "response missing node $id: {response}"
    )))
}

/// Coerce an `.id()` traversal binding to a list of node ids.
///
/// Helix returns ids as numbers, numeric strings, `{"$id": …}` objects, or a
/// single value instead of an array when there is exactly one hit; the
/// metadata route must not depend on which shape the engine chose.
pub(crate) fn parse_ids(response: &serde_json::Value, key: &str) -> Vec<u64> {
    let Some(value) = response.get(key) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push = |value: &serde_json::Value| {
        if let Some(id) = json_id(value) {
            out.push(id);
        } else if let Some(object) = value.as_object() {
            if let Some(id) = object.get("$id").or_else(|| object.get("id")) {
                if let Some(id) = json_id(id) {
                    out.push(id);
                }
            }
        }
    };
    match value {
        serde_json::Value::Array(items) => items.iter().for_each(&mut push),
        serde_json::Value::Null => {}
        other => push(other),
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Coerce a `.count()` terminal to `i64`; tolerates scalar, one-element
/// array, and `{"count": …}` wrappers.
pub(crate) fn count_value(value: &serde_json::Value) -> i64 {
    match value {
        serde_json::Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|n| i64::try_from(n).ok()))
            .unwrap_or(0),
        serde_json::Value::Array(items) => items.first().map_or(0, count_value),
        serde_json::Value::Object(map) => map.get("count").map_or(0, count_value),
        _ => 0,
    }
}

/// Decode one `value_map` row into `Artifact`, mapping the `-1`
/// `document_id` sentinel back to `None` before serde sees it.
pub(crate) fn artifact_from_row(row: &serde_json::Value) -> Result<Artifact> {
    let mut value = row.clone();
    if let Some(object) = value.as_object_mut() {
        if object
            .get("document_id")
            .and_then(serde_json::Value::as_i64)
            .is_some_and(|id| id < 0)
        {
            object.remove("document_id");
        }
    }
    let mut artifact: Artifact = serde_json::from_value(value)?;
    artifact.id = row.get("$id").or_else(|| row.get("id")).and_then(json_id);
    Ok(artifact)
}
