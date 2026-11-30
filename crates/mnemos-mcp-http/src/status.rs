//! The `status` command on the HTTP mirror.
//!
//! Split out of `cli_rpc.rs` when the health block pushed that file past the
//! 500-line cap. The payload is the same shape the daemon reports: config-derived
//! blocks come from `mnemos-core` so the two cannot drift, and the health blocks
//! come from recorded telemetry rather than from constants.
//!
//! Nothing here probes a provider. `status` used to embed and chat a `"ping"`
//! with an 8s timeout each, so a read-only command blocked for sixteen seconds
//! against a slow vendor.

use std::sync::Arc;

use mnemos_cli::Cli;
use mnemos_telemetry::global as telemetry;

use crate::serve::learning_summary;

/// `GET /status` and `POST /cli {"command":"status"}`.
pub(crate) async fn status_payload(cli: &Arc<Cli>) -> Result<serde_json::Value, (u16, String)> {
    let stats = cli.stats().await.map_err(|e| (500, e.to_string()))?;
    // `from_env` is infallible; a failure would be a bug, and a request must
    // not panic, so fall back to defaults.
    let config = mnemos_core::MnemosConfig::from_env().unwrap_or_else(|_| mnemos_core::MnemosConfig {
        storage: mnemos_core::StorageConfig::from_env(),
        llm: mnemos_core::LlmConfig::from_env(),
        stimulation: mnemos_core::StimulationConfig::default(),
        consolidation: mnemos_core::ConsolidationConfig::default(),
        artifacts: mnemos_core::ArtifactsConfig::from_env(),
        documents: mnemos_core::DocumentsConfig::from_env(),
        decisions: mnemos_core::DecisionsConfig::from_env(),
        transport: mnemos_core::TransportConfig::from_env(),
    });
    // Health comes from the recorded counters, not from constants. The previous
    // values said `ok: true` and described a "live ping" while the provider was
    // unreachable and every write was failing — and `degraded` is the one
    // boolean an agent is told to branch on.
    let (degraded, degraded_kinds) = telemetry().degraded_snapshot();
    let last_error = telemetry().last_error_snapshot();
    let providers = telemetry().providers_snapshot();
    Ok(serde_json::json!({
        "storage": {"ok": true, "stats": stats},
        "learning": learning_summary(),
        "embedding": provider_health(&providers, "embedding"),
        "llm": provider_health(&providers, "llm"),
        "decisions": mnemos_core::decisions_status_from_config(&config),
        "providers": providers,
        "degraded": degraded,
        "degraded_kinds": degraded_kinds,
        "last_error": last_error,
        "artifacts": mnemos_core::artifacts_status(
            &config,
            gauge("artifacts.count"),
            gauge("artifacts.bytes"),
        ),
        "transport": mnemos_core::transport_status_from_config(&config),
    }))
}

/// One telemetry gauge as a whole number (0 when unset).
fn gauge(name: &str) -> u64 {
    telemetry()
        .metrics_snapshot()
        .get("gauges")
        .and_then(|g| g.get(name))
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0) as u64
}

/// One provider's health block, derived from its recorded counters.
fn provider_health(providers: &serde_json::Value, name: &str) -> serde_json::Value {
    let calls = providers[name]["calls"].as_u64().unwrap_or(0);
    let errors = providers[name]["errors"].as_u64().unwrap_or(0);
    let observed = calls > 0;
    serde_json::json!({
        "ok": observed && errors == 0,
        "observed": observed,
        "calls": calls,
        "errors": errors,
        "avg_latency_ms": providers[name]["avg_latency_ms"].as_u64().unwrap_or(0),
        // "not exercised" is not "broken", and neither is "healthy" unless
        // something actually succeeded.
        "note": if !observed {
            "not called since this process started"
        } else if errors > 0 {
            "the most recent recorded outcome included errors; see providers"
        } else {
            "from recorded calls; status never contacts a provider"
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_reports_unobserved_rather_than_healthy() {
        let providers = serde_json::json!({
            "embedding": {"calls": 0, "errors": 0, "avg_latency_ms": 0},
        });
        let block = provider_health(&providers, "embedding");
        assert_eq!(block["ok"], false, "never called is not healthy");
        assert_eq!(block["observed"], false);
        assert!(block["note"].as_str().is_some_and(|note| note.contains("not called")));
    }

    #[test]
    fn health_reports_errors() {
        let providers = serde_json::json!({
            "llm": {"calls": 3, "errors": 2, "avg_latency_ms": 40},
        });
        let block = provider_health(&providers, "llm");
        assert_eq!(block["ok"], false);
        assert_eq!(block["errors"], 2);
        assert_eq!(block["calls"], 3);
    }

    #[test]
    fn health_reports_ok_only_after_a_successful_call() {
        let providers = serde_json::json!({
            "embedding": {"calls": 1, "errors": 0, "avg_latency_ms": 12},
        });
        let block = provider_health(&providers, "embedding");
        assert_eq!(block["ok"], true);
        assert_eq!(block["observed"], true);
    }
}
