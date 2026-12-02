//! One bounded collector for the two JSON body readers (`/cli` and the HTTP
//! mirror), so the size rule and its envelope cannot drift between them.
//!
//! `Content-Length` is checked before any read, then the cap is enforced again
//! frame by frame: a client may omit the header (chunked) or lie about it.
//! The streaming binary route `POST /artifact` does not use this module; it is
//! bounded by `MNEMOS_ARTIFACTS_MAX_BYTES` instead.
//!
//! Callers only do one thing on failure — return the response — so the
//! envelope is built here, once, rather than at each call site.

use bytes::Bytes;
use hyper::body::Body as _;
use std::pin::Pin;

use crate::{response::mirror_response, HttpBody};

/// Why a JSON body was not accepted. Small on purpose: it travels in a
/// `Result` `Err` arm and must not bloat every success path.
///
/// `Debug` is derived so a test can `.expect()` a successful collection; the
/// variant holds only a size and an error string, so there is nothing to leak.
#[derive(Debug)]
pub(crate) enum BodyRejection {
    /// The body (declared or observed) exceeded `MNEMOS_MAX_BODY_BYTES`.
    TooLarge(usize),
    /// The transport failed mid-body.
    Unreadable(String),
}

impl BodyRejection {
    /// The single 413/400 envelope both `/cli` and the mirror return.
    pub(crate) fn into_response(self) -> hyper::Response<HttpBody> {
        match self {
            Self::TooLarge(limit) => mirror_response(
                413,
                serde_json::json!({
                    "ok": false,
                    "error": format!("request body exceeds {limit} bytes"),
                }),
            ),
            Self::Unreadable(error) => mirror_response(
                400,
                serde_json::json!({"ok": false, "error": error}),
            ),
        }
    }
}

/// Collect a JSON request body, refusing anything larger than `limit` bytes.
///
/// # Errors
///
/// [`BodyRejection::TooLarge`] for an oversized body (declared or observed),
/// [`BodyRejection::Unreadable`] for a transport read failure.
pub(crate) async fn collect_json_body<B>(
    req: hyper::Request<B>,
    limit: usize,
) -> Result<Bytes, BodyRejection>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Display,
{
    if let Some(declared) = req
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
    {
        if declared > limit as u64 {
            return Err(BodyRejection::TooLarge(limit));
        }
    }

    let mut body = req.into_body();
    let mut collected = Vec::new();
    let mut total = 0_usize;
    loop {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        let Some(frame) = frame else { break };
        let frame =
            frame.map_err(|error| BodyRejection::Unreadable(format!("read body: {error}")))?;
        if let Ok(data) = frame.into_data() {
            total = total.saturating_add(data.len());
            if total > limit {
                return Err(BodyRejection::TooLarge(limit));
            }
            collected.extend_from_slice(&data);
        }
    }
    Ok(Bytes::from(collected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::{BodyExt as _, Full};

    async fn json_of(response: hyper::Response<HttpBody>) -> serde_json::Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("collect error envelope")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("error envelope is JSON")
    }

    #[tokio::test]
    async fn declared_length_is_refused_before_reading() {
        let req = hyper::Request::builder()
            .method("POST")
            .uri("/attach")
            .header(hyper::header::CONTENT_LENGTH, "101")
            .body(Full::new(Bytes::from(vec![0_u8; 8])))
            .expect("request builds");
        let rejection = match collect_json_body(req, 100).await {
            Ok(_) => panic!("oversized declared body must be refused"),
            Err(rejection) => rejection,
        };
        let response = rejection.into_response();
        assert_eq!(response.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
        let value = json_of(response).await;
        assert_eq!(value["ok"], false);
        assert_eq!(value["error"], "request body exceeds 100 bytes");
    }

    #[tokio::test]
    async fn lying_content_length_is_caught_while_reading() {
        let req = hyper::Request::builder()
            .method("POST")
            .uri("/attach")
            .header(hyper::header::CONTENT_LENGTH, "1")
            .body(Full::new(Bytes::from(vec![7_u8; 101])))
            .expect("request builds");
        let rejection = match collect_json_body(req, 100).await {
            Ok(_) => panic!("oversized streamed body must be refused"),
            Err(rejection) => rejection,
        };
        let response = rejection.into_response();
        assert_eq!(response.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(json_of(response).await["ok"], false);
    }

    #[tokio::test]
    async fn body_at_the_limit_is_allowed() {
        let req = hyper::Request::builder()
            .method("POST")
            .uri("/attach")
            .body(Full::new(Bytes::from(vec![7_u8; 100])))
            .expect("request builds");
        let bytes = collect_json_body(req, 100).await.expect("body within limit");
        assert_eq!(bytes.len(), 100);
    }
}
