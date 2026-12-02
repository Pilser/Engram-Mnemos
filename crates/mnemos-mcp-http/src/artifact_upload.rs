//! Streaming binary upload: `POST /artifact` with raw octet-stream bytes.
//!
//! The body is never collected into a `Vec` or a JSON `Value`. Each frame is
//! handed straight to `mnemos_artifacts::StagedWrite`, which hashes and writes
//! it to the CAS temp file; committing uses the same CAS dedupe/rename path as
//! `/attach`. Metadata travels in query parameters because there is no JSON
//! body.
//!
//! Two independent limits exist and are not interchangeable:
//!
//! - `MNEMOS_MAX_BODY_BYTES` (8 MiB) caps a *buffered JSON body* on `/cli` and
//!   the mirror routes. It does **not** apply here.
//! - `MNEMOS_ARTIFACTS_MAX_BYTES` (256 MiB) caps *one artifact*. It is checked
//!   against the running total as frames arrive, so an oversized upload is
//!   refused partway and its staged file is removed, not left on disk.
//!
//! The route still goes through `is_authorized` like every other path.

use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;
use mnemos_cli::{AttachOutcome, AttachRequest};
use mnemos_core::{MnemosError, Result};

use crate::{
    artifact::ArtifactSource,
    response::mirror_response,
};

/// Exact path for the streaming upload route.
pub(crate) const ARTIFACT_UPLOAD_PATH: &str = "/artifact";

/// Registration sink for a streamed upload. Implemented by the daemon's
/// `Cli`; a test double can record the request without a live database.
pub trait ArtifactAttacher: Send + Sync {
    fn attach(
        &self,
        req: AttachRequest,
    ) -> Pin<Box<dyn Future<Output = Result<AttachOutcome>> + Send + '_>>;
}

impl ArtifactAttacher for mnemos_cli::Cli {
    fn attach(
        &self,
        req: AttachRequest,
    ) -> Pin<Box<dyn Future<Output = Result<AttachOutcome>> + Send + '_>> {
        Box::pin(async move { mnemos_cli::Cli::attach(self, req).await })
    }
}

/// Metadata parsed from the query string, with `/attach`'s exact defaults.
struct UploadArgs {
    description: String,
    title: String,
    domain: String,
    kind: String,
    tags: Vec<String>,
    attach_engram: Vec<u64>,
}

/// Minimal `application/x-www-form-urlencoded` decoding for one component.
///
/// Operates on bytes, never on `&str` indices: slicing a `&str` at
/// `index + 3` panics when the percent-escape is followed by a multi-byte
/// character (e.g. `%aé`), and query strings are caller data.
fn decode(raw: &str) -> String {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push((high << 4) | low);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Query pairs in order, so repeatable `tag` / `attach_engram` are preserved.
fn query_pairs(query: Option<&str>) -> Vec<(String, String)> {
    query
        .unwrap_or("")
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let mut parts = pair.splitn(2, '=');
            let key = decode(parts.next().unwrap_or(""));
            let value = decode(parts.next().unwrap_or(""));
            (key, value)
        })
        .collect()
}

fn parse_upload_args(query: Option<&str>) -> std::result::Result<UploadArgs, (u16, String)> {
    const USAGE: &str = "attach needs {description}: engram attach <path> --describe <text>";
    let mut args = UploadArgs {
        description: String::new(),
        title: String::new(),
        // /attach still defaults `kind` and `domain` to the empty string.
        domain: String::new(),
        kind: String::new(),
        tags: Vec::new(),
        attach_engram: Vec::new(),
    };
    for (key, value) in query_pairs(query) {
        match key.as_str() {
            "description" => args.description = value,
            "title" => args.title = value,
            "domain" => args.domain = value,
            "kind" => args.kind = value,
            "tag" => args.tags.push(value),
            "tags" => args.tags.extend(value.split(',').map(str::trim).map(str::to_string)),
            "attach_engram" => {
                if let Ok(id) = value.trim().parse::<u64>() {
                    args.attach_engram.push(id);
                }
            }
            _ => {}
        }
    }
    if args.description.is_empty() {
        return Err((400, USAGE.to_string()));
    }
    args.tags.retain(|tag| !tag.is_empty());
    Ok(args)
}

fn rejected(status: u16, error: &str) -> hyper::Response<crate::HttpBody> {
    mirror_response(status, serde_json::json!({"ok": false, "error": error}))
}

/// An oversized artifact is a 413 with the same `{ok:false,error}` envelope
/// as an oversized JSON body, but it comes from `MNEMOS_ARTIFACTS_MAX_BYTES`
/// (the single-file ceiling), not `MNEMOS_MAX_BODY_BYTES`.
fn upload_error(error: MnemosError) -> hyper::Response<crate::HttpBody> {
    match error {
        MnemosError::ArtifactTooLarge {
            size_bytes,
            max_bytes,
        } => rejected(
            413,
            &format!("artifact too large: {size_bytes} bytes exceeds MNEMOS_ARTIFACTS_MAX_BYTES={max_bytes} bytes"),
        ),
        other => rejected(500, &other.to_string()),
    }
}

/// Stream one raw request body into the CAS, then register it via `attach`.
pub(crate) async fn handle_upload<B>(
    source: &dyn ArtifactSource,
    attacher: &dyn ArtifactAttacher,
    req: hyper::Request<B>,
) -> hyper::Response<crate::HttpBody>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    if *req.method() != hyper::Method::POST {
        return rejected(405, "method not allowed (use POST)");
    }
    let args = match parse_upload_args(req.uri().query()) {
        Ok(args) => args,
        Err((status, error)) => return rejected(status, &error),
    };
    let Some(cas) = source.cas() else {
        return rejected(503, "artifact upload unavailable: no CAS configured");
    };
    let max_bytes = source
        .artifacts_config()
        .map(|config| config.max_bytes)
        .unwrap_or_else(|| mnemos_core::ArtifactsConfig::default().max_bytes);
    let mut staged = match cas.begin_write().await {
        Ok(staged) => staged,
        Err(error) => return rejected(500, &error.to_string()),
    };
    let mut body = req.into_body();
    loop {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        let Some(frame) = frame else { break };
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) => {
                let _ = staged.abort().await;
                return rejected(400, &format!("read body: {error}"));
            }
        };
        if let Ok(data) = frame.into_data() {
            // One frame in memory at a time; no whole-body buffer. The cap is
            // checked as bytes arrive, so an oversized upload is refused
            // mid-stream instead of after the whole body is on disk.
            if let Err(error) = staged.write_limited(&data, max_bytes).await {
                let _ = staged.abort().await;
                return upload_error(error);
            }
        }
    }
    let stored = match staged.finish().await {
        Ok(stored) => stored,
        Err(error) => return rejected(500, &error.to_string()),
    };
    let outcome = match attacher
        .attach(AttachRequest {
            path: None,
            bytes: None,
            // Hand the committed CAS file over; no second copy on disk.
            staged: Some(stored),
            link_url: None,
            link_path: None,
            title: args.title,
            description: args.description,
            tags: args.tags,
            kind: args.kind,
            domain: args.domain,
            attach_to: args.attach_engram,
            supersedes: None,
            caption: String::new(),
        })
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => return rejected(500, &error.to_string()),
    };
    mirror_response(
        200,
        serde_json::json!({
            "ok": true,
            "data": {
                "artifact_id": outcome.artifact_id,
                "deduped": outcome.deduped,
            },
        }),
    )
}

#[cfg(test)]
mod tests;
