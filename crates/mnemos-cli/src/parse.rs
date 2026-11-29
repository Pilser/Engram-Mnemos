use mnemos_core::{Domain, DomainPolicy, EngramId, MnemosError, ResonanceResult, Result};
use mnemos_ingestion::{DEFAULT_TAU_ROUTE_IN, DEFAULT_TAU_ROUTE_OUT};
use mnemos_retrieval::SequenceInfo;

use crate::rfc3339_now;
use crate::types::{DomainReview, FeedChunk};

/// Extract one `.count()` binding as `u64`.
///
/// Tolerates the scalar arriving bare (`{"engrams": 5}`), wrapped in a
/// single-element array, or nested under a `"count"` key; anything else
/// (missing, null, multi-row arrays) falls back to the array length or `0`
/// so stats never fail on response-shape drift.
pub(crate) fn count_binding(response: &serde_json::Value, key: &str) -> u64 {
    count_value(response.get(key).unwrap_or(&serde_json::Value::Null))
}

/// Coerce one count-shaped JSON value to `u64`.
fn count_value(value: &serde_json::Value) -> u64 {
    match value {
        serde_json::Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().and_then(|i| u64::try_from(i).ok()))
            .unwrap_or(0),
        serde_json::Value::Array(items) => match items.as_slice() {
            [] => 0,
            [single] => count_value(single),
            many => u64::try_from(many.len()).unwrap_or(0),
        },
        serde_json::Value::Object(map) => map.get("count").map_or(0, count_value),
        _ => 0,
    }
}

/// `MNEMOS_SEQ_FLAT=1` restores the old flat annotation shape. Parsed once
/// per render by the caller; the pipeline never sees this flag.
pub(crate) fn seq_flat_enabled() -> bool {
    let value = std::env::var("MNEMOS_SEQ_FLAT").unwrap_or_default();
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Render order straight from a surfaced row: no storage read, no walk.
/// `flattened` uses the legacy `[sequential: pos head prev next]` text shape;
/// prev/next are not on the row, so they show as `-`.
pub(crate) fn render_row_annotation(r: &ResonanceResult, flattened: bool) -> Option<String> {
    let pos = r.seq_pos?;
    let head = r
        .seq_head
        .map_or_else(|| "-".to_string(), |id| id.to_string());
    if flattened {
        return Some(format!(
            "[sequential: pos={pos} head={head} prev=- next=-]\n"
        ));
    }
    let chunk = r
        .chunk_ord
        .map(|ord| format!(" chunk_ord={ord}"))
        .unwrap_or_default();
    Some(format!(
        "[sequential: pos={pos} head={head}{chunk}]\n"
    ))
}

/// Legacy annotation from the existing head walk (prev/next are available
/// there, unlike on a modern row).
pub(crate) fn render_legacy_annotation(seq: &SequenceInfo) -> String {
    format!(
        "[sequential: pos={} head={} prev={} next={}]\n",
        seq.position,
        seq.head_id.map_or("-".to_string(), |id| id.to_string()),
        seq.prev_id.map_or("-".to_string(), |id| id.to_string()),
        if seq.next_ids.is_empty() {
            "-".to_string()
        } else {
            seq.next_ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        }
    )
}

#[derive(Debug, Clone, serde::Deserialize)]
struct FeedRow {
    #[serde(rename = "$id", default)]
    id: Option<EngramId>,
    #[serde(default)]
    episode_raw: String,
    #[serde(default)]
    chunk_ord: Option<i64>,
    #[serde(default)]
    seq_pos: Option<i64>,
}

/// Parse and order a `get_document_chunks` response. Rows with a sentinel
/// (`-1`) chunk order are not chunks and are skipped.
pub(crate) fn parse_feed_chunks(response: &serde_json::Value) -> Vec<FeedChunk> {
    let rows: &[serde_json::Value] = match response.get("chunks") {
        Some(serde_json::Value::Array(items)) => items,
        Some(item) if item.is_object() => std::slice::from_ref(item),
        _ => return Vec::new(),
    };
    let mut chunks: Vec<FeedChunk> = rows
        .iter()
        .filter_map(|item| serde_json::from_value::<FeedRow>(item.clone()).ok())
        .filter_map(|row| {
            let chunk_ord = row.chunk_ord.filter(|ord| *ord >= 0)?;
            Some(FeedChunk {
                engram_id: row.id?,
                episode_raw: row.episode_raw,
                chunk_ord,
                seq_pos: row.seq_pos.filter(|pos| *pos >= 0),
            })
        })
        .collect();
    chunks.sort_by_key(|chunk| chunk.chunk_ord);
    chunks
}

/// HelixDB projects node ids as `$id`; the core types call the same field
/// `id`. Copy it across before deserializing a typed row.
fn projected_row(row: &serde_json::Value) -> serde_json::Value {
    let mut row = row.clone();
    if let Some(id) = row.get("$id").cloned() {
        if let Some(map) = row.as_object_mut() {
            map.insert("id".to_string(), id);
        }
    }
    row
}

/// Rows projected by a domain query (a single object counts as one row).
fn response_rows(response: &serde_json::Value, key: &str) -> Vec<serde_json::Value> {
    match response.get(key) {
        Some(serde_json::Value::Array(items)) => items.clone(),
        Some(item) if item.is_object() => vec![item.clone()],
        _ => Vec::new(),
    }
}

pub(crate) fn parse_domains(response: &serde_json::Value) -> Vec<Domain> {
    response_rows(response, "domains")
        .iter()
        .filter_map(|row| serde_json::from_value::<Domain>(projected_row(row)).ok())
        .collect()
}

pub(crate) fn parse_domain(response: &serde_json::Value) -> Option<Domain> {
    let row = response.get("domain")?;
    let row = match row {
        serde_json::Value::Array(items) => items.first()?.clone(),
        other => other.clone(),
    };
    serde_json::from_value::<Domain>(projected_row(&row)).ok()
}

pub(crate) fn parse_domain_policy(response: &serde_json::Value) -> Option<DomainPolicy> {
    let row = response.get("policy")?;
    let row = match row {
        serde_json::Value::Array(items) => items.first()?.clone(),
        other => other.clone(),
    };
    serde_json::from_value::<DomainPolicy>(projected_row(&row)).ok()
}

pub(crate) fn parse_domain_reviews(response: &serde_json::Value) -> Vec<DomainReview> {
    let preview_len = 80;
    response_rows(response, "engrams")
        .iter()
        .filter_map(|row| {
            let id = row
                .get("$id")
                .or_else(|| row.get("id"))
                .and_then(json_id)?;
            let raw = row
                .get("episode_raw")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            Some(DomainReview {
                engram_id: id,
                best_guess: row
                    .get("domain")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                confidence: None,
                preview: raw.chars().take(preview_len).collect(),
            })
        })
        .collect()
}

/// A stored policy, or the documented defaults when none exists yet.
pub(crate) fn policy_or_default(policy: Option<DomainPolicy>, domain: &str) -> DomainPolicy {
    policy.unwrap_or_else(|| DomainPolicy {
        id: None,
        domain: domain.to_string(),
        tau_relevance: 0.7,
        tau_abstain: 0.3,
        tau_route_in: DEFAULT_TAU_ROUTE_IN,
        tau_route_out: DEFAULT_TAU_ROUTE_OUT,
        sample_count: 0,
        rewarded: 0,
        unrewarded: 0,
        updated_at: rfc3339_now(),
    })
}

/// Missing `chunk_ord` values in `0..next_ord`, in ascending order.
pub(crate) fn ord_gaps(chunk_ords: &[i64], next_ord: i64) -> Vec<i64> {
    if next_ord <= 0 {
        return Vec::new();
    }
    (0..next_ord).filter(|ord| !chunk_ords.contains(ord)).collect()
}

/// Crash-resume reconciliation: when the linked chunk list is longer than the
/// maintained `chunk_count`, the tail write was lost — trust the list and
/// advance past its highest ord. Otherwise the maintained counter wins.
pub(crate) fn reconcile_next_ord(chunk_count: i64, next_ord: i64, chunk_ords: &[i64]) -> i64 {
    let observed = i64::try_from(chunk_ords.len()).unwrap_or(i64::MAX);
    if observed <= chunk_count {
        return next_ord;
    }
    chunk_ords
        .iter()
        .copied()
        .max()
        .map_or(next_ord, |ord| ord.saturating_add(1))
        .max(next_ord)
}

/// Scalar columns read for `document info`.
#[derive(Debug, Clone)]
pub(crate) struct DocumentProps {
    pub(crate) title: String,
    pub(crate) chunk_count: i64,
    pub(crate) next_ord: i64,
    pub(crate) tail_id: Option<u64>,
    pub(crate) domain: String,
}

/// Parse one `get_document_props` response; `None` means no such document.
pub(crate) fn parse_document_props(response: &serde_json::Value) -> Option<DocumentProps> {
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
    let number = |key: &str| {
        row.get(key)
            .and_then(|value| {
                value
                    .as_i64()
                    .or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok()))
            })
            .unwrap_or(0)
    };
    let tail_id = row
        .get("tail_id")
        .and_then(serde_json::Value::as_i64)
        .filter(|id| *id >= 0)
        .and_then(|id| u64::try_from(id).ok());
    let domain = text("domain");
    Some(DocumentProps {
        title: text("title"),
        chunk_count: number("chunk_count"),
        next_ord: number("next_ord"),
        tail_id,
        domain: if domain.is_empty() {
            mnemos_core::shared_domain()
        } else {
            domain
        },
    })
}

#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct ConceptCandidate {
    #[serde(rename = "$id")]
    pub(crate) id: u64,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) confidence: f64,
    #[serde(default)]
    pub(crate) source_count: i64,
}

pub(crate) fn response_rows_concept(response: &serde_json::Value, key: &str) -> Vec<ConceptCandidate> {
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

/// The raw edge projection plus the properties the dedupe check needs.
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct EdgeRow {
    #[serde(rename = "$id", default)]
    pub(crate) edge_id: i64,
    #[serde(rename = "$from", default)]
    pub(crate) from: i64,
    #[serde(rename = "$to", default)]
    pub(crate) to: i64,
    #[serde(rename = "$label", default)]
    pub(crate) label: String,
    #[serde(default)]
    pub(crate) caption: String,
    #[serde(default)]
    pub(crate) ord: i64,
}

pub(crate) fn parse_edge_rows(response: &serde_json::Value, key: &str) -> Vec<EdgeRow> {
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

pub(crate) fn response_ids(response: &serde_json::Value, key: &str) -> Vec<u64> {
    match response.get(key) {
        Some(serde_json::Value::Array(items)) => items.iter().filter_map(json_id).collect(),
        Some(item) => json_id(item).into_iter().collect(),
        None => Vec::new(),
    }
}

pub(crate) fn response_strings(response: &serde_json::Value, key: &str) -> Vec<String> {
    let value = response.get(key).unwrap_or(&serde_json::Value::Null);
    let values: Vec<&serde_json::Value> = match value {
        serde_json::Value::Array(items) => items.iter().collect(),
        single => vec![single],
    };
    values
        .into_iter()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_string)
        .collect()
}

pub(crate) fn parse_sha(response: &serde_json::Value) -> Option<String> {
    let binding = response.get("artifact")?;
    let item = match binding {
        serde_json::Value::Array(items) => items.first()?,
        single => single,
    };
    item.get("sha256")?.as_str().map(str::to_string)
}
