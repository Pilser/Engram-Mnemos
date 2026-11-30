//! Binary delivery of stored artifacts: `GET /artifact/<id>`.
//!
//! This route is dispatched before `mirror_command` and before `route_for_path`
//! so the bytes are never wrapped in the JSON `{"ok":...,"data":...}` envelope.
//! The response is streaming-shaped but currently uses `Full`: `tokio-util`'s
//! `io` feature is not a direct dependency of this crate and adding one is
//! out of scope. Files are capped at 256 MiB.

use super::HttpBody;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

/// Metadata needed to answer one download. The source resolves `storage` and
/// the local byte path; this module never derives a path from caller text.
#[derive(Debug, Clone)]
pub struct DownloadMeta {
    pub artifact_id: u64,
    pub sha256: String,
    pub storage: String,
    pub kind: String,
    pub mime: String,
    pub title: String,
    /// Graph-recorded byte count, used by callers to describe the payload.
    pub size_bytes: i64,
    pub path: Option<PathBuf>,
}

/// What the metadata/byte source found for an id.
pub enum ArtifactLookup {
    Found(DownloadMeta),
    /// Unknown id.
    Missing,
    /// Node exists, bytes are gone; the sha256 names them in the 410 body.
    Gone(String),
    /// `storage=file` outside the configured allow-list.
    Forbidden,
}

/// Resolves artifact metadata and the local byte path.
///
/// Boxed futures keep this object-safe on Rust 2021 without `async-trait`.
pub trait ArtifactSource: Send + Sync {
    fn lookup(&self, id: u64) -> Pin<Box<dyn Future<Output = ArtifactLookup> + Send + '_>>;
}

/// Default source until the daemon injects a registry. Every id is unknown,
/// so the route is correctly ordered but cannot yet serve bytes.
pub struct UnavailableSource;

impl ArtifactSource for UnavailableSource {
    fn lookup(&self, _id: u64) -> Pin<Box<dyn Future<Output = ArtifactLookup> + Send + '_>> {
        Box::pin(async { ArtifactLookup::Missing })
    }
}

/// Some(`Ok(id)`) for `/artifact/<id>`; `None` means "not this route";
/// `Some(Err(()))` means a malformed id (caller answers 400).
#[must_use]
pub fn parse_artifact_path(path: &str) -> Option<Result<u64, ()>> {
    let clean = path.split(['?', '#']).next().unwrap_or(path);
    let raw = clean.strip_prefix("/artifact/")?;
    if raw.is_empty() || raw.contains('/') {
        return Some(Err(()));
    }
    Some(raw.parse::<u64>().map_err(|_| ()))
}

/// 400 for a malformed artifact id.
#[must_use]
pub fn bad_request() -> hyper::Response<HttpBody> {
    text_response(hyper::StatusCode::BAD_REQUEST, "malformed artifact id")
}

/// 405 for a non-GET request on the download route.
fn method_not_allowed() -> hyper::Response<HttpBody> {
    text_response(hyper::StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
}

/// RFC 6266-safe `Content-Disposition` value (header injection is stripped).
fn content_disposition(name: &str, inline: bool) -> String {
    let clean: String = name
        .chars()
        .filter(|ch| !matches!(ch, '\r' | '\n' | '"'))
        .collect();
    let clean = if clean.is_empty() {
        "?".to_string()
    } else {
        clean
    };
    let disposition = if inline { "inline" } else { "attachment" };
    if clean.is_ascii() {
        return format!("{disposition}; filename=\"{clean}\"");
    }
    let mut ascii = String::with_capacity(clean.len());
    for byte in clean.bytes() {
        ascii.push(if byte.is_ascii() { byte as char } else { '?' });
    }
    let mut encoded = String::with_capacity(clean.len());
    for byte in clean.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{byte:02X}"));
        }
    }
    format!("{disposition}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

/// Strong ETag for a sha256.
fn etag_for(sha256: &str) -> String {
    format!("\"{sha256}\"")
}

/// `If-None-Match` accepts comma-separated ETags and `*`.
fn etag_matches(if_none_match: Option<&str>, sha256: &str) -> bool {
    let Some(header) = if_none_match else {
        return false;
    };
    let etag = etag_for(sha256);
    header
        .split(',')
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate == etag)
}

/// `?download=1` or `?inline=0` forces attachment.
fn force_attachment(query: Option<&str>) -> bool {
    query.unwrap_or("").split('&').any(|pair| {
        let mut parts = pair.splitn(2, '=');
        matches!(
            (parts.next(), parts.next()),
            (Some("download"), Some("1")) | (Some("inline"), Some("0"))
        )
    })
}

fn text_response(status: hyper::StatusCode, body: &str) -> hyper::Response<HttpBody> {
    hyper::Response::builder()
        .status(status)
        .header(hyper::header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Full::new(Bytes::from(body.to_string())).boxed())
        .expect("artifact text response builds")
}

/// Serve one parsed artifact id as binary, not JSON.
pub async fn serve_download<B>(
    source: &dyn ArtifactSource,
    id: u64,
    req: &hyper::Request<B>,
) -> hyper::Response<HttpBody> {
    if *req.method() != hyper::Method::GET {
        return method_not_allowed();
    }
    let meta = match source.lookup(id).await {
        ArtifactLookup::Found(meta) => meta,
        ArtifactLookup::Missing => {
            return text_response(
                hyper::StatusCode::NOT_FOUND,
                &format!("unknown artifact {id}"),
            )
        }
        ArtifactLookup::Forbidden => {
            return text_response(
                hyper::StatusCode::FORBIDDEN,
                "artifact storage=file is outside the allow-list",
            )
        }
        ArtifactLookup::Gone(sha) => return gone(&sha),
    };

    let etag = etag_for(&meta.sha256);
    let if_none_match = req
        .headers()
        .get("if-none-match")
        .and_then(|value| value.to_str().ok());
    if etag_matches(if_none_match, &meta.sha256) {
        return hyper::Response::builder()
            .status(hyper::StatusCode::NOT_MODIFIED)
            .header("etag", &etag)
            .body(Full::new(Bytes::new()).boxed())
            .expect("artifact 304 response builds");
    }

    // Only CAS and allow-listed file storage have local bytes. The source
    // validates the allow-list before handing us a path.
    if meta.storage == "url" || meta.path.is_none() {
        return gone(&meta.sha256);
    }
    let path = meta.path.expect("path checked above");
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(_) => return gone(&meta.sha256),
    };

    let name = if meta.title.is_empty() {
        meta.sha256.clone()
    } else {
        meta.title.clone()
    };
    let inline = !force_attachment(req.uri().query());
    let mime = if meta.mime.is_empty() {
        "application/octet-stream"
    } else {
        &meta.mime
    };
    hyper::Response::builder()
        .status(hyper::StatusCode::OK)
        .header(hyper::header::CONTENT_TYPE, mime)
        .header(hyper::header::CONTENT_LENGTH, bytes.len())
        .header("etag", &etag)
        .header("content-disposition", content_disposition(&name, inline))
        .header("content-security-policy", "sandbox")
        .header(
            "x-engram-artifact",
            format!(
                "id={} storage={} kind={} sha256={}",
                meta.artifact_id, meta.storage, meta.kind, meta.sha256
            ),
        )
        .body(Full::new(Bytes::from(bytes)).boxed())
        .expect("artifact 200 response builds")
}

/// 410 names the sha256 so `artifact check` can be run directly.
fn gone(sha256: &str) -> hyper::Response<HttpBody> {
    text_response(
        hyper::StatusCode::GONE,
        &format!("artifact bytes missing for sha256={sha256}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_path_parsing_distinguishes_route_malformed_and_not_route() {
        assert_eq!(parse_artifact_path("/artifact/42?q=1"), Some(Ok(42)));
        assert_eq!(parse_artifact_path("/artifact/abc"), Some(Err(())));
        assert_eq!(parse_artifact_path("/artifact/"), Some(Err(())));
        assert_eq!(parse_artifact_path("/artifact/1/2"), Some(Err(())));
        assert_eq!(parse_artifact_path("/recall"), None);
    }

    #[test]
    fn disposition_strips_injection_and_encodes_non_ascii() {
        assert_eq!(
            content_disposition("a\"b\r\nc.txt", true),
            "inline; filename=\"abc.txt\""
        );
        assert_eq!(
            content_disposition("café.txt", false),
            "attachment; filename=\"caf?.txt\"; filename*=UTF-8''caf%C3%A9.txt"
        );
        assert_eq!(content_disposition("", true), "inline; filename=\"?\"");
    }

    #[test]
    fn etag_matches_lists_and_wildcard() {
        let sha = "b".repeat(64);
        assert!(etag_matches(Some(&format!("\"x\", \"{sha}\"")), &sha));
        assert!(etag_matches(Some("*"), &sha));
        assert!(!etag_matches(Some("\"x\""), &sha));
        assert!(!etag_matches(None, &sha));
    }

    #[test]
    fn query_flags_force_attachment() {
        assert!(force_attachment(Some("download=1")));
        assert!(force_attachment(Some("download=0&inline=0")));
        assert!(!force_attachment(Some("inline=1")));
        assert!(!force_attachment(None));
    }

    struct Fixed {
        outcome: u8,
        path: Option<PathBuf>,
    }

    impl ArtifactSource for Fixed {
        fn lookup(&self, _id: u64) -> Pin<Box<dyn Future<Output = ArtifactLookup> + Send + '_>> {
            let path = self.path.clone();
            match self.outcome {
                0 => Box::pin(async { ArtifactLookup::Missing }),
                1 => Box::pin(async { ArtifactLookup::Forbidden }),
                2 => Box::pin(async { ArtifactLookup::Gone("c".repeat(64)) }),
                _ => Box::pin(async {
                    ArtifactLookup::Found(DownloadMeta {
                        artifact_id: 9,
                        sha256: "d".repeat(64),
                        storage: "cas".to_string(),
                        kind: "document".to_string(),
                        mime: "text/plain".to_string(),
                        title: "café.txt".to_string(),
                        size_bytes: 5,
                        path,
                    })
                }),
            }
        }
    }

    fn request(uri: &str, if_none_match: Option<&str>) -> hyper::Request<()> {
        let mut builder = hyper::Request::builder().uri(uri);
        if let Some(value) = if_none_match {
            builder = builder.header("if-none-match", value);
        }
        builder.body(()).expect("test request builds")
    }

    #[tokio::test]
    async fn status_mapping_is_distinguishable() {
        let absent = Fixed {
            outcome: 0,
            path: None,
        };
        assert_eq!(
            serve_download(&absent, 1, &request("/artifact/1", None))
                .await
                .status(),
            hyper::StatusCode::NOT_FOUND
        );
        let forbidden = Fixed {
            outcome: 1,
            path: None,
        };
        assert_eq!(
            serve_download(&forbidden, 1, &request("/artifact/1", None))
                .await
                .status(),
            hyper::StatusCode::FORBIDDEN
        );
        let gone = Fixed {
            outcome: 2,
            path: None,
        };
        let response = serve_download(&gone, 1, &request("/artifact/1", None)).await;
        assert_eq!(response.status(), hyper::StatusCode::GONE);
    }

    #[tokio::test]
    async fn download_returns_bytes_with_headers_and_honors_etag() {
        use http_body_util::BodyExt as _;

        let path = std::env::temp_dir().join(format!(
            "mnemos-artifact-download-{}-{}",
            std::process::id(),
            "test"
        ));
        std::fs::write(&path, b"hello").expect("write test artifact");
        let source = Fixed {
            outcome: 3,
            path: Some(path.clone()),
        };
        let sha_etag = format!("\"{}\"", "d".repeat(64));

        let response =
            serve_download(&source, 9, &request("/artifact/9?download=1", None)).await;
        assert_eq!(response.status(), hyper::StatusCode::OK);
        assert_eq!(
            response.headers()["etag"].to_str().expect("etag is ascii"),
            sha_etag.as_str()
        );
        assert_eq!(
            response.headers()["content-length"]
                .to_str()
                .expect("length is ascii"),
            "5"
        );
        assert_eq!(
            response.headers()["content-security-policy"]
                .to_str()
                .expect("csp is ascii"),
            "sandbox"
        );
        assert!(response.headers()["content-disposition"]
            .to_str()
            .expect("disposition is ascii")
            .starts_with("attachment;"));
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect bytes")
            .to_bytes();
        assert_eq!(&body[..], b"hello");

        let cached = serve_download(&source, 9, &request("/artifact/9", Some(&sha_etag))).await;
        assert_eq!(cached.status(), hyper::StatusCode::NOT_MODIFIED);
        let _ = std::fs::remove_file(&path);
    }
}
