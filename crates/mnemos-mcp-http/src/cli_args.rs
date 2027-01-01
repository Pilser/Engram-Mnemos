//! Pure field parsers for the daemon `/cli` RPC.
//!
//! Validation lives here (not in the handlers) so "missing required field"
//! can be tested without constructing a live `Cli`. Every parser returns the
//! same `(status, message)` shape the executor propagates.

use serde_json::Value;

use crate::request::{get_bool, get_str, get_u64};

/// Hard server-side ceilings for paged surfaces. A requested `limit` above
/// the cap is clamped to it and the reply carries `truncated: true` — the
/// cut is never silent. `offset` is clamped the same way.
pub(crate) const MAX_RECALL_LIMIT: usize = 100;
pub(crate) const MAX_FIND_LIMIT: usize = 100;
pub(crate) const MAX_LINKS_LIMIT: usize = 500;
pub(crate) const MAX_DOMAIN_LIST_LIMIT: usize = 200;
pub(crate) const MAX_DOMAIN_REVIEW_LIMIT: usize = 100;
pub(crate) const MAX_FEED_LIMIT: usize = 200;
pub(crate) const MAX_PAGE_OFFSET: usize = 1_000;

/// Clamp a requested limit to `[0, cap]`.
pub(crate) fn clamp_limit(requested: usize, cap: usize) -> usize {
    requested.min(cap)
}

/// Clamp a requested offset to `[0, MAX_PAGE_OFFSET]`.
pub(crate) fn clamp_offset(requested: usize) -> usize {
    requested.min(MAX_PAGE_OFFSET)
}

// Artifact parsers live in their own module to keep this file under 500
// lines; re-exported here so `cli_rpc` imports all field parsers from one path.
pub(crate) use crate::artifact_args::{parse_attach_request, parse_find_options, string_list};

/// A required string, rejecting a blank value with a usage hint.
pub(crate) fn required_str<'a>(
    req: &'a Value,
    key: &str,
    usage: &str,
) -> Result<&'a str, (u16, String)> {
    get_str(req, key)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| (400, format!("{usage}: missing {key}")))
}

/// A required unsigned id, accepting numbers and numeric strings.
fn required_u64(req: &Value, key: &str, usage: &str) -> Result<u64, (u16, String)> {
    get_u64(req, key).ok_or_else(|| (400, format!("{usage}: missing {key}")))
}

pub(crate) fn optional_str(req: &Value, key: &str) -> Option<String> {
    get_str(req, key).map(str::to_string)
}

/// `engram link <from> <to> --as <label> [--caption ...] [--ord N]`.
pub(crate) struct LinkArgs {
    pub(crate) from: u64,
    pub(crate) to: u64,
    pub(crate) label: String,
    pub(crate) caption: String,
    pub(crate) ord: i64,
}

pub(crate) fn parse_link(req: &Value) -> Result<LinkArgs, (u16, String)> {
    const USAGE: &str = "link needs {from, to, label}: engram link <from> <to> --as <label>";
    Ok(LinkArgs {
        from: required_u64(req, "from", USAGE)?,
        to: required_u64(req, "to", USAGE)?,
        label: required_str(req, "label", USAGE)?.to_string(),
        caption: get_str(req, "caption").unwrap_or("").to_string(),
        ord: get_u64(req, "ord").unwrap_or(0) as i64,
    })
}

/// `engram unlink <from> <to> --as <label> [--edge-id N]`.
pub(crate) struct UnlinkArgs {
    pub(crate) from: u64,
    pub(crate) to: u64,
    pub(crate) label: String,
    pub(crate) edge_id: Option<u64>,
}

pub(crate) fn parse_unlink(req: &Value) -> Result<UnlinkArgs, (u16, String)> {
    const USAGE: &str =
        "unlink needs {from, to, label}: engram unlink <from> <to> --as <label>";
    Ok(UnlinkArgs {
        from: required_u64(req, "from", USAGE)?,
        to: required_u64(req, "to", USAGE)?,
        label: required_str(req, "label", USAGE)?.to_string(),
        edge_id: get_u64(req, "edge_id"),
    })
}

/// `engram links <id> [--offset N] [--limit N]` → `(id, offset, limit)`.
pub(crate) fn parse_links(req: &Value) -> Result<(u64, usize, usize), (u16, String)> {
    Ok((
        required_u64(req, "id", "links needs {id}: engram links <id>")?,
        clamp_offset(get_u64(req, "offset").unwrap_or(0) as usize),
        clamp_limit(
            get_u64(req, "limit").unwrap_or(100) as usize,
            MAX_LINKS_LIMIT,
        ),
    ))
}

/// `engram update <id> [--title ...] [--description ...] [--domain ...]`.
pub(crate) struct UpdateArgs {
    pub(crate) id: u64,
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) domain: Option<String>,
}

pub(crate) fn parse_update(req: &Value) -> Result<UpdateArgs, (u16, String)> {
    Ok(UpdateArgs {
        id: required_u64(req, "id", "update needs {id}: engram update <id>")?,
        title: optional_str(req, "title"),
        description: optional_str(req, "description"),
        domain: optional_str(req, "domain"),
    })
}

/// `engram forget engram|document|artifact <id> [--hard] [--delete-bytes] [--force]`.
pub(crate) struct ForgetArgs {
    pub(crate) kind: String,
    pub(crate) id: u64,
    pub(crate) hard: bool,
    pub(crate) delete_bytes: bool,
    pub(crate) force: bool,
}

pub(crate) fn parse_forget(req: &Value) -> Result<ForgetArgs, (u16, String)> {
    const USAGE: &str =
        "forget needs {kind, id}: engram forget engram|document|artifact <id>";
    let kind = required_str(req, "kind", USAGE)?.to_string();
    if !matches!(kind.as_str(), "engram" | "document" | "artifact") {
        return Err((
            400,
            format!("unknown forget kind {kind:?}; use engram|document|artifact"),
        ));
    }
    Ok(ForgetArgs {
        kind,
        id: required_u64(req, "id", USAGE)?,
        hard: get_bool(req, "hard").unwrap_or(false),
        delete_bytes: get_bool(req, "delete_bytes").unwrap_or(false),
        force: get_bool(req, "force").unwrap_or(false),
    })
}

/// `engram document create|info|forget`.
pub(crate) enum DocumentOp {
    Create {
        title: String,
        description: String,
        domain: String,
        source_artifact: Option<u64>,
    },
    Info {
        id: u64,
    },
    Forget {
        id: u64,
        hard: bool,
    },
}

pub(crate) fn parse_document_op(req: &Value) -> Result<DocumentOp, (u16, String)> {
    let op = required_str(
        req,
        "op",
        "document needs {op}: engram document create|info|forget",
    )?;
    match op {
        "create" => Ok(DocumentOp::Create {
            title: get_str(req, "title").unwrap_or("").to_string(),
            description: get_str(req, "description").unwrap_or("").to_string(),
            domain: get_str(req, "domain").unwrap_or("").to_string(),
            source_artifact: get_u64(req, "source_artifact"),
        }),
        "info" => Ok(DocumentOp::Info {
            id: required_u64(req, "id", "document info needs {id}")?,
        }),
        "forget" => Ok(DocumentOp::Forget {
            id: required_u64(req, "id", "document forget needs {id}")?,
            hard: get_bool(req, "hard").unwrap_or(false),
        }),
        other => Err((
            400,
            format!("unknown document op {other:?}; use create|info|forget"),
        )),
    }
}

/// `engram domain add|list|review|promote|quarantine|policy`.
pub(crate) enum DomainOp {
    Add {
        name: String,
        description: String,
        parent: Option<String>,
    },
    List {
        quarantined_only: bool,
        offset: usize,
        limit: usize,
    },
    Review {
        limit: usize,
        offset: usize,
    },
    Promote {
        engram_id: u64,
        to: String,
    },
    Quarantine {
        name: String,
        quarantine: bool,
    },
    Policy {
        domain: String,
        tau_route_in: f64,
        tau_route_out: f64,
    },
}

pub(crate) fn parse_domain_op(req: &Value) -> Result<DomainOp, (u16, String)> {
    let op = required_str(
        req,
        "op",
        "domain needs {op}: engram domain add|list|review|promote|quarantine|policy",
    )?;
    match op {
        "add" => Ok(DomainOp::Add {
            name: required_str(req, "name", "domain add needs {name}")?.to_string(),
            description: get_str(req, "description").unwrap_or("").to_string(),
            parent: optional_str(req, "parent"),
        }),
        "list" => Ok(DomainOp::List {
            quarantined_only: get_bool(req, "quarantined_only").unwrap_or(false),
            offset: clamp_offset(get_u64(req, "offset").unwrap_or(0) as usize),
            limit: clamp_limit(
                get_u64(req, "limit").unwrap_or(100) as usize,
                MAX_DOMAIN_LIST_LIMIT,
            ),
        }),
        "review" => Ok(DomainOp::Review {
            limit: clamp_limit(
                get_u64(req, "limit").unwrap_or(20) as usize,
                MAX_DOMAIN_REVIEW_LIMIT,
            ),
            offset: clamp_offset(get_u64(req, "offset").unwrap_or(0) as usize),
        }),
        "promote" => Ok(DomainOp::Promote {
            engram_id: required_u64(req, "id", "domain promote needs {id}")?,
            to: required_str(req, "to", "domain promote needs {to}")?.to_string(),
        }),
        "quarantine" => Ok(DomainOp::Quarantine {
            name: required_str(req, "name", "domain quarantine needs {name}")?.to_string(),
            quarantine: get_bool(req, "quarantine").unwrap_or(true),
        }),
        "policy" => Ok(DomainOp::Policy {
            domain: required_str(req, "domain", "domain policy needs {domain}")?.to_string(),
            tau_route_in: required_f64(req, "tau_route_in", "domain policy needs {tau_route_in}")?,
            tau_route_out: required_f64(
                req,
                "tau_route_out",
                "domain policy needs {tau_route_out}",
            )?,
        }),
        other => Err((
            400,
            format!(
                "unknown domain op {other:?}; use add|list|review|promote|quarantine|policy"
            ),
        )),
    }
}

fn required_f64(req: &Value, key: &str, usage: &str) -> Result<f64, (u16, String)> {
    crate::request::get_f64(req, key)
        .ok_or_else(|| (400, format!("{usage}: missing {key}")))
}

/// `--attach <id>[:caption]` from JSON pairs, strings, or a CSV string.
pub(crate) fn parse_attach(req: &Value) -> Vec<(u64, String)> {
    match req.get("attach") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::Array(pair) => {
                    let id = pair
                        .first()
                        .and_then(Value::as_u64)
                        .or_else(|| {
                            pair.first()
                                .and_then(Value::as_str)
                                .and_then(|text| text.trim().parse::<u64>().ok())
                        })?;
                    let caption = pair
                        .get(1)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    Some((id, caption))
                }
                Value::String(text) => parse_attach_text(text).into_iter().next(),
                _ => None,
            })
            .collect(),
        Some(Value::String(text)) => parse_attach_text(text),
        _ => Vec::new(),
    }
}

fn parse_attach_text(text: &str) -> Vec<(u64, String)> {
    text.split(',')
        .filter_map(|piece| {
            let (id, caption) = piece.trim().split_once(':').unwrap_or((piece.trim(), ""));
            let id = id.trim().parse::<u64>().ok()?;
            Some((id, caption.trim().to_string()))
        })
        .collect()
}

/// `engram feed <document_id> [--from N] [--limit N]`.
pub(crate) fn parse_feed(req: &Value) -> Result<(u64, usize, usize), (u16, String)> {
    Ok((
        required_u64(req, "document_id", "feed needs {document_id}")?,
        get_u64(req, "from").unwrap_or(0) as usize,
        clamp_limit(
            get_u64(req, "limit").unwrap_or(20) as usize,
            MAX_FEED_LIMIT,
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_caps_clamp_limit_and_offset() {
        assert_eq!(clamp_limit(10_000, MAX_LINKS_LIMIT), MAX_LINKS_LIMIT);
        assert_eq!(clamp_limit(3, MAX_LINKS_LIMIT), 3);
        assert_eq!(clamp_offset(99_999), MAX_PAGE_OFFSET);
        assert_eq!(clamp_offset(7), 7);
        // Links defaults: offset 0, limit 100.
        let (id, offset, limit) = parse_links(&json!({"id": 9})).expect("links args");
        assert_eq!((id, offset, limit), (9, 0, 100));
        let (id, offset, limit) =
            parse_links(&json!({"id": 9, "offset": 5, "limit": 10_000})).expect("links args");
        assert_eq!((id, offset, limit), (9, 5, MAX_LINKS_LIMIT));
        // Feed cap.
        let (_, _, feed_limit) =
            parse_feed(&json!({"document_id": 1, "limit": 10_000})).expect("feed args");
        assert_eq!(feed_limit, MAX_FEED_LIMIT);
    }

    #[test]
    fn required_fields_are_rejected_with_named_messages() {
        let empty = json!({});
        for (name, result, field) in [
            ("link", parse_link(&empty).err(), "from"),
            ("unlink", parse_unlink(&empty).err(), "from"),
            ("links", parse_links(&empty).err(), "id"),
            ("update", parse_update(&empty).err(), "id"),
            ("forget", parse_forget(&empty).err(), "kind"),
            ("document", parse_document_op(&empty).err(), "op"),
            ("domain", parse_domain_op(&empty).err(), "op"),
            ("feed", parse_feed(&empty).err(), "document_id"),
        ] {
            let (status, message) = result.unwrap_or_else(|| panic!("{name} must refuse empty args"));
            assert_eq!(status, 400, "{name}");
            assert!(message.contains(field), "{name}: {message}");
            assert!(message.contains(name), "{name}: {message}");
        }
    }

    #[test]
    fn each_document_op_routes_to_its_own_variant() {
        let created = parse_document_op(&json!({"op": "create", "title": "notes"}))
            .expect("create");
        match created {
            DocumentOp::Create { title, .. } => assert_eq!(title, "notes"),
            _ => panic!("create must route to Create"),
        }
        let info = parse_document_op(&json!({"op": "info", "id": 9})).expect("info");
        match info {
            DocumentOp::Info { id } => assert_eq!(id, 9),
            _ => panic!("info must route to Info"),
        }
        let forgot = parse_document_op(&json!({"op": "forget", "id": 9, "hard": true}))
            .expect("forget");
        match forgot {
            DocumentOp::Forget { id, hard } => {
                assert_eq!(id, 9);
                assert!(hard);
            }
            _ => panic!("forget must route to Forget"),
        }
    }

    #[test]
    fn graph_args_keep_optional_fields_and_defaults() {
        let link = parse_link(&json!({"from": 1, "to": 2, "label": "RelatedTo"}))
            .expect("link args");
        assert_eq!((link.from, link.to), (1, 2));
        assert_eq!(link.label, "RelatedTo");
        assert_eq!(link.caption, "");
        assert_eq!(link.ord, 0);

        let unlink = parse_unlink(&json!({"from": 1, "to": 2, "label": "RelatedTo", "edge_id": 7}))
            .expect("unlink args");
        assert_eq!(unlink.edge_id, Some(7));

        let forget = parse_forget(&json!({"kind": "artifact", "id": 4, "delete_bytes": "1"}))
            .expect("forget args");
        assert_eq!(forget.kind, "artifact");
        assert!(forget.delete_bytes);
        assert!(!forget.force);
    }

    #[test]
    fn attach_accepts_pairs_and_id_caption_text() {
        let pairs = json!({"attach": [[3, "Figure 1"], ["4", "Figure 2"]]});
        assert_eq!(
            parse_attach(&pairs),
            vec![(3, "Figure 1".to_string()), (4, "Figure 2".to_string())]
        );
        let csv = json!({"attach": "5:caption,6"});
        assert_eq!(
            parse_attach(&csv),
            vec![(5, "caption".to_string()), (6, String::new())]
        );
        assert!(parse_attach(&json!({"attach": null})).is_empty());
    }
}
