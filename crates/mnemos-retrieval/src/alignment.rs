use crate::queries::engram_identity_traits;
use mnemos_storage::Storage;

/// Graph-derived identity alignment for one engram (doc 06, Factor 4 +
/// Step 3: `GetCognitiveChain`, engram -> concepts via `Recalls` ->
/// identities via `Defines`; alignment weighted by trait `value` and
/// `stability`). No embeddings needed.
///
/// Best-effort: any failure (query build, transport, decode) records a
/// `recall.identity_alignment` telemetry event and returns `1.0` (neutral).
/// An engram with no linked traits also scores `1.0`.
pub async fn identity_alignment_for(storage: &Storage, engram_id: u64) -> f64 {
    let node_param = i64::try_from(engram_id).unwrap_or(i64::MAX);
    let request = match engram_identity_traits(node_param) {
        Ok(request) => request,
        Err(e) => {
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "recall.identity_alignment",
                false,
                &format!("build engram_identity_traits: {e}"),
            );
            return 1.0;
        }
    };
    let response: serde_json::Value = match storage
        .client()
        .query(request)
        .send()
        .await
    {
        Ok(response) => response,
        Err(e) => {
            mnemos_telemetry::global().record(
                "mnemos-retrieval",
                "recall.identity_alignment",
                false,
                &format!("engram_identity_traits: {e}"),
            );
            return 1.0;
        }
    };
    alignment_from_traits_response(&response)
}

/// Pure fold over an `engram_identity_traits` response envelope:
/// `sum(value * stability) / count`, `1.0` when no usable traits, clamped
/// to `[0, 1]`. Traits missing a numeric `value`/`stability` are skipped.
fn alignment_from_traits_response(response: &serde_json::Value) -> f64 {
    let traits = match response
        .get("traits")
        .and_then(serde_json::Value::as_array)
    {
        Some(traits) => traits,
        None => return 1.0,
    };
    let mut sum = 0.0;
    let mut count = 0_u32;
    for t in traits {
        let (Some(value), Some(stability)) = (
            t.get("value").and_then(number_as_f64),
            t.get("stability").and_then(number_as_f64),
        ) else {
            continue;
        };
        sum += value * stability;
        count += 1;
    }
    if count == 0 {
        return 1.0;
    }
    (sum / f64::from(count)).clamp(0.0, 1.0)
}

/// A JSON number (`f64` or integer) as `f64`; `None` otherwise.
fn number_as_f64(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_response_averages_value_times_stability() {
        let response: serde_json::Value = serde_json::json!({
            "traits": [
                { "value": 0.8, "stability": 0.9 },
                { "value": 0.6, "stability": 0.4 },
            ]
        });
        let want = f64::midpoint(0.8 * 0.9, 0.6 * 0.4);
        let got = alignment_from_traits_response(&response);
        assert!((got - want).abs() < 1e-12, "got {got}, want {want}");
    }

    #[test]
    fn alignment_response_defaults_and_clamps() {
        let empty: serde_json::Value = serde_json::json!({ "traits": [] });
        assert_eq!(alignment_from_traits_response(&empty), 1.0);
        let missing: serde_json::Value = serde_json::json!({ "other": [] });
        assert_eq!(alignment_from_traits_response(&missing), 1.0);
        // Traits without numeric value/stability are skipped -> neutral.
        let unusable: serde_json::Value =
            serde_json::json!({ "traits": [{ "value": "high" }, {}] });
        assert_eq!(alignment_from_traits_response(&unusable), 1.0);
        // Out-of-range means clamp to [0, 1].
        let big: serde_json::Value =
            serde_json::json!({ "traits": [{ "value": 2.0, "stability": 2.0 }] });
        assert_eq!(alignment_from_traits_response(&big), 1.0);
        let negative: serde_json::Value =
            serde_json::json!({ "traits": [{ "value": -2.0, "stability": 1.0 }] });
        assert_eq!(alignment_from_traits_response(&negative), 0.0);
    }

    /// Live cognitive chain: Engram -> Recalls -> Concepts -> Defines ->
    /// Identity traits folded to a unit-range alignment. Requires a running
    /// `HelixDB` with the MNEMOS schema (an engram with id 1 need not exist:
    /// unlinked ids fall back to neutral 1.0).
    #[tokio::test]
    #[ignore = "needs live HelixDB at HELIX_URL (default http://localhost:6969)"]
    async fn live_identity_alignment_is_unit_range() {
        let storage = Storage::from_config(&mnemos_core::StorageConfig::default())
            .await
            .expect("storage builds without network I/O");
        let alignment = identity_alignment_for(&storage, 1).await;
        assert!(
            (0.0..=1.0).contains(&alignment),
            "alignment in [0,1]: {alignment}"
        );
    }
}
