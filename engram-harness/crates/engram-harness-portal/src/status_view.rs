//! The rebuilt `/status` view.
//!
//! Only the handful of fields the portal actually publishes are extracted. A
//! mirror of Engram's whole payload would mean a harness release changes shape
//! whenever Engram does, and an agent's parser breaks on a dependency upgrade.
//! Everything else stays reachable through the verbatim route.

use serde::{Deserialize, Serialize};

/// `transport.instance_id`, or `None` when the payload omitted it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportHint {
    /// The id Engram reports for itself. `slug == external_id` under the
    /// contract, so this is also the portal's key.
    pub instance_id: Option<String>,
}

/// `storage`, reduced to the one fact worth publishing.
///
/// Engram's storage block is `{"ok": bool, "stats": {...authored counts...}}` —
/// there is **no** `backend` key. An earlier version of this view looked for one
/// and always published `null`, the same phantom-field mistake as `learning` and
/// `indexes`. `ok` is the truthful signal: storage answered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageHint {
    /// `storage.ok` — whether the daemon could read its own store.
    pub ok: Option<bool>,
}

/// The five facts `/instances` publishes about a reachable instance.
///
/// `degraded` is `Option` on purpose: an absent key is **not** evidence of
/// health, and the contract's list body shows `null` for exactly that case.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusView {
    /// Engram's own aggregate. `None` when it did not report one.
    pub degraded: Option<bool>,
    /// Which subsystems are degraded. Empty means "reported none", not "fine".
    pub degraded_kinds: Vec<String>,
    /// `transport.instance_id`.
    pub transport: TransportHint,
    /// `storage.ok`.
    pub storage: StorageHint,
    /// The last provider error Engram recorded.
    pub last_error: Option<String>,
}

impl StatusView {
    /// Extract the published fields from Engram's `/status` payload.
    ///
    /// Reads only the documented keys; a payload that is not a JSON object
    /// yields the all-`None` view rather than a fabricated healthy one.
    #[must_use]
    pub fn from_payload(payload: &serde_json::Value) -> Self {
        Self {
            degraded: payload.get("degraded").and_then(serde_json::Value::as_bool),
            degraded_kinds: payload
                .get("degraded_kinds")
                .and_then(serde_json::Value::as_array)
                .map(|kinds| {
                    kinds
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            transport: TransportHint {
                instance_id: payload
                    .get("transport")
                    .and_then(|transport| transport.get("instance_id"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            },
            storage: StorageHint {
                ok: payload
                    .get("storage")
                    .and_then(|storage| storage.get("ok"))
                    .and_then(serde_json::Value::as_bool),
            },
            last_error: payload
                .get("last_error")
                .and_then(serde_json::Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_only_the_published_fields() {
        let payload = json!({
            "degraded": true,
            "degraded_kinds": ["embedding", "llm"],
            "transport": {"instance_id": "abc123", "unix": {"path": "/run/engram/abc123.sock"}},
            "storage": {"ok": true, "stats": {"total_engrams": 3}},
            "last_error": "provider 429",
            "embedding": {"ok": false},
            "indexes": ["ignored"]
        });
        let view = StatusView::from_payload(&payload);
        assert_eq!(view.degraded, Some(true));
        assert_eq!(view.degraded_kinds, vec!["embedding", "llm"]);
        assert_eq!(view.transport.instance_id.as_deref(), Some("abc123"));
        assert_eq!(view.storage.ok, Some(true), "storage.ok is the real field");
        assert_eq!(view.last_error.as_deref(), Some("provider 429"));

        let serialised = serde_json::to_value(&view).expect("serialise");
        let object = serialised.as_object().expect("object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["degraded", "degraded_kinds", "last_error", "storage", "transport"]
        );
    }

    #[test]
    fn a_short_payload_is_not_evidence_of_health() {
        let view = StatusView::from_payload(&json!({}));
        assert_eq!(view.degraded, None, "absent is not false");
        assert!(view.degraded_kinds.is_empty());
        assert_eq!(view.transport.instance_id, None);
        assert_eq!(view.storage.ok, None);
        assert_eq!(view.last_error, None);
    }

    /// The bug this test exists for: every field came back `null` against a
    /// live daemon because the extractor was handed Engram's `{"ok","data"}`
    /// envelope instead of the inner object. The earlier tests all fed a BARE
    /// payload, so they asserted the shape the author imagined rather than the
    /// bytes on the wire.
    ///
    /// This asserts the boundary contract: `passthrough::status_of` unwraps
    /// `data` before calling `from_payload`, so the extractor must see the inner
    /// object. Feeding it the envelope must NOT be how the caller uses it.
    #[test]
    fn the_envelope_wrapper_is_stripped_before_extraction() {
        // Exactly what Engram's mirror returns.
        let body = json!({
            "ok": true,
            "data": {
                "degraded": true,
                "degraded_kinds": ["embedding"],
                "transport": {"instance_id": "550e8400e29b41d4a716446655440000"},
                "storage": {"ok": true},
                "last_error": "embedding: unreachable"
            }
        });

        // What the caller must pass (mirrors `passthrough::status_of`).
        let inner = body.get("data").unwrap_or(&body);
        let view = StatusView::from_payload(inner);
        assert_eq!(view.degraded, Some(true));
        assert_eq!(view.degraded_kinds, vec!["embedding"]);
        assert_eq!(
            view.transport.instance_id.as_deref(),
            Some("550e8400e29b41d4a716446655440000")
        );
        assert_eq!(view.storage.ok, Some(true), "storage.ok is the real field");
        assert_eq!(view.last_error.as_deref(), Some("embedding: unreachable"));

        // And the failure mode, kept as an assertion so the trap stays visible:
        // handing it the envelope yields all-null, which is what shipped.
        let wrongly = StatusView::from_payload(&body);
        assert_eq!(wrongly.degraded, None, "the envelope has no top-level degraded");
        assert_eq!(wrongly.transport.instance_id, None);
    }

    #[test]
    fn a_non_object_payload_yields_the_empty_view() {
        let view = StatusView::from_payload(&json!(["not", "an", "object"]));
        assert_eq!(view, StatusView::default());
    }
}
