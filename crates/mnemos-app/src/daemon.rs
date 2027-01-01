use mnemos_core::ProviderTransport;

use crate::command::{Command, DomainCommand, ForgetKind};

/// Where the thin CLI client dials the running daemon.
///
/// `MNEMOS_SOCKET` wins over `MNEMOS_MCP_HOST`/`MNEMOS_MCP_PORT`: the daemon
/// may be reachable only through a unix listener when `MNEMOS_TCP_ENABLED=0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DaemonEndpoint {
    /// Client socket path from `MNEMOS_SOCKET`.
    Socket(String),
    /// TCP base URL from `MNEMOS_MCP_HOST`/`MNEMOS_MCP_PORT`.
    Tcp(String),
}

impl DaemonEndpoint {
    /// Human-readable endpoint for the "via daemon" / "not running" messages.
    pub(crate) fn display(&self) -> String {
        match self {
            Self::Socket(path) => format!("unix socket {path}"),
            Self::Tcp(url) => url.clone(),
        }
    }

    /// Base URL understood by `mnemos_decision_gateway::transport_from_base`.
    /// The Host header is supplied for the socket leg (HTTP/1.1 needs one).
    pub(crate) fn base_url(&self) -> String {
        match self {
            Self::Socket(path) => format!("http+unix://{path}?host=localhost"),
            Self::Tcp(url) => url.clone(),
        }
    }
}

/// Pure endpoint selection, kept separate from env reads so it can be tested
/// without mutating process-global state.
fn select_endpoint(socket: &str, host: &str, port: u16) -> DaemonEndpoint {
    let socket = socket.trim();
    if !socket.is_empty() {
        return DaemonEndpoint::Socket(socket.to_string());
    }
    let host = host.trim();
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    DaemonEndpoint::Tcp(format!("http://{host}:{port}"))
}

/// Endpoint of the running daemon, from the environment.
pub(crate) fn daemon_endpoint() -> DaemonEndpoint {
    select_endpoint(
        &std::env::var("MNEMOS_SOCKET").unwrap_or_default(),
        &std::env::var("MNEMOS_MCP_HOST").unwrap_or_default(),
        std::env::var("MNEMOS_MCP_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(4545),
    )
}

/// Display string for the endpoint actually tried, used by `dispatch.rs`.
pub(crate) fn daemon_base_url() -> String {
    daemon_endpoint().display()
}

/// Optional bearer token for daemon requests (`MNEMOS_MCP_TOKEN`, like the server).
fn daemon_token() -> Option<String> {
    std::env::var("MNEMOS_MCP_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Build the `/cli` request body for one forwardable command.
fn daemon_body(command: &Command) -> Option<serde_json::Value> {
    use serde_json::json;
    Some(match command {
        Command::Ingest { text, prev_id, seq_pos, document, at, attach, domain } => {
            json!({"command": "ingest", "text": text, "prev_id": prev_id, "seq_pos": seq_pos, "document": document, "at": at, "attach": attach, "domain": domain})
        }
        Command::Recall { query, limit, follow_seq, depth, dir } => {
            json!({"command": "recall", "query": query, "limit": limit, "follow_seq": follow_seq, "depth": depth, "dir": dir})
        }
        Command::Reward { score, attributions, recall_id } => {
            json!({"command": "reward", "score": score, "attributions": attributions, "recall_id": recall_id})
        }
        // Graph-mutation bodies are forwarded like the older commands so no
        // CLI invocation opens a second embedded handle while a daemon runs.
        // The daemon-side `/cli` handlers are a follow-up (WP-12).
        Command::Link { from, to, label, caption, ord } => {
            json!({"command": "link", "from": from, "to": to, "label": label, "caption": caption, "ord": ord})
        }
        Command::Unlink { from, to, label, edge_id } => {
            json!({"command": "unlink", "from": from, "to": to, "label": label, "edge_id": edge_id})
        }
        Command::Links { id } => json!({"command": "links", "id": id}),
        Command::Update { id, title, description, domain } => {
            json!({"command": "update", "id": id, "title": title, "description": description, "domain": domain})
        }
        Command::Forget { kind, id, hard, delete_bytes, force } => {
            let kind = match kind {
                ForgetKind::Engram => "engram",
                ForgetKind::Document => "document",
                ForgetKind::Artifact => "artifact",
            };
            json!({"command": "forget", "kind": kind, "id": id, "hard": hard, "delete_bytes": delete_bytes, "force": force})
        }
        Command::DocumentCreate { title, description, domain, source_artifact } => {
            json!({"command": "document", "op": "create", "title": title, "description": description, "domain": domain, "source_artifact": source_artifact})
        }
        Command::DocumentInfo { id } => {
            json!({"command": "document", "op": "info", "id": id})
        }
        Command::DocumentForget { id, hard } => {
            json!({"command": "document", "op": "forget", "id": id, "hard": hard})
        }
        Command::Feed { document_id, from, limit } => {
            json!({"command": "feed", "document_id": document_id, "from": from, "limit": limit})
        }
        Command::Domain(op) => match op {
            DomainCommand::Add { name, description, parent } => {
                json!({"command": "domain", "op": "add", "name": name, "description": description, "parent": parent})
            }
            DomainCommand::List { quarantined_only } => {
                json!({"command": "domain", "op": "list", "quarantined_only": quarantined_only})
            }
            DomainCommand::Review { limit } => {
                json!({"command": "domain", "op": "review", "limit": limit})
            }
            DomainCommand::Promote { engram_id, to } => {
                json!({"command": "domain", "op": "promote", "id": engram_id, "to": to})
            }
            DomainCommand::Policy { domain, tau_route_in, tau_route_out } => {
                json!({"command": "domain", "op": "policy", "domain": domain, "tau_route_in": tau_route_in, "tau_route_out": tau_route_out})
            }
            DomainCommand::Quarantine { name, quarantine } => {
                json!({"command": "domain", "op": "quarantine", "name": name, "quarantine": quarantine})
            }
        },
        Command::Attach { path, description, title, domain, kind, tags, attach_engram, supersedes, caption } => {
            json!({"command": "attach", "path": path, "description": description, "title": title, "domain": domain, "kind": kind, "tags": tags, "attach_engram": attach_engram, "supersedes": supersedes, "caption": caption})
        }
        Command::Find { query, sha, limit, domains, kind, tags, cross_domain, embedding } => {
            // Omit absent optional keys. In particular `"embedding": null`
            // would be read by the daemon as *present* (an empty vector),
            // which would run a meaningless vector leg instead of text-only.
            let mut body = json!({
                "command": "find",
                "limit": limit,
                "domain": domains,
                "tag": tags,
                "cross_domain": cross_domain,
            });
            if let Some(query) = query {
                body["query"] = json!(query);
            }
            if let Some(sha) = sha {
                body["sha256"] = json!(sha);
            }
            if let Some(kind) = kind {
                body["kind"] = json!(kind);
            }
            if let Some(embedding) = embedding {
                body["embedding"] = json!(embedding);
            }
            body
        }
        Command::Consolidate => json!({"command": "consolidate", "aggressive": true}),
        Command::Setup => json!({"command": "setup"}),
        Command::Stats => json!({"command": "stats"}),
        Command::Status => json!({"command": "status"}),
        _ => return None,
    })
}

/// Print one daemon response in the CLI's established output shape.
fn daemon_result(command: &Command, json: &serde_json::Value) -> Option<i32> {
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

/// Try the running daemon for one CLI command.
///
/// Returns `Some(exit_code)` when the daemon answered (success or
/// application error), `None` when unreachable so the caller reports
/// "daemon not running". A 600ms reachability probe avoids hanging when
/// nothing listens: TCP sends GET `/health`, unix connects to the socket.
/// Auth mirrors the server (`Authorization: Bearer` when set).
pub(crate) async fn try_daemon(command: &Command) -> Option<i32> {
    let body = daemon_body(command)?;
    match daemon_endpoint() {
        DaemonEndpoint::Tcp(base) => {
            let client = reqwest::Client::new();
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
            daemon_result(command, &json)
        }
        DaemonEndpoint::Socket(path) => {
            // A missing socket refuses immediately; still bounded at 600ms.
            tokio::time::timeout(
                std::time::Duration::from_millis(600),
                tokio::net::UnixStream::connect(&path),
            )
            .await
            .ok()?
            .ok()?;
            // Reuse the shared provider transport for the unix HTTP leg rather
            // than writing a second socket client. Host is required by HTTP/1.1
            // and by the transport constructor.
            let endpoint = DaemonEndpoint::Socket(path.clone());
            let headers = mnemos_decision_gateway::instance_headers(
                &daemon_token().unwrap_or_default(),
                "localhost",
                "engram",
            );
            let transport = mnemos_decision_gateway::transport_from_base(
                &endpoint.base_url(),
                "localhost",
                headers,
            )
            .ok()?;
            let json = tokio::time::timeout(
                std::time::Duration::from_secs(120),
                transport.post_json("/cli", &body),
            )
            .await
            .ok()?
            .ok()?;
            daemon_result(command, &json)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_is_selected_when_set() {
        assert_eq!(
            select_endpoint("/run/engram.sock", "127.0.0.1", 4545),
            DaemonEndpoint::Socket("/run/engram.sock".to_string())
        );
    }

    #[test]
    fn tcp_is_selected_when_socket_unset() {
        assert_eq!(
            select_endpoint("", "127.0.0.1", 4545),
            DaemonEndpoint::Tcp("http://127.0.0.1:4545".to_string())
        );
    }

    #[test]
    fn socket_wins_over_host_and_port_and_is_trimmed() {
        assert_eq!(
            select_endpoint("  /run/daemon.sock  ", "example.test", 9999),
            DaemonEndpoint::Socket("/run/daemon.sock".to_string())
        );
    }

    #[test]
    fn socket_display_names_the_path_that_was_tried() {
        let message = DaemonEndpoint::Socket("/run/engram.sock".to_string()).display();
        assert!(message.contains("/run/engram.sock"), "{message}");
        assert!(message.contains("unix socket"), "{message}");
    }

    #[test]
    fn socket_base_url_is_a_unix_transport_url() {
        let endpoint = DaemonEndpoint::Socket("/run/engram.sock".to_string());
        assert_eq!(
            endpoint.base_url(),
            "http+unix:///run/engram.sock?host=localhost"
        );
    }

    #[test]
    fn tcp_base_url_keeps_the_legacy_shape() {
        let endpoint = DaemonEndpoint::Tcp("http://127.0.0.1:4545".to_string());
        assert_eq!(endpoint.base_url(), "http://127.0.0.1:4545");
    }

    #[test]
    fn find_body_omits_embedding_for_text_only_queries() {
        let command = Command::Find {
            query: Some("spec".to_string()),
            sha: None,
            limit: 5,
            domains: Vec::new(),
            kind: None,
            tags: Vec::new(),
            cross_domain: false,
            embedding: None,
        };
        let body = daemon_body(&command).expect("find body");
        assert!(body.get("embedding").is_none(), "{body}");
        assert_eq!(body["command"], "find");
        assert_eq!(body["query"], "spec");
    }

    #[test]
    fn find_body_forwards_a_supplied_embedding() {
        let command = Command::Find {
            query: Some("spec".to_string()),
            sha: None,
            limit: 5,
            domains: Vec::new(),
            kind: None,
            tags: Vec::new(),
            cross_domain: false,
            embedding: Some(vec![0.1, -0.2]),
        };
        let body = daemon_body(&command).expect("find body");
        let values = body["embedding"].as_array().expect("embedding array");
        assert_eq!(values.len(), 2);
        assert!((values[0].as_f64().expect("float") - 0.1).abs() < 1e-6);
        assert!((values[1].as_f64().expect("float") + 0.2).abs() < 1e-6);
    }
}
