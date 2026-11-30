//! Batched-dedupe storage work: vector candidates, reinforcement, activation.
//!
//! Dedupe is strictly non-destructive: a duplicate is a `Reinforces` edge plus
//! an activation bump. No text is ever edited, merged or deleted here.

use crate::{
    parse::{json_id, json_optional_i64, storage_error, to_i64},
    queries::{
        connect_edge, get_engram_activation, search_engrams_in_domain, set_engram_activation,
    },
};
use mnemos_core::EngramId;
use mnemos_storage::Storage;
use serde_json::Value;

/// Nearest neighbours handed to the one `memory.dedupe` predicate batch.
pub(crate) const DEDUPE_K: usize = 5;
/// The vector index ranks globally; over-fetch, then keep `DEDUPE_K` in-domain.
pub(crate) const DEDUPE_SEARCH_POOL: i64 = 25;

/// One candidate row from `search_engrams_in_domain`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DedupeCandidate {
    pub id: EngramId,
    pub episode_raw: String,
    pub activation_count: i64,
}

fn first_row<'a>(response: &'a Value, key: &str) -> Option<&'a Value> {
    match response.get(key) {
        Some(Value::Array(items)) => items.first(),
        Some(row) if row.is_object() => Some(row),
        _ => None,
    }
}

/// Fetch at most `DEDUPE_K` nearest engrams in `domain`, newest-wins by rank.
/// A storage failure is telemetry-only at the caller: dedupe must never block
/// a write, so an empty candidate list simply means "new".
pub(crate) async fn candidates(
    storage: &Storage,
    embedding: &[f32],
    domain: &str,
) -> mnemos_core::Result<Vec<DedupeCandidate>> {
    // The vector search cannot take a domain predicate (see
    // `search_engrams_in_domain`), so widen the pool and filter here: the
    // nearest neighbours of a memory in another domain must not consume the
    // dedupe window.
    let request = search_engrams_in_domain(embedding.to_vec(), DEDUPE_SEARCH_POOL)
        .map_err(storage_error)?;
    let response: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .map_err(storage_error)?;
    let rows: &[Value] = match response.get("candidates") {
        Some(Value::Array(items)) => items,
        Some(row) if row.is_object() => std::slice::from_ref(row),
        _ => &[],
    };
    let found: Vec<DedupeCandidate> = rows
        .iter()
        .filter(|row| {
            // A missing domain is a legacy row and belongs to `shared`, which
            // is exactly what the predicate compared against before.
            let candidate = row
                .get("domain")
                .and_then(Value::as_str)
                .unwrap_or(mnemos_core::DOMAIN_SHARED);
            candidate == domain
        })
        .filter_map(|row| {
            let id = row.get("$id").and_then(json_id)?;
            Some(DedupeCandidate {
                id,
                episode_raw: row
                    .get("episode_raw")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                activation_count: row
                    .get("activation_count")
                    .and_then(json_optional_i64)
                    .unwrap_or(0),
            })
        })
        .take(DEDUPE_K)
        .collect();
    Ok(found)
}

/// Strongest finite `memory.dedupe` probability and its candidate id.
pub(crate) fn strongest(
    answers: &[(EngramId, f64)],
) -> (Option<f64>, Option<EngramId>) {
    let best = answers
        .iter()
        .filter(|(_, p)| p.is_finite())
        .max_by(|(_, a), (_, b)| a.total_cmp(b));
    best.map_or((None, None), |(id, p)| (Some(*p), Some(*id)))
}

/// `activation_count + 1` on the surviving engram: a duplicate is a stronger
/// memory, not a second node. Read-modify-write mirrors the recall bump in
/// `mnemos-retrieval` (no atomic increment in the DSL).
pub(crate) async fn bump_activation(storage: &Storage, id: EngramId) -> mnemos_core::Result<()> {
    let request = get_engram_activation(to_i64(id)?).map_err(storage_error)?;
    let response: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .map_err(storage_error)?;
    let current = first_row(&response, "engram")
        .and_then(|row| row.get("activation_count"))
        .and_then(json_optional_i64)
        .unwrap_or(0);
    let request =
        set_engram_activation(to_i64(id)?, current.saturating_add(1)).map_err(storage_error)?;
    let _: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .map_err(storage_error)?;
    Ok(())
}

/// A confirmed duplicate: bump the survivor and record a self `Reinforces`
/// edge. There is no new node to point at, so the edge marks the survivor as
/// having absorbed another statement without touching its `episode_raw`.
pub(crate) async fn reinforce_in_place(
    storage: &Storage,
    id: EngramId,
) -> mnemos_core::Result<()> {
    bump_activation(storage, id).await?;
    connect_edge(storage, id, id, "Reinforces").await
}

/// A near duplicate: the new node is written by the caller and reinforced
/// towards the closest older engram, then flagged for review in telemetry.
pub(crate) async fn reinforce_new(
    storage: &Storage,
    new_id: EngramId,
    older_id: EngramId,
) -> mnemos_core::Result<()> {
    let result = connect_edge(storage, new_id, older_id, "Reinforces").await;
    mnemos_telemetry::global().record(
        "mnemos-ingestion",
        "ingest.dedupe_review",
        result.is_ok(),
        &format!("new={new_id} nearest={older_id}"),
    );
    result
}

/// Used by tests to prove an id overflow surfaces as an error, never a panic.
#[cfg(test)]
fn _id_overflow_is_error() -> bool {
    matches!(
        to_i64(u64::MAX),
        Err(mnemos_core::MnemosError::Internal(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strongest_ignores_non_finite_and_picks_max() {
        assert_eq!(strongest(&[]), (None, None));
        let (p, id) = strongest(&[(1, f64::NAN), (2, 0.8), (3, 0.95)]);
        assert_eq!(p, Some(0.95));
        assert_eq!(id, Some(3));
    }

    #[test]
    fn id_overflow_is_error() {
        assert!(_id_overflow_is_error());
    }

}
