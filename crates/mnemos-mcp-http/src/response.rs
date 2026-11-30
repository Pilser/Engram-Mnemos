//! Shared HTTP response bodies and local route helpers.

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, combinators::BoxBody};
use std::convert::Infallible;

/// Response body shared by the rmcp services and the local 404.
pub(crate) type HttpBody = BoxBody<Bytes, Infallible>;

/// Plain 404 for paths other than [`PROTOCOL_PATH`] / [`CLI_PATH`].
pub(crate) fn not_found() -> hyper::Response<HttpBody> {
    hyper::Response::builder()
        .status(hyper::StatusCode::NOT_FOUND)
        .body(
            Full::new(Bytes::from_static(b"not found"))
                .boxed(),
        )
        .expect("static 404 response builds")
}

/// 401 for missing/invalid bearer token.
pub(crate) fn unauthorized() -> hyper::Response<HttpBody> {
    hyper::Response::builder()
        .status(hyper::StatusCode::UNAUTHORIZED)
        .header(hyper::header::WWW_AUTHENTICATE, "Bearer")
        .body(Full::new(Bytes::from_static(b"unauthorized")).boxed())
        .expect("static 401 response builds")
}

/// JSON response helper for telemetry.
pub(crate) fn json_response(value: serde_json::Value) -> hyper::Response<HttpBody> {
    hyper::Response::builder()
        .status(hyper::StatusCode::OK)
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(&value).unwrap_or_default())).boxed())
        .expect("telemetry json response builds")
}

/// JSON response with an explicit HTTP status.
pub(crate) fn mirror_response(status: u16, value: serde_json::Value) -> hyper::Response<HttpBody> {
    hyper::Response::builder()
        .status(hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::INTERNAL_SERVER_ERROR))
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(&value).unwrap_or_default())).boxed())
        .expect("mirror json response builds")
}

/// Record a serve-side failure via telemetry (stderr logging stays inline).
pub(crate) fn record_serve_error(detail: &str) {
    mnemos_telemetry::global().record("mnemos-mcp-http", "serve", false, detail);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_found_is_404() {
        let response = not_found();
        assert_eq!(response.status(), hyper::StatusCode::NOT_FOUND);
    }
}
