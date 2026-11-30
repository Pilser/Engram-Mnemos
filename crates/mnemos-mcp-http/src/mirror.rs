//! Machine-readable HTTP mirror of the local CLI commands.

use std::sync::Arc;

use mnemos_cli::Cli;

use crate::{
    cli_rpc::execute_cli_value,
    request::query_to_json,
    response::mirror_response,
    HttpBody,
};

/// Map a mirror path to its CLI command (callable commands only).
///
/// Process modes (`serve`, `mcp-server`, `mcp-tools`) are not RPCs and are
/// intentionally absent. `/help` is the mirror of `engram --help`.
#[must_use]
pub fn mirror_command(path: &str) -> Option<&'static str> {
    match path {
        "/ingest" => Some("ingest"),
        "/recall" => Some("recall"),
        "/reward" => Some("reward"),
        "/consolidate" => Some("consolidate"),
        "/setup" => Some("setup"),
        "/stats" => Some("stats"),
        "/status" => Some("status"),
        "/train-reranker" => Some("train-reranker"),
        "/help" => Some("help"),
        _ => None,
    }
}

/// Machine-readable mirror of `engram --help` (endpoints + fields).
fn mirror_help() -> serde_json::Value {
    serde_json::json!({
        "usage": "engram <command> [args]  |  HTTP: <METHOD> http://<host>:4545/<command>",
        "capability": "episodic memory with optional sequential story chains (TemporalSequence); every recall must be rewarded via reward (use recall_id from recall); recall answers \"I don't know\" when nothing is relevant; learning is automatic (just recall+reward)",
        "response": "{\"ok\": true, \"data\": <cli-json>} | {\"ok\": false, \"error\": \"<cli message>\"}",
        "commands": {
            "ingest": {"methods": ["GET","POST"], "fields": {"text*": "string", "prev_id?": "u64 (== --seq)", "seq_pos?": "i64 (== --seq-pos)"}, "returns": {"engram_id": "u64"}},
            "recall": {"methods": ["GET","POST"], "fields": {"query*": "string", "limit?": "usize=5", "follow_seq?": "u64 (== --follow-seq)", "depth?": "usize=10 (== --depth)", "dir?": "up|down|both=down (== --dir)"}, "returns": {"results": "[...]", "recall_id": "u64|null"} },
            "reward": {"methods": ["GET","POST"], "fields": {"score*": "f64 -1.0..1.0", "recall_id?": "u64", "attributions?": "[f64] or csv"}, "returns": {"applied": true}},
            "consolidate": {"methods": ["GET","POST"], "fields": {"aggressive?": "bool=false"}, "returns": {"pruned": "u64", "compressed": "u64", "promoted": "u64", "contradictions_linked": "u64"}},
            "setup": {"methods": ["GET","POST"], "fields": {}, "returns": {"dimension": "usize", "message": "string"}},
            "stats": {"methods": ["GET","POST"], "fields": {}, "returns": {"total_engrams": "u64", "contradictions": "u64", "concepts": "u64", "identities": "u64"}},
            "status": {"methods": ["GET","POST"], "fields": {}, "returns": {"storage": "object", "learning": "object", "embedding": "object", "llm": "object"}},
            "train-reranker": {"methods": ["GET","POST"], "fields": {}, "returns": {"model": "string", "pairs": "usize", "trained_samples": "u64"}},
            "help": {"methods": ["GET","POST"], "fields": {}, "returns": "this document"},
            "health": {"methods": ["GET"], "fields": {}, "returns": {"status": "up"}},
        },
        "not_exposed": ["serve", "mcp-server", "mcp-tools"],
        "note": "learning is load-bearing: recall returns recall_id; reward it (score -1.0..1.0) exactly like the local CLI. Unrewarded remote recall == unrewarded local recall.",
    })
}

/// Handle a mirrored CLI endpoint (GET query or POST JSON body).
pub(crate) async fn handle_mirror(
    cli: &Arc<Cli>,
    command: &str,
    method: &hyper::Method,
    req: hyper::Request<hyper::body::Incoming>,
    peer: &str,
) -> hyper::Response<HttpBody> {
    if !matches!(*method, hyper::Method::GET | hyper::Method::POST) {
        return mirror_response(
            405,
            serde_json::json!({"ok": false, "error": "method not allowed (use GET or POST)"}),
        );
    }
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    let mut payload = query_to_json(query.as_deref());
    if *method == hyper::Method::POST {
        match http_body_util::BodyExt::collect(req.into_body()).await {
            Ok(body) => {
                let bytes = body.to_bytes();
                if !bytes.is_empty() {
                    match serde_json::from_slice::<serde_json::Value>(&bytes) {
                        Ok(serde_json::Value::Object(map)) => {
                            if let Some(obj) = payload.as_object_mut() {
                                for (k, v) in map {
                                    obj.insert(k, v);
                                }
                            }
                        }
                        Ok(_) => {
                            return mirror_response(
                                400,
                                serde_json::json!({"ok": false, "error": "body must be a JSON object"}),
                            );
                        }
                        Err(e) => {
                            return mirror_response(
                                400,
                                serde_json::json!({"ok": false, "error": format!("bad json: {e}")}),
                            );
                        }
                    }
                }
            }
            Err(e) => {
                return mirror_response(
                    400,
                    serde_json::json!({"ok": false, "error": format!("read body: {e}")}),
                );
            }
        }
    }
    // Log every remote call to stdout (host telemetry reads it).
    eprintln!(
        "engram-api: {} {} from {} at {}",
        method,
        path,
        peer,
        chrono::Utc::now().to_rfc3339()
    );
    if command == "help" {
        return mirror_response(200, serde_json::json!({"ok": true, "data": mirror_help()}));
    }
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("command".to_string(), serde_json::json!(command));
    }
    match execute_cli_value(cli, &payload).await {
        Ok(data) => mirror_response(200, serde_json::json!({"ok": true, "data": data})),
        Err((status, error)) => {
            mnemos_telemetry::global().record("mnemos-mcp-http", "mirror", false, &error);
            mirror_response(status, serde_json::json!({"ok": false, "error": error}))
        }
    }
}
