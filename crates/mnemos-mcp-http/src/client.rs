//! Minimal HTTP-over-Unix-socket client for CLI/RPC calls to the daemon.
//!
//! `reqwest` cannot dial a Unix socket, so this uses the `hyper` client
//! handshake directly over a `TokioIo<UnixStream>` adapter. It mirrors the
//! server-side adapter in `serve.rs`; no new dependency is needed.

use std::path::Path;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use mnemos_core::MnemosError;
use tokio::net::UnixStream;

use crate::serve::TokioIo;

/// POST a JSON body to the daemon over a Unix socket and parse the JSON
/// response.
///
/// # Errors
///
/// Returns [`MnemosError::Http`] on connect, handshake, request, or body
/// collection failure, and [`MnemosError::Serde`] on invalid JSON.
pub async fn post_json_over_unix(
    socket: &Path,
    path: &str,
    body: &serde_json::Value,
    bearer: Option<&str>,
) -> mnemos_core::Result<serde_json::Value> {
    let uri = path
        .parse::<hyper::Uri>()
        .map_err(|err| MnemosError::Http(format!("invalid unix request path {path}: {err}")))?;
    let encoded = serde_json::to_vec(body)?;
    let mut builder = hyper::Request::builder()
        .method(hyper::Method::POST)
        .uri(uri)
        .header(hyper::header::HOST, "localhost")
        .header(hyper::header::CONTENT_TYPE, "application/json");
    if let Some(token) = bearer {
        builder = builder.header(
            hyper::header::AUTHORIZATION,
            format!("Bearer {token}"),
        );
    }
    let request = builder
        .body(Full::new(Bytes::from(encoded)))
        .map_err(|err| MnemosError::Http(format!("build unix request: {err}")))?;

    let stream = UnixStream::connect(socket).await.map_err(|err| {
        MnemosError::Http(format!("connect unix socket {}: {err}", socket.display()))
    })?;
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
            .await
            .map_err(|err| MnemosError::Http(format!("unix http handshake: {err}")))?;
    tokio::spawn(async move {
        if let Err(err) = connection.await {
            eprintln!("mnemos-mcp-http unix client connection failed: {err}");
        }
    });
    let response = sender
        .send_request(request)
        .await
        .map_err(|err| MnemosError::Http(format!("unix send_request: {err}")))?;
    let bytes = response
        .into_body()
        .collect()
        .await
        .map_err(|err| MnemosError::Http(format!("unix response body: {err}")))?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(MnemosError::Serde)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unix::{bind_unix, SocketGuard};

    #[tokio::test]
    async fn posts_json_over_unix_socket() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "mnemos-wp13-client-{}-{nanos}.sock",
            std::process::id()
        ));
        let _guard = SocketGuard::new(&path);
        let listener = bind_unix(&path, None, None).expect("bind test socket");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept client");
            let service = hyper::service::service_fn(
                |_req: hyper::Request<hyper::body::Incoming>| async move {
                    Ok::<_, std::convert::Infallible>(
                        hyper::Response::builder()
                            .status(hyper::StatusCode::OK)
                            .header(hyper::header::CONTENT_TYPE, "application/json")
                            .body(Full::new(Bytes::from("{\"ok\":true,\"n\":7}")))
                            .expect("build response"),
                    )
                },
            );
            hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
                .expect("serve test connection");
        });

        let value = post_json_over_unix(
            &path,
            "/cli",
            &serde_json::json!({"command": "status"}),
            Some("secret"),
        )
        .await
        .expect("unix post");
        assert_eq!(value, serde_json::json!({"ok": true, "n": 7}));
        server.await.expect("server task");
    }
}
