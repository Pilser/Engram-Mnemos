//! Direct CLI RPC (`POST /cli`), health, and the shared CLI command executor.

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use mnemos_cli::Cli;

use crate::{
    request::{get_bool, get_f64, get_f64_vec, get_str, get_u64},
    response::{json_response, HttpBody},
    serve::learning_summary,
    CLI_RPC_PATH, HEALTH_PATH,
};

/// Handle `GET /health` and `POST /cli` against the persistent daemon
/// `Cli`. Returns `Some(response)` if the path is a local route.
pub(crate) async fn handle_local(
    cli: &Arc<Cli>,
    path: &str,
    method: &hyper::Method,
    req: hyper::Request<hyper::body::Incoming>,
) -> Option<hyper::Response<HttpBody>> {
    let clean = path.split(['?', '#']).next().unwrap_or(path);
    if clean == HEALTH_PATH {
        return Some(if *method == hyper::Method::GET {
            // Wake check: must not touch the DB.
            json_response(serde_json::json!({"ok": true, "data": {"status": "up"}}))
        } else {
            hyper::Response::builder()
                .status(hyper::StatusCode::METHOD_NOT_ALLOWED)
                .body(Full::new(Bytes::from_static(b"method not allowed")).boxed())
                .expect("405 builds")
        });
    }
    if clean != CLI_RPC_PATH {
        return None;
    }
    if *method != hyper::Method::POST {
        return Some(
            hyper::Response::builder()
                .status(hyper::StatusCode::METHOD_NOT_ALLOWED)
                .body(Full::new(Bytes::from_static(b"method not allowed")).boxed())
                .expect("405 builds"),
        );
    }
    let body = match http_body_util::BodyExt::collect(req.into_body()).await {
        Ok(b) => b.to_bytes(),
        Err(e) => {
            return Some(json_response(serde_json::json!({"ok": false, "error": format!("read body: {e}")})));
        }
    };
    Some(dispatch_cli_rpc(cli, &body).await)
}

/// Execute one CLI command against the running daemon's `Cli`, returning the
/// command's structured output or `(http_status, error_message)`.
///
/// Mirrors the CLI exactly: same defaults, same result keys, same messages.
pub(crate) async fn execute_cli_value(
    cli: &Arc<Cli>,
    req: &serde_json::Value,
) -> Result<serde_json::Value, (u16, String)> {
    let command = get_str(req, "command").unwrap_or("");
    match command {
        "ingest" => {
            let text = get_str(req, "text")
                .ok_or_else(|| (400, "ingest needs {text}".to_string()))?;
            if text.trim().is_empty() {
                return Err((
                    400,
                    "ingest needs text: engram ingest <text...>".to_string(),
                ));
            }
            let prev_id = get_u64(req, "prev_id").or_else(|| get_u64(req, "seq"));
            let seq_pos = get_u64(req, "seq_pos")
                .or_else(|| get_u64(req, "pos"))
                .map(|v| v as i64);
            let res = if let Some(pid) = prev_id {
                cli.ingest_sequential(text, Some(pid), seq_pos).await
            } else {
                cli.ingest(text).await
            };
            res.map(|id| serde_json::json!({"engram_id": id}))
                .map_err(|e| (500, e.to_string()))
        }
        "recall" => {
            if let Some(sid) = get_u64(req, "follow_seq") {
                let depth = get_u64(req, "depth")
                    .or_else(|| get_u64(req, "seq_depth"))
                    .unwrap_or(10) as usize;
                let dir = get_str(req, "dir")
                    .or_else(|| get_str(req, "seq_dir"))
                    .unwrap_or("down");
                if !matches!(dir, "up" | "down" | "both") {
                    return Err((400, "--dir must be up|down|both".to_string()));
                }
                return cli
                    .follow_sequence(sid, depth, dir)
                    .await
                    .map(|chain| {
                        serde_json::json!({
                            "sequential_chain": chain,
                            "start_id": sid,
                            "depth": depth,
                            "dir": dir,
                        })
                    })
                    .map_err(|e| (500, e.to_string()));
            }
            let query = get_str(req, "query")
                .ok_or_else(|| (400, "recall needs a query: engram recall <query...> [--limit N]".to_string()))?;
            if query.trim().is_empty() {
                return Err((
                    400,
                    "recall needs a query: engram recall <query...> [--limit N]".to_string(),
                ));
            }
            let limit = get_u64(req, "limit").unwrap_or(5) as usize;
            let results = cli.recall(query, limit).await.map_err(|e| (500, e.to_string()))?;
            if results.is_empty() {
                return Ok(serde_json::json!({
                    "results": [],
                    "recall_id": serde_json::Value::Null,
                    "message": "I don't know",
                }));
            }
            let recall_id = cli.last_recall_id().await;
            Ok(serde_json::json!({"results": results, "recall_id": recall_id}))
        }
        "reward" => {
            let score = get_f64(req, "score")
                .ok_or_else(|| (400, "reward needs a score: engram reward <score> [attributions csv]".to_string()))?;
            let res = match get_u64(req, "recall_id") {
                Some(id) => cli.reward_with_id(id, score).await,
                None => {
                    let attr = get_f64_vec(req, "attributions");
                    cli.reward(&attr, score).await
                }
            };
            res.map(|()| serde_json::json!({"applied": true}))
                .map_err(|e| (500, e.to_string()))
        }
        "consolidate" => {
            let aggressive = get_bool(req, "aggressive").unwrap_or(false);
            cli.consolidate_aggressive(aggressive)
                .await
                .map(|r| serde_json::to_value(&r).unwrap_or_default())
                .map_err(|e| (500, e.to_string()))
        }
        "stats" => cli
            .stats()
            .await
            .map(|s| serde_json::to_value(&s).unwrap_or_default())
            .map_err(|e| (500, e.to_string())),
        "status" => match cli.stats().await {
            Ok(stats) => Ok(serde_json::json!({
                "storage": {"ok": true, "stats": stats},
                "learning": learning_summary(),
                "embedding": {"ok": true, "note": "daemon: live ping via provider"},
                "llm": {"ok": true, "note": "daemon: live ping via provider"},
            })),
            Err(e) => Err((500, e.to_string())),
        },
        "setup" => {
            // Dimension comes from env (EMBEDDING_DIM), never from the request.
            let dimension = mnemos_core::embedding_dim_from_env();
            cli.setup_vector_index(dimension)
                .await
                .map(|s| serde_json::json!({"dimension": dimension, "message": s}))
                .map_err(|e| (500, e.to_string()))
        }
        "train-reranker" => {
            let log_path = std::env::var("MNEMOS_FEEDBACK_LOG")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "./data/helix/feedback.jsonl".to_string());
            let model_path = std::env::var("MNEMOS_RERANKER_MODEL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "./data/helix/reranker.json".to_string());
            mnemos_reranker::train_from_log(&log_path, &model_path).map_err(|e| (400, e))
        }
        other => Err((
            400,
            format!(
                "unknown command {other:?} (ingest|recall|reward|consolidate|setup|stats|status|train-reranker)"
            ),
        )),
    }
}

/// `POST /cli` — command name in the body's `command` field. Always HTTP 200
/// with `{"ok": true|false, ...}` (legacy behaviour, kept for compatibility).
async fn dispatch_cli_rpc(cli: &Arc<Cli>, body: &[u8]) -> hyper::Response<HttpBody> {
    let req: serde_json::Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => {
            mnemos_telemetry::global().record(
                "mnemos-mcp-http",
                "cli_rpc",
                false,
                &format!("bad json: {e}"),
            );
            return json_response(
                serde_json::json!({"ok": false, "error": format!("bad json: {e}")}),
            );
        }
    };
    match execute_cli_value(cli, &req).await {
        Ok(data) => json_response(serde_json::json!({"ok": true, "data": data})),
        Err((_status, error)) => {
            mnemos_telemetry::global().record("mnemos-mcp-http", "cli_rpc", false, &error);
            json_response(serde_json::json!({"ok": false, "error": error}))
        }
    }
}
