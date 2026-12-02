//! Artifact `attach` / `find` field parsing for `/cli` and the HTTP mirror.
//!
//! Same pure-parser discipline as `cli_args`, split by concern so neither
//! file crosses the 500-line cap. Validation lives here, not in handlers.

use std::path::PathBuf;

use mnemos_cli::{AttachRequest, FindOptions};
use serde_json::Value;

use crate::cli_args::{optional_str, required_str};
use crate::request::{get_bool, get_f64_vec, get_u64};

/// String list from a JSON array or a comma-separated string.
pub(crate) fn string_list(req: &Value, key: &str) -> Vec<String> {
    match req.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(text)) => text
            .split(',')
            .map(|piece| piece.trim().to_string())
            .filter(|piece| !piece.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// Unsigned id list from a JSON array (numbers or numeric strings) or CSV.
fn u64_list(req: &Value, key: &str) -> Vec<u64> {
    match req.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| {
                item.as_u64()
                    .or_else(|| item.as_str().and_then(|s| s.trim().parse().ok()))
            })
            .collect(),
        Some(Value::String(text)) => text
            .split(',')
            .filter_map(|piece| piece.trim().parse().ok())
            .collect(),
        _ => Vec::new(),
    }
}

/// Raw bytes as a JSON array of integers (no base64 codec in this crate).
fn byte_vec(req: &Value, key: &str) -> Option<Vec<u8>> {
    req.get(key).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_u64().and_then(|n| u8::try_from(n).ok()))
            .collect()
    })
}

/// Caller-supplied query embedding; absent means "no vector leg", never
/// "embed locally". Reuses the shared float-array getter.
fn embedding_vec(req: &Value, key: &str) -> Option<Vec<f32>> {
    req.get(key)
        .map(|_| get_f64_vec(req, key).into_iter().map(|v| v as f32).collect())
}

/// `engram attach <path> --describe <text> ...`.
pub(crate) fn parse_attach_request(req: &Value) -> Result<AttachRequest, (u16, String)> {
    const USAGE: &str = "attach needs {description}: engram attach <path> --describe <text>";
    Ok(AttachRequest {
        path: optional_str(req, "path").map(PathBuf::from),
        bytes: byte_vec(req, "bytes"),
        staged: None,
        link_url: optional_str(req, "link_url"),
        link_path: optional_str(req, "link_path").map(PathBuf::from),
        title: optional_str(req, "title").unwrap_or_default(),
        description: required_str(req, "description", USAGE)?.to_string(),
        tags: string_list(req, "tags"),
        kind: optional_str(req, "kind").unwrap_or_default(),
        domain: optional_str(req, "domain").unwrap_or_default(),
        attach_to: u64_list(req, "attach_engram"),
        supersedes: get_u64(req, "supersedes"),
        caption: optional_str(req, "caption").unwrap_or_default(),
    })
}

/// `engram find "<query>" [--sha <sha256>] [--limit N] ...`.
pub(crate) fn parse_find_options(req: &Value) -> Result<FindOptions, (u16, String)> {
    const USAGE: &str = "find needs {query} or {sha256}: engram find <query> [--sha <sha256>]";
    let query = optional_str(req, "query");
    let sha256 = optional_str(req, "sha256");
    if query.is_none() && sha256.is_none() {
        return Err((400, USAGE.to_string()));
    }
    Ok(FindOptions {
        query,
        sha256,
        limit: get_u64(req, "limit").unwrap_or(5) as usize,
        domains: string_list(req, "domain"),
        cross_domain: get_bool(req, "cross_domain").unwrap_or(false),
        kind: optional_str(req, "kind"),
        tags: string_list(req, "tag"),
        embedding: embedding_vec(req, "embedding"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn attach_request_keeps_lists_and_optional_source() {
        let parsed = parse_attach_request(&json!({
            "description": "figure",
            "path": "/tmp/fig.png",
            "tags": "a,b",
            "attach_engram": [3, "4"],
            "supersedes": 2
        }))
        .expect("attach request");
        assert_eq!(parsed.description, "figure");
        assert_eq!(parsed.path, Some(PathBuf::from("/tmp/fig.png")));
        assert_eq!(parsed.tags, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(parsed.attach_to, vec![3, 4]);
        assert_eq!(parsed.supersedes, Some(2));
        assert_eq!(parsed.bytes, None);
    }

    #[test]
    fn find_options_forward_the_callers_embedding() {
        let parsed = parse_find_options(&json!({
            "query": "spec",
            "limit": 3,
            "domain": ["medicine"],
            "kind": "document",
            "tag": "review",
            "cross_domain": true,
            "embedding": [0.25, -0.5]
        }))
        .expect("find options");
        assert_eq!(parsed.query.as_deref(), Some("spec"));
        assert_eq!(parsed.limit, 3);
        assert_eq!(parsed.domains, vec!["medicine".to_string()]);
        assert_eq!(parsed.tags, vec!["review".to_string()]);
        assert!(parsed.cross_domain);
        assert_eq!(parsed.embedding, Some(vec![0.25, -0.5]));
    }

    #[test]
    fn find_without_query_or_sha_is_refused() {
        let (status, message) = parse_find_options(&json!({})).expect_err("find must refuse");
        assert_eq!(status, 400);
        assert!(message.contains("find"));
    }
}
