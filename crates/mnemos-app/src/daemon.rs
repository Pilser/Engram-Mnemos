use crate::command::{Command, ForgetKind};

/// Base URL of the running daemon (`MNEMOS_MCP_HOST`/`MNEMOS_MCP_PORT`,
/// default `127.0.0.1:4545`).
pub(crate) fn daemon_base_url() -> String {
    let host = std::env::var("MNEMOS_MCP_HOST")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let port = std::env::var("MNEMOS_MCP_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(4545);
    format!("http://{host}:{port}")
}

/// Optional bearer token for daemon requests (`MNEMOS_MCP_TOKEN`, like the server).
fn daemon_token() -> Option<String> {
    std::env::var("MNEMOS_MCP_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Try the running daemon for one CLI command.
///
/// Returns `Some(exit_code)` when the daemon answered (success or
/// application error), `None` when unreachable so the caller reports
/// "daemon not running". A 600ms health probe avoids hanging when nothing
/// listens. Auth mirrors the server (`Authorization: Bearer` when set).
pub(crate) async fn try_daemon(command: &Command) -> Option<i32> {
    let body = match command {
        Command::Ingest { text, prev_id, seq_pos, document, at, attach } => {
            serde_json::json!({"command": "ingest", "text": text, "prev_id": prev_id, "seq_pos": seq_pos, "document": document, "at": at, "attach": attach})
        }
        Command::Recall { query, limit, follow_seq, depth, dir } => {
            serde_json::json!({"command": "recall", "query": query, "limit": limit, "follow_seq": follow_seq, "depth": depth, "dir": dir})
        }
        Command::Reward { score, attributions, recall_id } => {
            serde_json::json!({"command": "reward", "score": score, "attributions": attributions, "recall_id": recall_id})
        }
        // Graph-mutation bodies are forwarded like the older commands so no
        // CLI invocation opens a second embedded handle while a daemon runs.
        // The daemon-side `/cli` handlers are a follow-up (WP-12).
        Command::Link { from, to, label, caption, ord } => {
            serde_json::json!({"command": "link", "from": from, "to": to, "label": label, "caption": caption, "ord": ord})
        }
        Command::Unlink { from, to, label, edge_id } => {
            serde_json::json!({"command": "unlink", "from": from, "to": to, "label": label, "edge_id": edge_id})
        }
        Command::Links { id } => serde_json::json!({"command": "links", "id": id}),
        Command::Update { id, title, description, domain } => {
            serde_json::json!({"command": "update", "id": id, "title": title, "description": description, "domain": domain})
        }
        Command::Forget { kind, id, hard, delete_bytes, force } => {
            let kind = match kind {
                ForgetKind::Engram => "engram",
                ForgetKind::Document => "document",
                ForgetKind::Artifact => "artifact",
            };
            serde_json::json!({"command": "forget", "kind": kind, "id": id, "hard": hard, "delete_bytes": delete_bytes, "force": force})
        }
        Command::DocumentCreate { title, description, domain, source_artifact } => {
            serde_json::json!({"command": "document", "op": "create", "title": title, "description": description, "domain": domain, "source_artifact": source_artifact})
        }
        Command::DocumentInfo { id } => {
            serde_json::json!({"command": "document", "op": "info", "id": id})
        }
        Command::DocumentForget { id, hard } => {
            serde_json::json!({"command": "document", "op": "forget", "id": id, "hard": hard})
        }
        Command::Consolidate => serde_json::json!({"command": "consolidate", "aggressive": true}),
        Command::Setup => {
            serde_json::json!({"command": "setup"})
        }
        Command::Stats => serde_json::json!({"command": "stats"}),
        Command::Status => serde_json::json!({"command": "status"}),
        _ => return None,
    };
    let client = reqwest::Client::new();
    let base = daemon_base_url();
    let health = tokio::time::timeout(
        std::time::Duration::from_millis(600),
        client.get(format!("{base}/health")).send(),
    )
    .await
    .ok()?
    .ok()?;
    if !health.status().is_success() {
        return None;
    }
    let mut post = client.post(format!("{base}/cli")).json(&body);
    if let Some(token) = daemon_token() {
        post = post.bearer_auth(token);
    }
    let resp = tokio::time::timeout(std::time::Duration::from_secs(120), post.send())
        .await
        .ok()?
        .ok()?;
    let json: serde_json::Value = resp.json().await.ok()?;
    if json.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        match command {
            Command::Ingest { document: Some(_), .. } => {
                // A document chunk returns both the id and its position.
                println!("{}", json.get("data").unwrap_or(&serde_json::Value::Null));
                Some(0)
            }
            Command::Ingest { .. } => {
                println!("{}", json.get("data").and_then(|d| d.get("engram_id")).map_or(String::new(), ToString::to_string));
                Some(0)
            }
            Command::Reward { .. } => {
                println!("reward applied (daemon)");
                Some(0)
            }
            Command::Recall { follow_seq: Some(_), .. } => {
                // Sequential chain walk (not a relevance query).
                println!("{}", json.get("data").unwrap_or(&serde_json::Value::Null));
                Some(0)
            }
            Command::Recall { .. } => {
                let data = json.get("data").unwrap_or(&serde_json::Value::Null);
                let empty = data
                    .get("results")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(Vec::is_empty);
                if empty {
                    println!("I don't know");
                } else {
                    println!("{data}");
                }
                Some(0)
            }
            _ => {
                println!("{}", json.get("data").unwrap_or(&serde_json::Value::Null));
                Some(0)
            }
        }
    } else {
        eprintln!(
            "engram: daemon error: {}",
            json.get("error").and_then(|v| v.as_str()).unwrap_or("unknown")
        );
        Some(1)
    }
}
