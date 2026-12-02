//! JSON metadata for one artifact: `GET /artifact/<id>/meta` (`/info` alias).
//!
//! Dispatched before `mirror_command`, so neither alias can be mistaken for a
//! mirror verb. `attached_to` comes from a real `AttachedTo` graph traversal
//! when the source has one (the daemon adapter does); a source without graph
//! access uses the trait default and returns `[]` — it must never invent ids.

use crate::{
    artifact::{ArtifactLookup, ArtifactSource},
    response::mirror_response,
    HttpBody,
};

/// `Some(Ok(id))` for `/artifact/<id>/meta` or `/artifact/<id>/info`;
/// `None` means "not this route"; `Some(Err(()))` means a malformed id.
#[must_use]
pub(crate) fn parse_meta_path(path: &str) -> Option<Result<u64, ()>> {
    let clean = path.split(['?', '#']).next().unwrap_or(path);
    let raw = clean.strip_prefix("/artifact/")?;
    let (id, suffix) = raw.rsplit_once('/')?;
    if suffix != "meta" && suffix != "info" {
        return None;
    }
    if id.is_empty() || id.contains('/') {
        return Some(Err(()));
    }
    Some(id.parse::<u64>().map_err(|_| ()))
}

fn error(status: u16, message: &str) -> hyper::Response<HttpBody> {
    mirror_response(status, serde_json::json!({"ok": false, "error": message}))
}

/// 400 for a malformed metadata id, in the same JSON envelope as the route.
pub(crate) fn bad_request() -> hyper::Response<HttpBody> {
    error(400, "malformed artifact id")
}

/// Answer the metadata route from the same source the download route uses.
pub(crate) async fn serve_meta<B>(
    source: &dyn ArtifactSource,
    id: u64,
    req: &hyper::Request<B>,
) -> hyper::Response<HttpBody> {
    if *req.method() != hyper::Method::GET {
        return error(405, "method not allowed (use GET)");
    }
    let meta = match source.lookup(id).await {
        ArtifactLookup::Found(meta) => meta,
        ArtifactLookup::Missing => {
            return error(404, &format!("unknown artifact {id}"));
        }
        ArtifactLookup::Gone(sha) => {
            return error(410, &format!("artifact bytes missing for sha256={sha}"));
        }
        ArtifactLookup::Forbidden => {
            return error(403, "artifact storage=file is outside the allow-list");
        }
    };
    // Truthful only: a source that cannot reach the graph returns `[]`.
    let attached_to = source.attached_to(id).await;
    mirror_response(
        200,
        serde_json::json!({
            "ok": true,
            "data": {
                "artifact_id": meta.artifact_id,
                "sha256": meta.sha256,
                "storage": meta.storage,
                "kind": meta.kind,
                "mime": meta.mime,
                "title": meta.title,
                "size_bytes": meta.size_bytes,
                "attached_to": attached_to,
            },
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::DownloadMeta;
    use http_body_util::BodyExt as _;
    use std::future::Future;
    use std::path::PathBuf;
    use std::pin::Pin;

    struct Fixed {
        found: bool,
    }

    impl ArtifactSource for Fixed {
        fn lookup(&self, id: u64) -> Pin<Box<dyn Future<Output = ArtifactLookup> + Send + '_>> {
            if !self.found {
                return Box::pin(async { ArtifactLookup::Missing });
            }
            let meta = DownloadMeta {
                artifact_id: id,
                sha256: "a".repeat(64),
                storage: "cas".to_string(),
                kind: "text".to_string(),
                mime: "text/plain".to_string(),
                title: "probe".to_string(),
                size_bytes: 3,
                path: Some(PathBuf::from("/tmp/unused-by-meta")),
            };
            Box::pin(async { ArtifactLookup::Found(meta) })
        }
    }

    fn request(uri: &str) -> hyper::Request<()> {
        hyper::Request::builder()
            .uri(uri)
            .body(())
            .expect("test request builds")
    }

    async fn body_of(response: hyper::Response<HttpBody>) -> serde_json::Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("collect metadata response")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json metadata response")
    }

    #[test]
    fn both_aliases_parse_and_download_paths_do_not() {
        assert_eq!(parse_meta_path("/artifact/0/meta?q=1"), Some(Ok(0)));
        assert_eq!(parse_meta_path("/artifact/9/info"), Some(Ok(9)));
        assert_eq!(parse_meta_path("/artifact/abc/meta"), Some(Err(())));
        assert_eq!(parse_meta_path("/artifact/9"), None);
        assert_eq!(parse_meta_path("/recall"), None);
    }

    /// Dispatch order is load-bearing, not cosmetic.
    ///
    /// `parse_artifact_path` rejects any extra path segment as a malformed id,
    /// so if the download check ran first, `/artifact/9/meta` would answer the
    /// download route's plain-text 400 and the metadata route would be dead
    /// code. `router::handle_request` therefore calls `parse_meta_path` first;
    /// this test pins the hazard so a reorder fails here.
    #[test]
    fn download_parser_would_swallow_the_meta_route_if_tried_first() {
        use crate::artifact::parse_artifact_path;
        assert_eq!(
            parse_artifact_path("/artifact/9/meta"),
            Some(Err(())),
            "the download parser must be the reason order matters"
        );
        assert_eq!(parse_meta_path("/artifact/9/meta"), Some(Ok(9)));
        // And the mirror parser never claims either alias.
        assert_eq!(crate::mirror::mirror_command("/artifact/9/meta"), None);
        assert_eq!(crate::mirror::mirror_command("/artifact/9/info"), None);
    }

    #[tokio::test]
    async fn metadata_has_every_documented_key_and_empty_edges() {
        let source = Fixed { found: true };
        let response = serve_meta(&source, 0, &request("/artifact/0/meta")).await;
        assert_eq!(response.status(), hyper::StatusCode::OK);
        let value = body_of(response).await;
        assert_eq!(value["ok"], true);
        let data = &value["data"];
        assert_eq!(data["artifact_id"], 0);
        assert_eq!(data["sha256"], "a".repeat(64));
        assert_eq!(data["storage"], "cas");
        assert_eq!(data["kind"], "text");
        assert_eq!(data["mime"], "text/plain");
        assert_eq!(data["title"], "probe");
        assert_eq!(data["size_bytes"], 3);
        assert_eq!(data["attached_to"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn unknown_id_is_404_with_json_envelope() {
        let source = Fixed { found: false };
        let response = serve_meta(&source, 999, &request("/artifact/999/meta")).await;
        assert_eq!(response.status(), hyper::StatusCode::NOT_FOUND);
        let value = body_of(response).await;
        assert_eq!(value["ok"], false);
        assert!(value["error"].as_str().expect("error text").contains("999"));
    }

    /// The malformed-id refusal lives in the parser, not in `serve_meta`.
    ///
    /// `serve_meta` only ever receives an id that already parsed, so asking it
    /// for a 400 was asserting behaviour it cannot have: a source that does not
    /// know id 0 answers 404, correctly. The router checks `parse_meta_path`
    /// first and returns `bad_request()` on `Err`, which is the 400 the caller
    /// actually sees.
    #[test]
    fn malformed_id_is_400_and_never_reaches_the_mirror() {
        // What the router does with each shape.
        assert_eq!(parse_meta_path("/artifact/abc/meta"), Some(Err(())));
        assert_eq!(parse_meta_path("/artifact//meta"), Some(Err(())));
        assert_eq!(parse_meta_path("/artifact/1/2/meta"), Some(Err(())));
        assert_eq!(parse_meta_path("/artifact/999/meta"), Some(Ok(999)));
        assert_eq!(parse_meta_path("/artifact/999/info"), Some(Ok(999)));
        // Not this route at all: no suffix, or an unknown one.
        assert_eq!(parse_meta_path("/artifact/999"), None);
        assert_eq!(parse_meta_path("/artifact/999/meta/extra"), None);

        // The parser's Err maps to 400 in the same envelope as every other answer.
        let response = bad_request();
        assert_eq!(response.status(), hyper::StatusCode::BAD_REQUEST);
    }

    /// The mirror must not claim this path, or it would answer
    /// "needs {query}" instead of "malformed artifact id".
    #[test]
    fn the_meta_path_is_not_a_mirror_command() {
        assert_eq!(crate::mirror::mirror_command("/artifact/abc/meta"), None);
        assert_eq!(crate::mirror::mirror_command("/artifact/999/meta"), None);
    }
}
