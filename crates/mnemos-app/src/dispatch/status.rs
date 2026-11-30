//! `engram status` payload assembly.
//!
//! Additive by contract: agents parse these keys, so every legacy key stays.
//! New blocks are built from config, in-memory telemetry counters and the
//! gateway's cached status. Nothing here walks the artifact tree or pings a
//! decision provider.

use mnemos_cli::Cli;
use mnemos_core::MnemosConfig;
use serde_json::Value;

use crate::boot::index_status;

/// One telemetry gauge as a whole number (0 when unset).
fn gauge(name: &str) -> u64 {
    mnemos_telemetry::snapshot()
        .get("gauges")
        .and_then(|g| g.get(name))
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as u64
}

pub(crate) async fn dispatch_status(cli: &Cli, config: &MnemosConfig) -> i32 {
    // Storage stats
    let storage_json = match cli.stats().await {
        Ok(stats) => serde_json::json!({"ok": true, "stats": stats}),
        Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}),
    };
    // Provider state is READ, never probed. `status` used to embed "ping" and
    // chat "ping" with 8s timeouts each, which made a status call block for
    // sixteen seconds against a slow vendor and turned a read-only command into
    // a provider dependency. The last real call already recorded whether it
    // worked and how long it took, so report that instead.
    let embedding_json = provider_state(
        "embedding",
        ["embed", "embed_batch"],
        config.llm.embedding_dim,
        config,
        &config.llm.embedding_base_url,
    );
    let llm_json = provider_state(
        "llm",
        ["llm.chat", "llm.chat_json"],
        0,
        config,
        &config.llm.base_url,
    );
    let out = status_value(storage_json, embedding_json, llm_json, config);
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    0
}

/// One provider's health from recorded telemetry, with no network call.
///
/// `observed` is false until something has actually called the provider, which
/// is the honest answer: "not exercised yet" is not the same as "broken".
fn provider_state(
    kind: &str,
    ops: [&str; 2],
    dim: usize,
    config: &MnemosConfig,
    base_url: &str,
) -> Value {
    let (counters, events) = counters_and_events();
    let mut total = 0_u64;
    let mut err = 0_u64;
    let mut latency_sum = 0_u64;
    let mut last_error: Option<String> = None;
    // Counter keys are `"<crate>::<op>"`, so match on the op suffix.
    for (key, counter) in &counters {
        if ops.iter().any(|op| key.ends_with(&format!("::{op}"))) {
            total += counter.total;
            err += counter.err;
            latency_sum += counter.latency_sum_ms;
        }
    }
    // `snapshot()` is newest-first, so the first failure found is the last one.
    for event in &events {
        if !event.ok && ops.contains(&event.op.as_str()) {
            last_error = Some(brief(&event.detail));
            break;
        }
    }
    let observed = total > 0;
    let ok = observed && err == 0;
    let avg_latency_ms = if total == 0 { 0 } else { latency_sum / total };
    let mut value = serde_json::json!({
        "ok": ok,
        "observed": observed,
        "calls": total,
        "errors": err,
        "avg_latency_ms": avg_latency_ms,
        "last_error": last_error,
        "provider": provider_name(kind),
        "model": if kind == "embedding" { config.llm.embedding_model.as_str() } else { config.llm.model.as_str() },
        "note": if observed {
            "from the last recorded call; status never contacts a provider"
        } else {
            "not called since this daemon started; run ingest or recall to exercise it"
        },
    });
    if dim > 0 {
        if let Value::Object(map) = &mut value {
            map.insert("dim".to_string(), Value::from(dim));
        }
    }
    annotate_provider(&mut value, provider_transport(base_url), kind);
    value
}

/// Which provider implementation is selected, without a secret.
fn provider_name(kind: &str) -> String {
    let var = if kind == "embedding" { "EMBEDDING_PROVIDER" } else { "LLM_PROVIDER" };
    std::env::var(var).unwrap_or_else(|_| "openai".to_string())
}

/// One short line from an event detail; a detail may be long.
fn brief(detail: &str) -> String {
    let line = detail.replace('\n', " ");
    if line.chars().count() <= 160 {
        line
    } else {
        format!("{}…", line.chars().take(160).collect::<String>())
    }
}

/// Named counters and recent events, read once per status call.
fn counters_and_events() -> (
    std::collections::HashMap<String, mnemos_telemetry::Counter>,
    Vec<mnemos_telemetry::Event>,
) {
    let telemetry = mnemos_telemetry::global();
    (telemetry.counters_snapshot(), telemetry.snapshot())
}

/// Assemble the status payload from already-collected pieces. Split out so
/// tests can assert the shape without opening storage or contacting a vendor.
pub(crate) fn status_value(
    storage_json: Value,
    embedding_json: Value,
    llm_json: Value,
    config: &MnemosConfig,
) -> Value {
    let mut embedding = embedding_json;
    annotate_provider(&mut embedding, provider_transport(&config.llm.embedding_base_url), "embedding");
    let mut llm = llm_json;
    annotate_provider(&mut llm, provider_transport(&config.llm.base_url), "llm");
    let decisions = decisions_status(config);
    let storage_ok = storage_json
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let degraded = !storage_ok
        || decisions
            .get("degraded")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    serde_json::json!({
        "storage": storage_json,
        "embedding": embedding,
        "llm": llm,
        "learning": learning_status(),
        "decisions": decisions,
        // One aggregate an agent can read without understanding five crates'
        // op names: was each provider exercised, did it work, how slow was it.
        "providers": providers_status(),
        "indexes": index_status(config),
        "artifacts": mnemos_core::artifacts_status(config, gauge("artifacts.count"), gauge("artifacts.bytes")),
        "transport": crate::serve_loop::transport_status(config),
        "degraded": degraded,
    })
}

/// Per-provider call statistics aggregated from telemetry counters.
///
/// Counter keys are `"<crate>::<op>"` (see `Telemetry::record`), not bare op
/// names -- reading them as `"embed"` silently finds nothing and reports zero
/// calls forever, which is exactly the kind of green lie this block exists to
/// prevent.
fn providers_status() -> Value {
    let (counters, _) = counters_and_events();
    let stat = |ops: &[&str]| -> (u64, u64, u64) {
        let mut total = 0;
        let mut err = 0;
        let mut latency = 0;
        for (key, counter) in &counters {
            if ops.contains(&key.as_str()) {
                total += counter.total;
                err += counter.err;
                latency += counter.latency_sum_ms;
            }
        }
        (total, err, if total == 0 { 0 } else { latency / total })
    };
    let (embed_calls, embed_err, embed_ms) =
        stat(&["mnemos-embedding-openai::embed", "mnemos-embedding-local::embed"]);
    let (chat_calls, chat_err, chat_ms) =
        stat(&["mnemos-llm-openai::llm.chat", "mnemos-llm-openai::llm.chat_json"]);
    let (decide_calls, decide_err, decide_ms) = stat(&["mnemos-decision-gateway::decide"]);
    let (cache_hits, _, _) = stat(&["mnemos-decision-gateway::cache_hit"]);
    serde_json::json!({
        "embedding": {"calls": embed_calls, "errors": embed_err, "avg_latency_ms": embed_ms},
        "llm": {"calls": chat_calls, "errors": chat_err, "avg_latency_ms": chat_ms},
        "decisions": {
            "calls": decide_calls,
            "errors": decide_err,
            "avg_latency_ms": decide_ms,
            "cache_hits": cache_hits,
        },
        "note": "cumulative since this daemon started; 0 calls means the provider was never exercised, not that it is broken",
    })
}

/// Add the new provider fields without overwriting any legacy key.
fn annotate_provider(value: &mut Value, transport: &'static str, kind: &str) {
    if let Value::Object(map) = value {
        map.entry("transport".to_string())
            .or_insert_with(|| Value::String(transport.to_string()));
        map.entry("note".to_string()).or_insert_with(|| {
            Value::String(format!(
                "{kind}: no probe on this path; see `providers` for recorded calls"
            ))
        });
    }
}

/// Transport label only — never a URL with credentials or a raw provider body.
fn provider_transport(base_url: &str) -> &'static str {
    let base = base_url.trim();
    if base.starts_with("http+unix://") || base.starts_with("unix:") {
        "unix"
    } else {
        "tcp"
    }
}

/// Decision gateway view. Cached counters and last error only: no network.
fn decisions_status(config: &MnemosConfig) -> Value {
    let dc = &config.decisions;
    let instance_id = config.transport.instance_id.clone();
    match crate::gateway::active_gateway_status() {
        Some(status) => serde_json::json!({
            "enabled": true,
            "provider": status.provider,
            "model": status.model,
            "transport": status.transport,
            "instance_id": instance_id,
            "cache_hits": status.cache_hits,
            "cache_misses": status.cache_misses,
            "degraded": status.degraded,
            "degraded_kinds": status.degraded_kinds,
            "last_error": status.last_error,
            "cost_today": 0.0,
            "cost_note": "usage records are not exposed by the cached gateway status",
        }),
        None => {
            let reason = if dc.enabled {
                "decision gateway unavailable (provider misconfigured; see startup warning)"
            } else {
                "decisions disabled (MNEMOS_DECISION_ENABLED=0 or no MNEMOS_DECISION_BASE_URL)"
            };
            serde_json::json!({
                "enabled": false,
                "reason": reason,
                "provider": "none",
                "model": dc.model,
                "transport": mnemos_core::decision_transport(&dc.base_url),
                "instance_id": instance_id,
                "cache_hits": 0,
                "cache_misses": 0,
                "degraded": true,
                "degraded_kinds": [],
                "last_error": null,
                "cost_today": 0.0,
            })
        }
    }
}


/// Learning-state summary for the `status` command (agent-visible).
///
/// Reports how much feedback has accumulated, whether the model is the shipped
/// seed or a locally-trained one, and the currently resolved blend alpha, so an
/// agent can *observe* learning without having to manage it.
fn learning_status() -> Value {
    let model_path = std::env::var("MNEMOS_RERANKER_MODEL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "./data/helix/reranker.json".to_string());
    let local = mnemos_reranker::RerankerModel::load(&model_path);
    let (model_state, trained_samples, reward_events) = match &local {
        Some(m) => ("local", m.trained_samples, m.reward_events),
        None => ("seed", 0, 0),
    };
    let raw = std::env::var("MNEMOS_RERANKER_ALPHA").ok();
    let min_pairs = std::env::var("MNEMOS_RERANKER_MIN_PAIRS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(500);
    let max_alpha = std::env::var("MNEMOS_RERANKER_MAX_ALPHA")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| (0.0..=1.0).contains(v))
        .unwrap_or(0.5);
    let alpha = mnemos_reranker::RerankerModel::resolve_alpha(
        raw.as_deref(),
        reward_events,
        min_pairs,
        max_alpha,
    );
    let online = match std::env::var("MNEMOS_RERANKER_ONLINE")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        None | Some("") => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
    };
    serde_json::json!({
        "model": model_state,
        "trained_samples": trained_samples,
        "reward_events": reward_events,
        "alpha": (alpha * 1000.0).round() / 1000.0,
        "alpha_mode": raw.unwrap_or_else(|| "auto".to_string()),
        "min_pairs_for_full_alpha": min_pairs,
        "online_finetuning": online,
        "state": if alpha <= 0.0 { "shadow" } else { "active" },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> MnemosConfig {
        MnemosConfig::from_env().expect("config loads from env")
    }

    #[test]
    fn status_payload_keeps_legacy_keys_and_adds_all_blocks() {
        let cfg = config();
        let out = status_value(
            serde_json::json!({"ok": true, "stats": {}}),
            serde_json::json!({"ok": true, "dim": 384, "provider": "openai"}),
            serde_json::json!({"ok": true, "provider": "openai", "note": "instant"}),
            &cfg,
        );
        for key in [
            "storage",
            "learning",
            "embedding",
            "llm",
            "decisions",
            "providers",
            "indexes",
            "artifacts",
            "transport",
        ] {
            assert!(out.get(key).is_some(), "missing status key {key}");
        }
        // Legacy keys must survive the additive extension.
        assert_eq!(out["storage"]["ok"], true);
        assert!(out["learning"].get("alpha").is_some());
        assert_eq!(out["embedding"]["dim"], 384);
        assert_eq!(out["llm"]["note"], "instant");
        // The provider aggregate must exist for every provider, even unused:
        // an agent branches on a key being present, not on it being non-zero.
        for provider in ["embedding", "llm", "decisions"] {
            assert!(
                out["providers"].get(provider).is_some(),
                "providers missing {provider}"
            );
            assert!(
                out["providers"][provider].get("calls").is_some(),
                "providers.{provider} missing calls"
            );
        }
        // New blocks carry the operator-facing fields.
        assert!(out["decisions"].get("degraded").is_some());
        assert!(out.get("degraded").and_then(Value::as_bool).is_some());
        assert!(out["decisions"].get("last_error").is_some());
        assert!(out["indexes"].get("dim").is_some());
        assert!(out["artifacts"].get("count").is_some());
        assert!(out["transport"].get("instance_id").is_some());
    }

    #[test]
    fn disabled_gateway_reports_enabled_false_with_reason() {
        let mut cfg = config();
        cfg.decisions.enabled = false;
        let out = decisions_status(&cfg);
        assert_eq!(out["enabled"], false);
        assert_eq!(out["degraded"], true);
        assert!(out["reason"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(out["cache_hits"], 0);
    }

    #[test]
    fn transport_labels_never_leak_credentials() {
        assert_eq!(provider_transport("http+unix:///run/wrap.sock"), "unix");
        assert_eq!(provider_transport("unix:/run/wrap.sock?host=x"), "unix");
        assert_eq!(provider_transport("https://api.example/v1"), "tcp");
        assert_eq!(mnemos_core::decision_transport(""), "none");
        assert_eq!(
            mnemos_core::decision_transport("unix:/run/wrap/llm.sock"),
            "unix:/run/wrap/llm.sock"
        );
    }
}
