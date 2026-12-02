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

/// `storage.backend`, or `None` when the payload omitted it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageHint {
    /// Backend name as Engram reported it (`disk`, `memory`, …).
    pub backend: Option<String>,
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
    /// `storage.backend`.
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
                backend: payload
                    .get("storage")
                    .and_then(|storage| storage.get("backend"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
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
            "storage": {"ok": true, "backend": "disk", "stats": {"engine": "helix"}},
            "last_error": "provider 429",
            "embedding": {"ok": false},
            "indexes": ["ignored"]
        });
        let view = StatusView::from_payload(&payload);
        assert_eq!(view.degraded, Some(true));
        assert_eq!(view.degraded_kinds, vec!["embedding", "llm"]);
        assert_eq!(view.transport.instance_id.as_deref(), Some("abc123"));
        assert_eq!(view.storage.backend.as_deref(), Some("disk"));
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
        assert_eq!(view.storage.backend, None);
        assert_eq!(view.last_error, None);
    }

    #[test]
    fn a_non_object_payload_yields_the_empty_view() {
        let view = StatusView::from_payload(&json!(["not", "an", "object"]));
        assert_eq!(view, StatusView::default());
    }
}
