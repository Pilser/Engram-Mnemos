//! The relay tests, run against a real HTTP upstream on a loopback TCP port.
//!
//! No daemon and no provider key: the upstream is a `TcpListener` that records
//! the request head it received and answers with a fixed status and body.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::oneshot;

use super::Proxy;
use crate::config::ProxyConfig;
use crate::upstream::Upstream;

/// What the fake upstream saw.
struct Recorded {
    /// The request line and headers, verbatim.
    head: String,
    /// The request body, verbatim.
    body: Vec<u8>,
}

/// One-shot upstream: accept one connection, record the request, answer with
/// `status` and `response_body`. Returns the prefix-shaped base and the channel
/// the recording arrives on.
async fn spawn_upstream(
    status: u16,
    response_body: &'static str,
) -> (String, oneshot::Receiver<Recorded>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
    let addr = listener.local_addr().expect("local addr");
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let recorded = read_request(&mut stream).await.expect("read request");
        let response = format!(
            "HTTP/1.1 {status} Recorded\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
            response_body.len()
        );
        stream.write_all(response.as_bytes()).await.expect("write");
        stream.flush().await.ok();
        let _ = tx.send(recorded);
    });
    (format!("http://{addr}/v1"), rx)
}

async fn read_request(stream: &mut TcpStream) -> std::io::Result<Recorded> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 1024];
    let head_end = loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(Recorded {
                head: String::new(),
                body: Vec::new(),
            });
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_head_end(&buffer) {
            break position;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let declared = declared_length(&head);
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < declared {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Ok(Recorded { head, body })
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn declared_length(head: &str) -> usize {
    head.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse().ok()
            } else {
                None
            }
        })
        .unwrap_or(0)
}

/// A per-test directory and a config whose socket stem is a valid instance id,
/// because the socket path is the identity.
fn config(label: &str, chat_base: &str) -> (PathBuf, ProxyConfig) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let dir =
        std::env::temp_dir().join(format!("engram-h04-{label}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let mut cfg = ProxyConfig::new(dir.join("probe-id.sock"));
    cfg.chat = Some(Upstream::prefix("chat", chat_base, "sk-injected"));
    cfg.timeout = Duration::from_secs(5);
    (dir, cfg)
}

/// Bind, serve exactly one connection, and hand back the server task.
fn serve_one(cfg: &ProxyConfig) -> (tokio::task::JoinHandle<()>, PathBuf) {
    let listener = crate::bind(cfg).expect("bind provider socket");
    let socket = cfg.socket.clone();
    let proxy = std::sync::Arc::new(Proxy::new(cfg.clone()).expect("proxy"));
    let task = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let _ = proxy.serve_one(stream).await;
        }
    });
    (task, socket)
}

/// Send one request over the provider socket, as Engram does: origin-form line,
/// `Host` header, no credential.
async fn send(socket: &Path, request: Request<Full<Bytes>>) -> (StatusCode, Bytes) {
    let stream = UnixStream::connect(socket)
        .await
        .expect("connect provider socket");
    let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Full<Bytes>>(
        TokioIo::new(stream),
    )
    .await
    .expect("handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let response = sender.send_request(request).await.expect("send_request");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("response body")
        .to_bytes();
    (status, bytes)
}

fn post_json(path: &str, instance: Option<&str>, body: &'static [u8]) -> Request<Full<Bytes>> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(HOST, "localhost")
        .header(CONTENT_TYPE, "application/json");
    if let Some(instance) = instance {
        builder = builder.header(crate::INSTANCE_HEADER, instance);
    }
    builder
        .body(Full::new(Bytes::from_static(body)))
        .expect("request")
}

fn get(path: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(HOST, "localhost")
        .body(Full::new(Bytes::new()))
        .expect("request")
}

#[tokio::test]
// invariant: I-6 — no provider key is readable inside the container; the key
// exists only on the outbound leg the proxy builds.
async fn the_injected_key_never_came_from_the_caller() {
    const ANSWER: &str = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
    let (base, recorded) = spawn_upstream(200, ANSWER).await;
    let (dir, cfg) = config("i6", &base);
    let (server, socket) = serve_one(&cfg);

    // The inbound request carries a *stale* key on purpose: the proxy must not
    // forward it. In a real container the header is absent, because every
    // `*_API_KEY` is injected as the empty string.
    let mut request = post_json(
        "/chat/completions",
        Some("probe-id"),
        b"{\"model\":\"gpt-4o-mini\"}",
    );
    request.headers_mut().insert(
        AUTHORIZATION,
        hyper::header::HeaderValue::from_static("Bearer leaked-from-container"),
    );

    let (status, body) = send(&socket, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), ANSWER.as_bytes());

    let seen = recorded.await.expect("upstream recorded");
    let lowered = seen.head.to_ascii_lowercase();
    assert!(
        lowered.contains("authorization: bearer sk-injected"),
        "upstream saw no injected credential: {}",
        seen.head
    );
    assert!(
        !lowered.contains("leaked-from-container"),
        "the inbound credential was forwarded: {}",
        seen.head
    );
    assert_eq!(seen.body, b"{\"model\":\"gpt-4o-mini\"}");

    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
// invariant: I-6 — Engram posts the path suffix, so routing is on the tail; the
// joined URL must not double the base path.
async fn a_prefix_base_gets_exactly_one_join() {
    let (base, recorded) = spawn_upstream(200, r#"{"data":[]}"#).await;
    let (dir, mut cfg) = config("join", &base);
    cfg.embeddings = Some(Upstream::prefix("embeddings", base.as_str(), "sk-injected"));
    let (server, socket) = serve_one(&cfg);

    let (status, _) = send(&socket, post_json("/embeddings", None, b"{\"input\":\"x\"}")).await;
    assert_eq!(status, StatusCode::OK);

    let seen = recorded.await.expect("upstream recorded");
    let request_line = seen.head.lines().next().unwrap_or_default();
    // reqwest sends origin-form: the `/v1` prefix must appear exactly once.
    assert_eq!(request_line, "POST /v1/embeddings HTTP/1.1");
    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
// invariant: I-6 — a `401` is relayed as a `401`; a rewrite to `502` would tell
// Engram's circuit breaker the provider was unreachable.
async fn a_401_is_relayed_unchanged() {
    const ANSWER: &str = r#"{"error":{"message":"bad key","code":"invalid_api_key"}}"#;
    let (base, _recorded) = spawn_upstream(401, ANSWER).await;
    let (dir, cfg) = config("unauthorized", &base);
    let (server, socket) = serve_one(&cfg);

    let (status, body) = send(
        &socket,
        post_json("/chat/completions", None, b"{\"model\":\"gpt-4o-mini\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body.as_ref(),
        ANSWER.as_bytes(),
        "the body must not be rewritten"
    );

    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_mismatched_instance_header_is_a_403_over_the_socket() {
    let (base, _recorded) = spawn_upstream(200, "{}").await;
    let (dir, cfg) = config("mismatch", &base);
    let (server, socket) = serve_one(&cfg);

    let (status, body) =
        send(&socket, post_json("/chat/completions", Some("other-6"), b"{}")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let rendered = String::from_utf8_lossy(&body);
    assert!(rendered.contains("identity_mismatch"), "{rendered}");
    assert!(
        rendered.contains("probe-id") && rendered.contains("other-6"),
        "{rendered}"
    );

    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_path_outside_the_allow_list_is_a_404_with_the_list() {
    let (base, _recorded) = spawn_upstream(200, "{}").await;
    let (dir, cfg) = config("admin", &base);
    let (server, socket) = serve_one(&cfg);

    let (status, body) = send(&socket, post_json("/admin", None, b"{}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let rendered = String::from_utf8_lossy(&body);
    assert!(rendered.contains("/chat/completions"), "{rendered}");
    assert!(rendered.contains("/v1/systemone"), "{rendered}");

    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_configured_path_with_no_upstream_is_a_503() {
    let (base, _recorded) = spawn_upstream(200, "{}").await;
    let (dir, cfg) = config("missing", &base);
    // No decision upstream on this proxy.
    let (server, socket) = serve_one(&cfg);

    let (status, body) = send(&socket, post_json("/v1/systemone", None, b"{}")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(String::from_utf8_lossy(&body).contains("proxy_upstream_missing"));

    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_endpoint_shaped_upstream_ignores_the_path() {
    let (base, recorded) = spawn_upstream(200, r#"{"answers":{}}"#).await;
    let (dir, mut cfg) = config("endpoint", &base);
    // The base *is* the endpoint; appending `/v1/systemone` would 404 and look
    // exactly like a provider outage.
    let endpoint = format!("{}/decisions", base.trim_end_matches("/v1"));
    cfg.decisions = Some(Upstream::endpoint("decisions", endpoint, "sk-injected"));
    let (server, socket) = serve_one(&cfg);

    let (status, _) = send(&socket, post_json("/v1/systemone", None, b"{}")).await;
    assert_eq!(status, StatusCode::OK);

    let seen = recorded.await.expect("upstream recorded");
    let request_line = seen.head.lines().next().unwrap_or_default();
    assert_eq!(request_line, "POST /decisions HTTP/1.1");
    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_probe_costs_no_provider_call() {
    let (base, _recorded) = spawn_upstream(200, "{}").await;
    let (dir, cfg) = config("health", &base);
    let (server, socket) = serve_one(&cfg);

    let (status, body) = send(&socket, get("/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("\"proxy\":true"));

    let _ = server.await;
    let _ = std::fs::remove_dir_all(&dir);
}
