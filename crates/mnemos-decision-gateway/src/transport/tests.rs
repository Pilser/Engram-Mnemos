//! Offline transport tests (WP-08). No provider credentials or network egress.

use super::*;
use crate::systemone::{ProviderOptions, SystemOneProvider};
use crate::{DecisionKind, DecisionProvider, GatewayError, Question};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::AsyncRead;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};

const HOST: &str = "api.typesafe.ai";
const INSTANCE: &str = "engram-a1";

static SOCKET_SEQ: AtomicUsize = AtomicUsize::new(0);

fn headers(key: &str) -> HeaderMap {
    instance_headers(key, HOST, INSTANCE)
}

fn chat_body() -> Value {
    json!({
        "model": "gpt-4o-mini",
        "messages": [{"role": "user", "content": "ping"}],
        "temperature": 0.0,
    })
}

fn fixture() -> String {
    json!({
        "model": "jev-1.14.0",
        "answers": {"q": {"type": "noul", "noul": 0.75}},
        "usage": {"input_tokens": 1, "output_tokens": 1},
    })
    .to_string()
}

fn decision_request() -> crate::DecisionRequest {
    crate::DecisionRequest {
        kind: DecisionKind::DomainRoute,
        state: json!({"text": "ping"}),
        questions: vec![Question::Predicate {
            name: "q".to_string(),
            instructions: "Is it true?".to_string(),
            criteria: None,
        }],
        provider_override: None,
    }
}

fn options(base_url: &str) -> ProviderOptions {
    ProviderOptions {
        base_url: base_url.to_string(),
        model: "test-model".to_string(),
        api_key: String::new(),
        timeout_ms: 2000,
        max_retries: 1,
        circuit_failures: 100,
        circuit_reset_ms: 60_000,
        backoff_base: Duration::ZERO,
    }
}

fn temp_socket() -> std::path::PathBuf {
    let seq = SOCKET_SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("mnemos-wp08-{}-{seq}.sock", std::process::id()))
}

fn socket_base(socket: &std::path::Path) -> String {
    format!("http+unix://{}?host={HOST}", socket.display())
}

/// Capture one request, including its body, then answer with `status` and `text`.
async fn read_request<S: AsyncRead + Unpin>(stream: &mut S) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut byte = [0_u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut byte).await.expect("read request header");
        if n == 0 {
            break;
        }
        raw.push(byte[0]);
    }
    let header_end = raw.len();
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let content_length = head
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    while raw.len() < header_end + content_length {
        let n = stream.read(&mut byte).await.expect("read request body");
        if n == 0 {
            break;
        }
        raw.push(byte[0]);
    }
    raw
}

async fn reply<S: AsyncWriteExt + Unpin>(stream: &mut S, status: u16, text: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(response.as_bytes()).await.expect("write response");
    stream.flush().await.expect("flush response");
}

/// The request line plus the headers this WP controls, plus the exact body
/// bytes. Header order/case varies between clients; the wire *content* does not.
fn canonical(raw: &[u8]) -> (String, BTreeMap<String, String>, Vec<u8>) {
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("header terminator") + 4;
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head.split("\r\n");
    let request_line = lines.next().expect("request line").to_string();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "host" | "content-type" | "content-length" | "authorization" | "x-engram-instance"
            ) {
                headers.insert(name, value.trim().to_string());
            }
        }
    }
    (request_line, headers, raw[header_end..].to_vec())
}

async fn tcp_capture(key: &str, response: &str) -> Vec<u8> {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
    let port = listener.local_addr().expect("local addr").port();
    let owned = response.to_string();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept tcp");
        let raw = read_request(&mut stream).await;
        reply(&mut stream, 200, &owned).await;
        raw
    });
    let base = format!("http://127.0.0.1:{port}/v1");
    let transport = transport_from_base(&base, HOST, headers(key)).expect("tcp transport");
    let _ = transport.post_json("/chat/completions", &chat_body()).await;
    server.await.expect("tcp server task")
}

async fn unix_capture(key: &str, response: &str) -> Vec<u8> {
    let socket = temp_socket();
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).expect("bind unix socket");
    let owned = response.to_string();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept unix");
        let raw = read_request(&mut stream).await;
        reply(&mut stream, 200, &owned).await;
        raw
    });
    // `host_header` is required (a Unix transport refuses an empty host), and
    // the path carries the provider prefix: a socket base URL has no path
    // component, unlike `http://host/v1`.
    wait_for_socket(&socket).await;
    let base = socket_base(&socket);
    let transport = transport_from_base(&base, HOST, headers(key)).expect("unix transport");
    let _ = transport
        .post_json("/v1/chat/completions", &chat_body())
        .await;
    let raw = server.await.expect("unix server task");
    let _ = std::fs::remove_file(&socket);
    raw
}

#[test]
fn scheme_selection_names_unknown_values() {
    let unix1 = transport_from_base("http+unix:///run/wrap/llm.sock", HOST, headers(""))
        .expect("http+unix");
    assert!(unix1.describe().starts_with("unix:"));
    let unix2 = transport_from_base("unix:/run/wrap/llm.sock", HOST, headers(""))
        .expect("unix alias");
    assert!(unix2.describe().starts_with("unix:"));
    let https = transport_from_base("https://api.openai.com/v1", HOST, headers(""))
        .expect("https");
    assert_eq!(https.describe(), "tcp");
    let http = transport_from_base("http://localhost:11434/v1", HOST, headers(""))
        .expect("http");
    assert_eq!(http.describe(), "tcp");
    // `expect_err` needs `Debug` on the Ok type, and `Box<dyn ProviderTransport>`
    // is not Debug, so match explicitly.
    match transport_from_base("bogus://host", HOST, headers("")) {
        Ok(_) => panic!("unknown scheme must be rejected"),
        Err(err) => assert!(err.to_string().contains("bogus://host"), "{err}"),
    }
}

#[tokio::test]
async fn byte_parity_between_tcp_and_unix() {
    let tcp = canonical(&tcp_capture("sk-test", "{}").await);
    let unix = canonical(&unix_capture("sk-test", "{}").await);
    assert_eq!(tcp, unix, "same request must travel identically");
    assert_eq!(tcp.0, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(tcp.1.get("content-type").map(String::as_str), Some("application/json"));
    assert_eq!(tcp.2, serde_json::to_vec(&chat_body()).expect("body bytes"));
}

#[tokio::test]
async fn socket_sends_host_instance_and_no_key_when_unset() {
    let captured = canonical(&unix_capture("", "{}").await);
    assert_eq!(captured.1.get("host").map(String::as_str), Some(HOST));
    assert_eq!(
        captured.1.get("x-engram-instance").map(String::as_str),
        Some(INSTANCE)
    );
    assert!(!captured.1.contains_key("authorization"));
}

#[tokio::test]
async fn tcp_sends_auth_and_instance() {
    let captured = canonical(&tcp_capture("sk-test", "{}").await);
    assert_eq!(
        captured.1.get("authorization").map(String::as_str),
        Some("Bearer sk-test")
    );
    assert_eq!(
        captured.1.get("x-engram-instance").map(String::as_str),
        Some(INSTANCE)
    );
}

#[tokio::test]
async fn missing_socket_is_unreachable() {
    let socket = temp_socket();
    let _ = std::fs::remove_file(&socket);
    let transport = UnixTransport::new(socket, HOST, headers("")).expect("transport");
    let err = transport
        .post_json("/v1/chat/completions", &chat_body())
        .await
        .expect_err("missing socket");
    assert!(matches!(err, TransportError::Unreachable(_)), "{err}");
}

/// Wait until the server has bound the socket file.
///
/// Polls the filesystem rather than connecting: a probe connect would consume
/// one of the `accept()` iterations the status script depends on.
async fn wait_for_socket(path: &std::path::Path) {
    for _ in 0..200 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("server did not bind {}", path.display());
}

/// Serve `statuses` in order over one socket; count accepted connections.
async fn serve_statuses(socket: std::path::PathBuf, statuses: Vec<u16>, count: Arc<AtomicUsize>) {
    let listener = UnixListener::bind(&socket).expect("bind unix socket");
    for status in statuses {
        let (mut stream, _) = listener.accept().await.expect("accept unix");
        count.fetch_add(1, Ordering::SeqCst);
        let text = if status == 200 { fixture() } else { "{}".to_string() };
        let _ = read_request(&mut stream).await;
        reply(&mut stream, status, &text).await;
    }
}

#[tokio::test]
async fn socket_429_is_retried_and_403_is_not() {
    let socket = temp_socket();
    let _ = std::fs::remove_file(&socket);
    let count = Arc::new(AtomicUsize::new(0));
    let server_count = count.clone();
    let server_socket = socket.clone();
    let server = tokio::spawn(serve_statuses(server_socket, vec![429, 200], server_count));
    wait_for_socket(&socket).await;
    let base = socket_base(&socket);
    let transport = transport_from_base(&base, "", headers("")).expect("unix transport");
    let provider = SystemOneProvider::with_provider_transport("test", options(&base), transport)
        .expect("provider");
    let answers = provider.decide(&decision_request()).await.expect("answers after 429");
    assert_eq!(answers.len(), 1);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    server.await.expect("429 server");
    let _ = std::fs::remove_file(&socket);

    let socket = temp_socket();
    let _ = std::fs::remove_file(&socket);
    let count = Arc::new(AtomicUsize::new(0));
    let server_count = count.clone();
    let server_socket = socket.clone();
    let server = tokio::spawn(serve_statuses(server_socket, vec![403], server_count));
    wait_for_socket(&socket).await;
    let base = socket_base(&socket);
    let transport = transport_from_base(&base, "", headers("")).expect("unix transport");
    let provider = SystemOneProvider::with_provider_transport("test", options(&base), transport)
        .expect("provider");
    let err = provider
        .decide(&decision_request())
        .await
        .expect_err("403 is not retried");
    assert!(matches!(err, GatewayError::Http { status: 403, .. }), "{err}");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.await.expect("403 server");
    let _ = std::fs::remove_file(&socket);
}
