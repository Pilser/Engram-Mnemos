use mnemos_core::EngramId;

/// Sequential chain info for an engram (when part of a `TemporalSequence`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SequenceInfo {
    /// Whether this engram participates in a sequential chain.
    pub sequential: bool,
    /// Position from sequence head (head = 0, next = 1 …).
    pub position: u64,
    /// Head engram id of the chain.
    pub head_id: Option<EngramId>,
    /// Direct predecessor, if any.
    pub prev_id: Option<EngramId>,
    /// Direct successors (fan-out at same logical position allowed).
    pub next_ids: Vec<EngramId>,
}

pub(crate) fn parse_temporal_ids(response: &serde_json::Value, key: &str) -> Vec<EngramId> {
    let Some(val) = response.get(key) else {
        return Vec::new();
    };
    match val {
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|v| {
                if let Some(n) = v.as_u64() {
                    return Some(n);
                }
                if let Some(n) = v.as_i64().and_then(|i| u64::try_from(i).ok()) {
                    return Some(n);
                }
                if let Some(o) = v.as_object() {
                    if let Some(id) = o.get("$id").or_else(|| o.get("id")) {
                        if let Some(n) = id.as_u64() {
                            return Some(n);
                        }
                        if let Some(n) = id.as_i64().and_then(|i| u64::try_from(i).ok()) {
                            return Some(n);
                        }
                        if let Some(s) = id.as_str().and_then(|s| s.parse::<u64>().ok()) {
                            return Some(s);
                        }
                    }
                }
                if let Some(s) = v.as_str().and_then(|s| s.parse::<u64>().ok()) {
                    return Some(s);
                }
                None
            })
            .collect(),
        serde_json::Value::Object(map) => map
            .get("$id")
            .or_else(|| map.get("id"))
            .and_then(|id| {
                if let Some(n) = id.as_u64() {
                    Some(vec![n])
                } else if let Some(n) = id.as_i64().and_then(|i| u64::try_from(i).ok()) {
                    Some(vec![n])
                } else {
                    None
                }
            })
            .unwrap_or_default(),
        v if v.is_u64() || v.is_i64() => v
            .as_u64()
            .or_else(|| v.as_i64().and_then(|i| u64::try_from(i).ok()))
            .map(|n| vec![n])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// One position level of a sequence walk. Fan-out siblings share a level.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SequenceLevel {
    pub pos: i64,
    pub ids: Vec<EngramId>,
}

/// Leveled view of a sequential walk, preserving fan-out siblings.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SequenceWalk {
    pub start_id: EngramId,
    pub direction: String,
    /// `None` for legacy rows with no stored document membership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<u64>,
    pub levels: Vec<SequenceLevel>,
}

/// Stored order fields of one engram. Every field is absent on legacy rows
/// written before order was kept on the node.
#[derive(Debug, Clone, Default)]
pub(crate) struct OrderState {
    pub(crate) head: Option<EngramId>,
    pub(crate) pos: Option<i64>,
    pub(crate) document_id: Option<u64>,
    pub(crate) chunk_ord: Option<i64>,
    pub(crate) domain: Option<String>,
}

/// Ingestion uses `-1` (never `0`) for absent order/membership integers.
const ORDER_ABSENT: i64 = -1;

/// Optional JSON id, mapping the -1 sentinel to `None`. Real id `0` is kept.
fn json_optional_id(value: Option<&serde_json::Value>) -> Option<EngramId> {
    let value = value?;
    if value.as_i64() == Some(ORDER_ABSENT) {
        return None;
    }
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    if let Some(n) = value.as_i64().and_then(|i| u64::try_from(i).ok()) {
        return Some(n);
    }
    value.as_str().and_then(|s| s.parse::<u64>().ok())
}

/// Optional JSON integer property, mapping the -1 sentinel to `None`.
/// Real zeroes (`seq_pos = 0`, `chunk_ord = 0`) are preserved.
fn json_optional_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    let value = value?;
    if value.as_i64() == Some(ORDER_ABSENT) {
        return None;
    }
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok()))
        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
}

/// Optional string property; ingestion's empty-string domain sentinel means
/// "absent".
fn json_optional_string(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Replace the on-write sentinels with JSON `null` before deserializing an
/// `EngramCandidate`: serde cannot coerce `-1` into `Option<u64>`, and leaving
/// an empty domain in place would surface `Some("")` to callers.
pub(crate) fn normalize_order_row(row: &mut serde_json::Value) {
    let Some(map) = row.as_object_mut() else {
        return;
    };
    for key in [
        "seq_head",
        "seq_pos",
        "seq_ord",
        "document_id",
        "chunk_ord",
    ] {
        if let Some(value) = map.get_mut(key) {
            if value.as_i64() == Some(ORDER_ABSENT) {
                *value = serde_json::Value::Null;
            }
        }
    }
    if let Some(value) = map.get_mut("domain") {
        if value.as_str() == Some("") {
            *value = serde_json::Value::Null;
        }
    }
}

/// Parse one `get_order_state` row into stored order fields.
pub(crate) fn parse_order_state(row: &serde_json::Value) -> Option<OrderState> {
    json_optional_id(row.get("$id").or_else(|| row.get("id")))?;
    Some(OrderState {
        head: json_optional_id(row.get("seq_head")),
        pos: json_optional_i64(row.get("seq_pos")),
        document_id: json_optional_id(row.get("document_id")),
        chunk_ord: json_optional_i64(row.get("chunk_ord")),
        domain: json_optional_string(row.get("domain")),
    })
}

/// Parse a `get_temporal_{next,prev}_pos` binding into `(id, pos)` pairs
/// sorted by `(pos, seq_ord)` so sibling order is stable.
pub(crate) fn parse_temporal_neighbors(response: &serde_json::Value, key: &str) -> Vec<(EngramId, i64)> {
    let Some(val) = response.get(key) else {
        return Vec::new();
    };
    let rows: Vec<&serde_json::Value> = match val {
        serde_json::Value::Array(items) => items.iter().collect(),
        object if object.is_object() => vec![object],
        scalar if scalar.is_u64() || scalar.is_i64() || scalar.is_string() => vec![scalar],
        _ => Vec::new(),
    };
    let mut triples: Vec<(EngramId, i64, i64)> = Vec::new();
    for row in rows {
        let (id, pos, ord) = if let Some(object) = row.as_object() {
            (
                json_optional_id(object.get("$id").or_else(|| object.get("id"))),
                json_optional_i64(object.get("seq_pos")).unwrap_or(0),
                json_optional_i64(object.get("seq_ord")).unwrap_or(0),
            )
        } else {
            (json_optional_id(Some(row)), 0, 0)
        };
        let Some(id) = id else {
            continue;
        };
        if triples.iter().any(|(existing, _, _)| *existing == id) {
            continue;
        }
        triples.push((id, pos, ord));
    }
    triples.sort_by_key(|(id, pos, ord)| (*pos, *ord, *id));
    triples
        .into_iter()
        .map(|(id, pos, _)| (id, pos))
        .collect()
}

#[cfg(test)]
mod tests;
