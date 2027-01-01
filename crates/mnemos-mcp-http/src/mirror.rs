//! Machine-readable HTTP mirror of the local CLI commands.

use std::sync::Arc;

use mnemos_cli::Cli;

use crate::{
    body_limit::collect_json_body,
    cli_rpc::execute_cli_value,
    request::query_to_json,
    response::mirror_response,
    HttpBody,
};

/// Every callable HTTP mirror path and its CLI command.
///
/// Single source of truth for `mirror_command`, the `/tools` catalog and the
/// drift test, so a route cannot be added without advertising it (or vice
/// versa). `GET /artifact/<id>` is deliberately absent: it is binary and is
/// dispatched before the JSON mirror envelope in `handle_request`.
pub(crate) const MIRROR_COMMANDS: &[(&str, &str)] = &[
    ("/ingest", "ingest"),
    ("/recall", "recall"),
    ("/reward", "reward"),
    ("/consolidate", "consolidate"),
    ("/setup", "setup"),
    ("/stats", "stats"),
    ("/status", "status"),
    ("/feed", "feed"),
    ("/attach", "attach"),
    ("/find", "find"),
    ("/document", "document"),
    ("/link", "link"),
    ("/unlink", "unlink"),
    ("/links", "links"),
    ("/update", "update"),
    ("/forget", "forget"),
    ("/domain", "domain"),
    ("/help", "help"),
];

/// Map a mirror path to its CLI command (callable commands only).
///
/// Process modes (`serve`, `mcp-server`, `mcp-tools`) are not RPCs and are
/// intentionally absent. `/help` is the mirror of `engram --help`.
#[must_use]
pub fn mirror_command(path: &str) -> Option<&'static str> {
    MIRROR_COMMANDS
        .iter()
        .find(|(candidate, _)| *candidate == path)
        .map(|(_, command)| *command)
}

/// Machine-readable mirror of `engram --help` (endpoints + fields).
fn mirror_help() -> serde_json::Value {
    serde_json::json!({
        "usage": "engram <command> [args]  |  HTTP: <METHOD> http://<host>:4545/<command>",
        "capability": "episodic memory with optional sequential story chains (TemporalSequence); every recall must be rewarded via reward (use recall_id from recall); recall answers \"I don't know\" when nothing is relevant; learning is automatic (just recall+reward)",
        "response": "{\"ok\": true, \"data\": <cli-json>} | {\"ok\": false, \"error\": \"<cli message>\"}",
        "commands": {
            "ingest": {"methods": ["GET","POST"], "fields": {"text*": "string", "prev_id?": "u64 (== --seq)", "seq_pos?": "i64 (== --seq-pos)", "domain?": "string (plain: verbatim; sequential: overrides inherited; document chunk: inherits document domain)", "document?": "u64 (chunk)"}, "returns": {"engram_id": "u64", "domain": "string (stored domain, when known)", "chunk_ord?": "i64 (document chunks)"}},
            "recall": {"methods": ["GET","POST"], "fields": {"query*": "string", "limit?": "usize=5 (cap 100)", "offset?": "usize=0 (cap 1000)", "domain?": "string|[string] (omitted admits shared+unsorted)", "cross_domain?": "bool=false", "follow_seq?": "u64 (== --follow-seq)", "depth?": "usize=10 (== --depth)", "dir?": "up|down|both=down (== --dir)"}, "returns": {"results": "[...]", "recall_id": "u64|null", "truncated": "bool", "limit": "usize (effective)", "offset": "usize (effective)"} },
            "reward": {"methods": ["GET","POST"], "fields": {"score*": "f64 -1.0..1.0", "recall_id?": "u64", "attributions?": "[f64] or csv"}, "returns": {"applied": true}},
            "consolidate": {"methods": ["GET","POST"], "fields": {"aggressive?": "bool=false"}, "returns": {"pruned": "u64", "compressed": "u64", "promoted": "u64", "contradictions_linked": "u64"}},
            "setup": {"methods": ["GET","POST"], "fields": {}, "returns": {"dimension": "usize", "message": "string"}},
            "stats": {"methods": ["GET","POST"], "fields": {}, "returns": {"total_engrams": "u64", "contradictions": "u64", "concepts": "u64", "identities": "u64"}},
            "status": {"methods": ["GET","POST"], "fields": {}, "returns": {"storage": "object", "learning": "object", "embedding": "object", "llm": "object"}},
            "help": {"methods": ["GET","POST"], "fields": {}, "returns": "this document"},
            "health": {"methods": ["GET"], "fields": {}, "returns": {"status": "up"}},
            "feed": {"methods": ["GET","POST"], "fields": {"document_id*": "u64", "from?": "usize=0 (chunk_ord cursor)", "limit?": "usize=20 (cap 200)"}, "returns": {"chunks": "[{ord, engram_id, text, artifacts}]", "truncated": "bool", "next_from": "i64|null"}},
            "attach": {"methods": ["GET","POST"], "fields": {"description*": "string", "path?": "string", "bytes?": "[u8]", "link_url?": "string", "link_path?": "string", "title?": "string", "domain?": "string", "kind?": "string", "tags?": "[string] or csv", "attach_engram?": "[u64] or csv", "supersedes?": "u64", "caption?": "string"}, "returns": {"artifact_id": "u64", "deduped": "bool"}},
            "find": {"methods": ["GET","POST"], "fields": {"query?": "string", "sha256?": "string", "limit?": "usize=5 (cap 100)", "offset?": "usize=0 (cap 1000)", "domain?": "string or [string]", "kind?": "string", "tag?": "string or [string]", "cross_domain?": "bool", "embedding?": "[f32] or csv (caller-supplied; never embedded here)"}, "returns": {"results": "[{artifact_id, title, description, kind, domain, score, url, matched}]", "truncated": "bool (measured)", "limit/offset": "effective page window"}},
            "document": {"methods": ["GET","POST"], "fields": {"op*": "create|info|forget", "id?": "u64 (info|forget)", "title?": "string (create)", "description?": "string (create)", "domain?": "string (create)", "source_artifact?": "u64 (create)", "hard?": "bool (forget)"}, "returns": "create -> {document_id}; info -> {document_id, title, next_ord}; forget -> {deleted, bytes_deleted, refused}"},
            "link": {"methods": ["GET","POST"], "fields": {"from*": "u64", "to*": "u64", "label*": "edge label", "caption?": "string", "ord?": "i64=0 (append)"}, "returns": {"linked": true, "already": "bool", "edge_id": "u64|null"}},
            "unlink": {"methods": ["GET","POST"], "fields": {"from*": "u64", "to*": "u64", "label*": "edge label", "edge_id?": "u64"}, "returns": {"unlinked": "bool"}},
            "links": {"methods": ["GET","POST"], "fields": {"id*": "u64", "offset?": "usize=0 (cap 1000)", "limit?": "usize=100 (cap 500)"}, "returns": {"edges": "[{edge_id, from, to, label}]", "total": "usize (all edges)", "truncated": "bool"}},
            "update": {"methods": ["GET","POST"], "fields": {"id*": "u64", "title?": "string", "description?": "string", "domain?": "string"}, "returns": {"updated": "bool", "reembedded": "bool"}},
            "forget": {"methods": ["GET","POST"], "fields": {"kind*": "engram|document|artifact", "id*": "u64", "hard?": "bool", "delete_bytes?": "bool", "force?": "bool"}, "returns": {"deleted": "bool", "bytes_deleted": "bool", "refused": "string|null"}},
            "domain": {"methods": ["GET","POST"], "fields": {"op*": "add|list|review|promote|quarantine|policy", "name?": "string", "description?": "string", "parent?": "string", "id?": "u64 (promote)", "to?": "string (promote)", "quarantine?": "bool", "domain?": "string (policy)", "tau_route_in?": "f64", "tau_route_out?": "f64", "quarantined_only?": "bool (list)", "limit?": "usize list=100(cap200)/review=20(cap100)", "offset?": "usize=0 (cap 1000, list+review)"}, "returns": "op-specific JSON; list -> {domains,total,truncated,limit,offset}, review -> {reviews,truncated,limit,offset}. Sensitivity: list/review read-only-safe; add/promote writer; quarantine/policy operator-sensitive (change recall/routing for everyone)"},
        },
        "not_exposed": ["serve", "mcp-server", "mcp-tools"],
        "binary_exception": "GET /artifact/<id> returns raw bytes (Content-Type from the artifact, strong ETag, 410 Gone when bytes are missing). It is dispatched before this JSON envelope; ?download=1 forces attachment.",
        "streaming_upload": "POST /artifact with Content-Type: application/octet-stream streams the raw body into the CAS; metadata is in query params: description*, title?, domain?, kind?, tag? (repeatable), attach_engram? (repeatable). Exempt from MNEMOS_MAX_BODY_BYTES. Returns the /attach shape.",
        "metadata_routes": "GET /artifact/<id>/meta and /artifact/<id>/info return {ok, data:{artifact_id, sha256, storage, kind, mime, title, size_bytes, attached_to}} as JSON.",
        "body_limit": "JSON bodies on /cli and the mirror routes are capped by MNEMOS_MAX_BODY_BYTES (default 8 MiB); oversized bodies get 413 with an {ok:false,...} envelope. Separate: MNEMOS_ARTIFACTS_MAX_BYTES (256 MiB) caps a single artifact on POST /artifact and on registration; oversized artifacts also get 413.",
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
        // One bounded collector for every JSON mirror route (including
        // `/attach`): `MNEMOS_MAX_BODY_BYTES`, checked before and during read.
        let bytes =
            match collect_json_body(req, mnemos_core::max_body_bytes_from_env()).await {
                Ok(bytes) => bytes,
                Err(rejection) => return rejection.into_response(),
            };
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
            // Caller errors were reported as 500, so an agent that retries 5xx
            // retried a permanent 404 forever. The executor cannot tell the
            // difference, but the message can: these prefixes are set by
            // `MnemosError`'s Display impl, not invented here.
            let status = match status {
                500 if error.starts_with("not found: ") => 404,
                // The request named something that does not exist or is not
                // valid -- not a server fault.
                500 if error.starts_with("config: ") || error.starts_with("internal: ") => 400,
                500 if error.starts_with("storage: ") && error.contains("non-positive value") => 400,
                other => other,
            };
            mirror_response(status, serde_json::json!({"ok": false, "error": error}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_declared_path_maps_to_its_command() {
        for (path, command) in MIRROR_COMMANDS {
            assert_eq!(mirror_command(path), Some(*command), "path {path}");
        }
        // The binary route, the streaming upload and the metadata aliases are
        // not mirror verbs; unknown paths stay unknown.
        assert_eq!(mirror_command("/artifact/42"), None);
        assert_eq!(mirror_command("/artifact"), None);
        assert_eq!(mirror_command("/artifact/42/meta"), None);
        assert_eq!(mirror_command("/artifact/42/info"), None);
        assert_eq!(mirror_command("/nope"), None);
    }

    /// The metadata route is dispatched before `mirror_command`; if it ever
    /// fell through, the mirror parser would answer 400 "needs {query}".
    #[test]
    fn metadata_aliases_are_never_parsed_as_mirror_verbs() {
        for path in ["/artifact/42/meta", "/artifact/42/info"] {
            assert_eq!(mirror_command(path), None, "path {path}");
            assert!(
                crate::artifact_meta::parse_meta_path(path).is_some(),
                "path {path} must be claimed by the metadata route"
            );
        }
    }

    #[test]
    fn help_documents_every_mirror_command() {
        let help = mirror_help();
        let commands = help["commands"].as_object().expect("commands object");
        for (_, command) in MIRROR_COMMANDS {
            assert!(
                commands.contains_key(*command),
                "{command} must appear in mirror_help"
            );
        }
    }
}
