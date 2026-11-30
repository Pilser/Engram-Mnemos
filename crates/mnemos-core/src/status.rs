//! Shared `status` fragments derived from config.
//!
//! Both the daemon (which owns the gateway and telemetry) and the HTTP `/cli`
//! mirror (which does not) report the same `status` shape. The config-derived
//! blocks live here so there is exactly one implementation; the daemon layers
//! its live gateway counters on top.
//!
//! Nothing here probes a provider or touches the database: `status` must stay
//! cheap and non-blocking.

use serde_json::{json, Value};

use crate::config::MnemosConfig;

/// Endpoint label for a decision base URL. No keys, no question text.
#[must_use]
pub fn decision_transport(base_url: &str) -> String {
    let base = base_url.trim();
    if base.is_empty() {
        return "none".to_string();
    }
    if let Some(rest) = base
        .strip_prefix("http+unix://")
        .or_else(|| base.strip_prefix("unix:"))
    {
        let socket = rest.split('?').next().unwrap_or(rest);
        return format!("unix:{socket}");
    }
    if base.starts_with("http://") || base.starts_with("https://") {
        return "tcp".to_string();
    }
    "unknown".to_string()
}

/// The `decisions` block for a deployment with no live gateway handle.
///
/// The daemon replaces this with live counters when it owns a gateway; the
/// mirror reports config only, and says so rather than omitting the keys.
#[must_use]
pub fn decisions_status_from_config(config: &MnemosConfig) -> Value {
    let dc = &config.decisions;
    let enabled = dc.enabled;
    let reason = if enabled {
        "decision gateway not attached in this process; see the daemon's status"
    } else {
        "decisions disabled (MNEMOS_DECISION_ENABLED=0 or no MNEMOS_DECISION_BASE_URL)"
    };
    json!({
        "enabled": enabled,
        "reason": reason,
        "provider": if enabled { "configured" } else { "none" },
        "model": dc.model,
        "transport": decision_transport(&dc.base_url),
        "instance_id": config.transport.instance_id,
        "cache_hits": 0,
        "cache_misses": 0,
        "degraded": !enabled,
        "degraded_kinds": [],
        "last_error": Value::Null,
        "cost_today": 0.0,
        "note": "config-derived; live counters come from the process that owns the gateway",
    })
}

/// The `artifacts` block, from config plus telemetry gauges.
///
/// Never scans the CAS tree: a reconcile pass is responsible for the totals.
#[must_use]
pub fn artifacts_status(config: &MnemosConfig) -> Value {
    let dir = config
        .artifacts
        .effective_dir(&config.storage)
        .to_string_lossy()
        .to_string();
    let snap = mnemos_telemetry::snapshot();
    let gauge = |name: &str| -> u64 {
        snap.get("gauges")
            .and_then(|g| g.get(name))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as u64
    };
    json!({
        "enabled": config.artifacts.enabled,
        "dir": dir,
        "count": gauge("artifacts.count"),
        "bytes": gauge("artifacts.bytes"),
        "note": "counter-based estimate; a periodic reconcile pass fills it, status never walks the artifact tree",
    })
}

/// The `transport` block: which listeners this configuration asks for.
///
/// `live` is deliberately absent here — only the process owning the listeners
/// can answer it.
#[must_use]
pub fn transport_status_from_config(config: &MnemosConfig) -> Value {
    let t = &config.transport;
    json!({
        "tcp": {
            "enabled": t.tcp_enabled,
            "bound": Value::Null,
        },
        "unix": {
            "enabled": !t.unix_socket.trim().is_empty(),
            "path": t.unix_socket,
            "mode": t.unix_socket_mode,
            "live": Value::Null,
        },
        "instance_id": t.instance_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_transport_names_the_endpoint_without_keys() {
        assert_eq!(decision_transport(""), "none");
        assert_eq!(decision_transport("https://api.example/v1"), "tcp");
        assert_eq!(
            decision_transport("unix:/run/wrap/llm.sock"),
            "unix:/run/wrap/llm.sock"
        );
        assert_eq!(
            decision_transport("http+unix:///run/wrap/llm.sock?host=api"),
            "unix:/run/wrap/llm.sock"
        );
        assert_eq!(decision_transport("ftp://x"), "unknown");
    }

    #[test]
    fn disabled_decisions_report_a_reason_not_missing_keys() {
        let config = MnemosConfig::from_env().expect("config builds");
        let block = decisions_status_from_config(&config);
        for key in ["enabled", "provider", "model", "transport", "degraded", "last_error"] {
            assert!(block.get(key).is_some(), "missing {key}");
        }
    }
}
