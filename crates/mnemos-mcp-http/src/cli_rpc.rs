//! Direct CLI RPC (`POST /cli`), health, and the shared CLI command executor.

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use mnemos_cli::{Cli, ForgetOptions, ForgetTarget, UpdatePatch, UpdateTarget};

use crate::{
    body_limit::collect_json_body,
    cli_args::{
        parse_attach, parse_attach_request, parse_document_op, parse_domain_op, parse_feed,
        parse_find_options, parse_forget, parse_link, parse_links, parse_unlink, parse_update,
        string_list, DocumentOp, DomainOp,
    },
    request::{get_bool, get_f64, get_f64_vec, get_str, get_u64},
    response::{json_response, mirror_response, HttpBody},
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
    let body = match collect_json_body(req, mnemos_core::max_body_bytes_from_env()).await {
        Ok(bytes) => bytes,
        Err(rejection) => return Some(rejection.into_response()),
    };
    Some(dispatch_cli_rpc(cli, &body).await)
}

/// Map an executor error to an HTTP status. Oversized artifacts are a caller
/// error with a dedicated 413 (from `MNEMOS_ARTIFACTS_MAX_BYTES`); everything
/// else keeps the existing 500 convention of `execute_cli_value`.
fn status_for_error(error: &mnemos_core::MnemosError) -> u16 {
    match error {
        mnemos_core::MnemosError::ArtifactTooLarge { .. } => 413,
        _ => 500,
    }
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
            // A document chunk is still one ingest call on the CLI; the
            // daemon-side dispatch needs all three extra fields to forward.
            // A malformed `document` used to be silently dropped: `get_u64`
            // returns None for -1, "abc", 1.5, null and overflow, so the text
            // was written as a plain memory with no chunk and no warning --
            // the write succeeded and the document association vanished.
            // Three spellings of one id must not behave three ways.
            let document = match req.get("document") {
                None | Some(serde_json::Value::Null) => None,
                Some(value) => Some(get_u64(req, "document").ok_or_else(|| {
                    (
                        400,
                        format!(
                            "ingest needs document as a positive integer id, got {value}; \
                             omit the field for a plain memory"
                        ),
                    )
                })?),
            };
            if let Some(document) = document {
                let at = get_u64(req, "at").map(|value| value as i64);
                let attach = parse_attach(req);
                return cli
                    .ingest_chunk(text, document, at, &attach)
                    .await
                    .map(|(engram_id, chunk_ord)| {
                        serde_json::json!({"engram_id": engram_id, "chunk_ord": chunk_ord})
                    })
                    .map_err(|e| (500, e.to_string()));
            }
            let prev_id = get_u64(req, "prev_id").or_else(|| get_u64(req, "seq"));
            let seq_pos = get_u64(req, "seq_pos")
                .or_else(|| get_u64(req, "pos"))
                .map(|v| v as i64);
            // `domain` is accepted here and was silently dropped: a caller that
            // named a domain got its memory in `unsorted` with HTTP 200 and no
            // warning, and then could not recall it with that domain.
            let domain = get_str(req, "domain");
            let res = if let Some(pid) = prev_id {
                cli.ingest_sequential(text, Some(pid), seq_pos).await
            } else if let Some(domain) = domain.as_deref() {
                cli.ingest_with_domain(text, Some(domain)).await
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
            if limit == 0 {
                // A bounds answer, not an engine message: the storage layer
                // returned "non-positive value 0", which is an implementation
                // detail that will change.
                return Ok(serde_json::json!({"results": [], "recall_id": serde_json::Value::Null}));
            }
            // Scope must reach the pipeline. Calling `recall` here would use
            // `RecallScope::default()`, which admits only `shared` -- and an
            // ingest with no explicit domain stores the memory in `unsorted`,
            // so a memory written seconds ago would be filtered out before
            // scoring. Accepts `domain` (string or CSV) and `cross_domain`.
            let domains = string_list(req, "domain");
            let cross_domain = get_bool(req, "cross_domain").unwrap_or(false);
            // One locked call: the id belongs to *this* recall. Fetching it
            // separately raced, so two concurrent clients were handed the same
            // id and one client's negative reward buried the other's memory.
            let (results, recall_id) = cli
                .recall_with_domains_and_id(query, limit, domains, cross_domain)
                .await
                .map_err(|e| (500, e.to_string()))?;
            if results.is_empty() {
                return Ok(serde_json::json!({
                    "results": [],
                    "recall_id": serde_json::Value::Null,
                    "message": "I don't know",
                }));
            }
            Ok(serde_json::json!({"results": results, "recall_id": recall_id}))
        }
        "reward" => {
            let score = get_f64(req, "score")
                .ok_or_else(|| (400, "reward needs a score: engram reward <score> [attributions csv]".to_string()))?;
            if !score.is_finite() || !(-1.0..=1.0).contains(&score) {
                // `/help` documents -1.0..1.0. NaN and infinities used to be
                // accepted as `applied: true`: a NaN writes NaN into the EMA
                // and the swallowed write means the caller cannot notice.
                return Err((
                    400,
                    format!("reward score must be finite and within -1.0..=1.0, got {score}"),
                ));
            }
            let res = match get_u64(req, "recall_id") {
                Some(id) => cli.reward_with_id(id, score).await,
                None => {
                    let attr = get_f64_vec(req, "attributions");
                    cli.reward(&attr, score).await
                }
            };
            res.map(|()| serde_json::json!({"applied": true}))
                // An unknown recall_id is a caller error, not a server fault:
                // reporting 500 invites a retry of something permanent.
                .map_err(|e| match e {
                    mnemos_core::MnemosError::NotFound(message) => (404, message),
                    other => (500, other.to_string()),
                })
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
        "status" => crate::status::status_payload(&cli).await,
        "setup" => {
            // Dimension comes from env (EMBEDDING_DIM), never from the request.
            let dimension = mnemos_core::embedding_dim_from_env();
            cli.setup_vector_index(dimension)
                .await
                .map(|s| serde_json::json!({"dimension": dimension, "message": s}))
                .map_err(|e| (500, e.to_string()))
        }
        "link" => {
            let args = parse_link(req)?;
            cli.link(args.from, args.to, &args.label, &args.caption, args.ord)
                .await
                .map(|outcome| serde_json::to_value(&outcome).unwrap_or_default())
                .map_err(|e| (500, e.to_string()))
        }
        "unlink" => {
            let args = parse_unlink(req)?;
            cli.unlink(args.from, args.to, &args.label, args.edge_id)
                .await
                .map(|removed| serde_json::json!({"unlinked": removed}))
                .map_err(|e| (500, e.to_string()))
        }
        "links" => {
            let id = parse_links(req)?;
            cli.links(id)
                .await
                .map(|edges| serde_json::json!({"edges": edges}))
                .map_err(|e| (500, e.to_string()))
        }
        "update" => {
            let args = parse_update(req)?;
            // One id, three possible node labels — same rule as the local CLI.
            let label = cli.node_label(args.id).await.map_err(|e| (500, e.to_string()))?;
            let target = match label.as_str() {
                "Artifact" => UpdateTarget::Artifact(args.id),
                "Document" => UpdateTarget::Document(args.id),
                "Engram" => UpdateTarget::Engram(args.id),
                other => {
                    return Err((
                        400,
                        format!("update needs an Artifact, Document, or Engram id (got {other})"),
                    ));
                }
            };
            let patch = UpdatePatch {
                title: args.title,
                description: args.description,
                domain: args.domain,
                tags: None,
            };
            cli.update(target, patch)
                .await
                .map(|outcome| serde_json::to_value(&outcome).unwrap_or_default())
                .map_err(|e| (500, e.to_string()))
        }
        "forget" => {
            let args = parse_forget(req)?;
            let target = match args.kind.as_str() {
                "engram" => ForgetTarget::Engram(args.id),
                "document" => ForgetTarget::Document(args.id),
                _ => ForgetTarget::Artifact(args.id),
            };
            let opts = ForgetOptions {
                hard: args.hard,
                delete_bytes: args.delete_bytes,
                force: args.force,
            };
            cli.forget(target, opts)
                .await
                .map(|outcome| serde_json::to_value(&outcome).unwrap_or_default())
                .map_err(|e| (500, e.to_string()))
        }
        "document" => match parse_document_op(req)? {
            DocumentOp::Create {
                title,
                description,
                domain,
                source_artifact,
            } => cli
                .document_create(&title, &description, &domain, source_artifact)
                .await
                .map(|id| serde_json::json!({"document_id": id}))
                .map_err(|e| (500, e.to_string())),
            DocumentOp::Info { id } => cli
                .document_info(id)
                .await
                .map(|info| serde_json::to_value(&info).unwrap_or_default())
                .map_err(|e| (500, e.to_string())),
            DocumentOp::Forget { id, hard } => cli
                .document_forget(id, hard)
                .await
                .map(|outcome| serde_json::to_value(&outcome).unwrap_or_default())
                .map_err(|e| (500, e.to_string())),
        },
        "domain" => match parse_domain_op(req)? {
            DomainOp::Add {
                name,
                description,
                parent,
            } => cli
                .domain_add(&name, &description, parent.as_deref())
                .await
                .map(|id| serde_json::json!({"domain_id": id}))
                .map_err(|e| (500, e.to_string())),
            DomainOp::List { quarantined_only } => cli
                .domain_list(quarantined_only)
                .await
                .map(|domains| serde_json::json!({"domains": domains}))
                .map_err(|e| (500, e.to_string())),
            DomainOp::Review { limit } => cli
                .domain_review(limit)
                .await
                .map(|reviews| serde_json::json!({"reviews": reviews}))
                .map_err(|e| (500, e.to_string())),
            DomainOp::Promote { engram_id, to } => cli
                .domain_promote(engram_id, &to)
                .await
                .map(|()| serde_json::json!({"promoted": true}))
                .map_err(|e| (500, e.to_string())),
            DomainOp::Quarantine { name, quarantine } => cli
                .domain_set_quarantine(&name, quarantine)
                .await
                .map(|()| serde_json::json!({"quarantined": quarantine}))
                .map_err(|e| (500, e.to_string())),
            DomainOp::Policy {
                domain,
                tau_route_in,
                tau_route_out,
            } => cli
                .domain_set_policy(&domain, tau_route_in, tau_route_out)
                .await
                .map(|()| serde_json::json!({"policy": true}))
                .map_err(|e| (500, e.to_string())),
        },
        "feed" => {
            let (document_id, from, limit) = parse_feed(req)?;
            cli.feed(document_id, from, limit)
                .await
                .map(|chunks| serde_json::json!({"chunks": chunks}))
                .map_err(|e| (500, e.to_string()))
        }
        "attach" => {
            let request = parse_attach_request(req)?;
            cli.attach(request)
                .await
                .map(|outcome| serde_json::to_value(&outcome).unwrap_or_default())
                .map_err(|e| {
                    let status = status_for_error(&e);
                    (status, e.to_string())
                })
        }
        "find" => {
            let options = parse_find_options(req)?;
            cli.find_artifacts(options)
                .await
                .map(|hits| serde_json::json!({"results": hits}))
                .map_err(|e| (500, e.to_string()))
        }
        other => Err((
            400,
            format!(
                "unknown command {other:?} (ingest|recall|reward|consolidate|setup|stats|status|link|unlink|links|update|forget|document|domain|feed|attach|find)"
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
        Err((status, error)) => {
            mnemos_telemetry::global().record("mnemos-mcp-http", "cli_rpc", false, &error);
            if status == 413 {
                // New caller-error case: the legacy endpoint stays 200 for
                // everything else, but an oversized artifact must be a 413.
                mirror_response(413, serde_json::json!({"ok": false, "error": error}))
            } else {
                json_response(serde_json::json!({"ok": false, "error": error}))
            }
        }
    }
}

/// One telemetry gauge as a whole number (0 when unset).
fn gauge(name: &str) -> u64 {
    mnemos_telemetry::snapshot()
        .get("gauges")
        .and_then(|g| g.get(name))
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0) as u64
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// Regression: the `recall` arm must forward scope.
    ///
    /// Calling `Cli::recall` instead of `Cli::recall_with_domains` hardcodes
    /// `RecallScope::default()`, which admits only `shared`. Ingest with no
    /// explicit domain stores the memory in `unsorted`, so a memory written
    /// seconds earlier was filtered out before scoring and the caller was told
    /// "I don't know". Observed against a live daemon: the telemetry showed
    /// `requested=5 fetched=4 in_scope=0`.
    #[test]
    fn recall_arm_reads_domain_and_cross_domain() {
        use crate::cli_args::string_list;
        use crate::request::get_bool;

        let req = json!({"query": "x", "domain": ["unsorted"], "cross_domain": true});
        assert_eq!(string_list(&req, "domain"), vec!["unsorted".to_string()]);
        assert_eq!(get_bool(&req, "cross_domain"), Some(true));

        // CSV form, because the shell passes `--domain a,b`.
        let csv = json!({"query": "x", "domain": "unsorted,shared"});
        assert_eq!(
            string_list(&csv, "domain"),
            vec!["unsorted".to_string(), "shared".to_string()]
        );

        // Absent scope must stay absent: an empty list means "no explicit
        // request", and the keyword arm is what decides the default.
        let bare = json!({"query": "x"});
        assert!(string_list(&bare, "domain").is_empty());
        assert_eq!(get_bool(&bare, "cross_domain"), None);
    }
}
