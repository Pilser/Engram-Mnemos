//! WP-H05 acceptance tests.
//!
//! Six tests, mapped to the WP doc. A fake container socket is a real
//! `UnixListener` speaking HTTP/1.1, so the relay is measured on the wire; a
//! fake supervisor records every lifecycle call, so "Docker was never called"
//! is a real assertion rather than a comment.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use engram_harness_domain::{validate_external_id, InstanceState};

use crate::create::{create, CreateRequest, CreateResponse};
use crate::delete::{delete, DeleteOptions};
use crate::liveness::{liveness_of, refresh_once};
use crate::passthrough::{forward, status_of_with, UpstreamRequest};
use crate::refusal::Refusal;
use crate::routes::InstanceSummary;
use crate::supervisor::Supervisor;
use crate::testing::{fast_config, state_with, test_id, FakeContainer, FakeDocker, TempDir};

/// A UUID with dashes: 36 bytes, so it is refused as `too long` before any
/// container exists.
const DASHED_UUID: &str = "550e8400-e29b-41d4-a716-446655440000";

/// One HTTP round trip against a live portal listener.
async fn request(
    addr: SocketAddr,
    method: Method,
    path: &str,
    body: Option<Bytes>,
) -> (StatusCode, Bytes) {
    let stream = TcpStream::connect(addr).await.expect("connect portal");
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
            .await
            .expect("handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let uri: hyper::Uri = path.parse().expect("request uri");
    let request = hyper::Request::builder()
        .method(method)
        .uri(uri)
        .body(Full::new(body.unwrap_or_default()))
        .expect("build client request");
    let response = sender.send_request(request).await.expect("send request");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    (status, bytes)
}

/// Bind a row in `running` so a route finds it without a container.
async fn seed_running(state: &crate::state::PortalState, raw: &str) {
    let id = test_id(raw);
    let spec = state.spec(&id);
    state
        .store
        .insert_creating(&spec, "seed-token")
        .await
        .expect("insert row");
    state.store.commit_running(&id).await.expect("commit row");
}

/// Test 1 — a socket with no listener yields `up:false` and the reason, never
/// `up:true` and never a fabricated `degraded:false`.
// invariant: I-7
#[tokio::test]
async fn a_refusing_socket_is_never_reported_up() {
    let dir = TempDir::new("i7-refuse");
    let state = state_with(&dir, Arc::new(FakeDocker::new()), fast_config(&dir)).await;
    seed_running(&state, "refuse01").await;

    // No listener exists at `<data_dir>/sockets/refuse01.sock`.
    refresh_once(&state).await;

    let row = state.store.get(&test_id("refuse01")).await.expect("get").expect("row");
    let live = liveness_of(&state.cache, &row);
    assert!(!live.up, "an unreachable socket is never up");
    assert!(live.degraded.is_none(), "never invent degraded=false");
    assert!(live.degraded_kinds.is_empty());
    // Clone the reason: `live` is consumed below by `InstanceSummary::from`.
    let error = live.error.clone().expect("a refusal always says why");
    assert!(
        error.contains("refuse01.sock"),
        "the reason names the socket: {error}"
    );

    let summary = InstanceSummary::from(live);
    assert!(!summary.up);
    assert!(summary.error.is_some(), "the list entry carries the reason");
    assert_eq!(summary.state, "running");
}

/// Test 2 — `/status` is rebuilt from the published fields; `/cli` and
/// `/artifact/<id>` return the upstream bytes unchanged.
// invariant: I-8
#[tokio::test]
async fn status_is_rebuilt_and_opaque_routes_are_verbatim() {
    let dir = TempDir::new("i8-modes");
    let state = state_with(&dir, Arc::new(FakeDocker::new()), fast_config(&dir)).await;
    let socket = state.cfg.control_socket(&test_id("modes01"));

    let status_body = concat!(
        r#"{"degraded":false,"degraded_kinds":[],"transport":{"instance_id":"modes01","tcp":{"enabled":false}},"#,
        r#""storage":{"ok":true,"backend":"disk","stats":{"engine":"helix"}},"last_error":null,"#,
        r#""embedding":{"ok":true,"calls":0},"llm":{"ok":true,"calls":0}}"#
    )
    .to_owned();
    // Deliberately irregular spacing: the relay must not re-serialise it.
    let cli_body = r#"{"ok":  true ,"data":{"total_engrams":3},"note":" spaced "}"#.to_owned();
    let artifact_body = "BINARY\u{0}PAYLOAD-not-json".to_owned();

    let _fake = FakeContainer::spawn_at(
        socket.clone(),
        vec![
            ("/status".to_owned(), 200, status_body),
            ("/cli".to_owned(), 200, cli_body.clone()),
            ("/artifact/abc".to_owned(), 200, artifact_body.clone()),
        ],
    );

    let view = status_of_with(&socket, None, Duration::from_millis(500))
        .await
        .expect("rebuilt status");
    assert_eq!(view.degraded, Some(false));
    assert!(view.degraded_kinds.is_empty());
    assert_eq!(view.transport.instance_id.as_deref(), Some("modes01"));
    assert_eq!(view.storage.backend.as_deref(), Some("disk"));
    assert_eq!(view.last_error, None);

    // Only the published keys leave the rebuild. A mirrored payload would carry
    // `embedding`, `llm` and `storage.stats` too.
    let rendered = serde_json::to_value(&view).expect("serialise view");
    let object = rendered.as_object().expect("view object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["degraded", "degraded_kinds", "last_error", "storage", "transport"]
    );
    assert!(object.get("embedding").is_none());
    assert!(object.get("llm").is_none());

    // `/cli` — verbatim, byte for byte.
    let cli_request = UpstreamRequest {
        method: Method::POST,
        path_and_query: "/cli".to_owned(),
        headers: Vec::new(),
        body: Bytes::from_static(br#"{"command":"stats"}"#),
    };
    let cli_response = forward(&socket, cli_request, Duration::from_millis(500))
        .await
        .expect("relay /cli");
    assert_eq!(cli_response.status, StatusCode::OK);
    assert_eq!(cli_response.body, Bytes::from(cli_body.into_bytes()));

    // `/artifact/<id>` — bytes, including a NUL, untouched.
    let artifact_request = UpstreamRequest {
        method: Method::GET,
        path_and_query: "/artifact/abc".to_owned(),
        headers: Vec::new(),
        body: Bytes::new(),
    };
    let artifact_response = forward(&socket, artifact_request, Duration::from_millis(500))
        .await
        .expect("relay /artifact");
    assert_eq!(artifact_response.body, Bytes::from(artifact_body.into_bytes()));
}

/// Test 3 — a dashed UUID is `422` and Docker is never called.
// invariant: I-1
#[tokio::test]
async fn a_dashed_uuid_is_refused_before_docker() {
    let dir = TempDir::new("i1-dashed");
    let docker: Arc<FakeDocker> = Arc::new(FakeDocker::new());
    // `state_with` wants `Arc<dyn Supervisor>`; keep the concrete handle so the
    // test can still assert on the recorded calls.
    let supervisor: Arc<dyn Supervisor> = Arc::clone(&docker) as Arc<dyn Supervisor>;
    let state = state_with(&dir, supervisor, fast_config(&dir)).await;

    let refusal = match create(
        &state,
        CreateRequest {
            external_id: DASHED_UUID.to_owned(),
        },
    )
    .await
    {
        Ok(_) => panic!("a dashed uuid must be refused"),
        Err(refusal) => refusal,
    };
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refusal.kind(), "invalid_instance_id");

    let body = refusal.body();
    assert_eq!(body["error"]["type"], serde_json::json!("invalid_instance_id"));
    assert_eq!(body["error"]["received_len"], serde_json::json!(36));
    assert_eq!(
        body["error"]["example"],
        serde_json::json!("550e8400e29b41d4a716446655440000")
    );

    assert_eq!(docker.create_count(), 0, "docker must never be reached");
    assert!(
        state.store.list().await.expect("list").is_empty(),
        "a refused create writes no row"
    );
}

/// Test 4 — a duplicate create is `409 instance_exists`, and the live row (and
/// therefore the running container) is untouched.
// invariant: I-3 — one row per id; a duplicate never touches a live data root.
#[tokio::test]
async fn a_duplicate_create_is_conflict_and_touches_nothing() {
    let dir = TempDir::new("dup");
    let docker: Arc<FakeDocker> = Arc::new(FakeDocker::new());
    // `state_with` wants `Arc<dyn Supervisor>`; keep the concrete handle so the
    // test can still assert on the recorded calls.
    let supervisor: Arc<dyn Supervisor> = Arc::clone(&docker) as Arc<dyn Supervisor>;
    let state = state_with(&dir, supervisor, fast_config(&dir)).await;

    let first: CreateResponse = create(
        &state,
        CreateRequest {
            external_id: "dup0001".to_owned(),
        },
    )
    .await
    .expect("first create");
    assert_eq!(first.state, InstanceState::Running);
    assert_eq!(first.docker.name, "eng-dup0001");

    let token_before = state
        .store
        .debug_scalar("SELECT token FROM instances WHERE external_id = 'dup0001'")
        .await
        .expect("token read");

    let refusal = match create(
        &state,
        CreateRequest {
            external_id: "dup0001".to_owned(),
        },
    )
    .await
    {
        Ok(_) => panic!("a duplicate must be refused"),
        Err(refusal) => refusal,
    };
    assert_eq!(refusal.status(), StatusCode::CONFLICT);
    assert_eq!(refusal.kind(), "instance_exists");
    assert!(
        refusal.body()["error"]["reconcile"].is_object(),
        "the refusal carries a reconcile hint"
    );

    assert_eq!(docker.create_count(), 1, "the second create never reached docker");
    let token_after = state
        .store
        .debug_scalar("SELECT token FROM instances WHERE external_id = 'dup0001'")
        .await
        .expect("token read");
    assert_eq!(token_before, token_after, "the live row is untouched");

    let row = state
        .store
        .get(&test_id("dup0001"))
        .await
        .expect("get")
        .expect("row");
    assert_eq!(row.state, InstanceState::Running);
}

/// Test 5 — `DELETE` without `purge` keeps the data root; `purge` with a wrong
/// `confirm` is `422` and deletes nothing.
#[tokio::test]
async fn delete_keeps_data_unless_purged_and_requires_confirmation() {
    let dir = TempDir::new("delete");
    let state = state_with(&dir, Arc::new(FakeDocker::new()), fast_config(&dir)).await;

    for raw in ["keepme01", "purge001"] {
        seed_running(&state, raw).await;
        let root = state.cfg.data_root(&test_id(raw));
        std::fs::create_dir_all(&root).expect("data root");
        std::fs::write(root.join("marker"), b"durable").expect("marker");
    }

    // No purge: the mount outlives the container, so a re-create finds its data.
    let kept = delete(
        &state,
        "keepme01",
        DeleteOptions {
            purge: false,
            confirm: None,
        },
    )
    .await
    .expect("delete without purge");
    assert!(!kept.purged);
    assert!(state.cfg.data_root(&test_id("keepme01")).exists());
    assert!(state
        .store
        .get(&test_id("keepme01"))
        .await
        .expect("get")
        .is_none());

    // A wrong confirmation is refused before anything is stopped or removed.
    let refusal = match delete(
        &state,
        "purge001",
        DeleteOptions {
            purge: true,
            confirm: Some("not-the-id".to_owned()),
        },
    )
    .await
    {
        Ok(_) => panic!("a wrong confirm must be refused"),
        Err(refusal) => refusal,
    };
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refusal.kind(), "invalid_confirmation");
    assert!(
        state.cfg.data_root(&test_id("purge001")).exists(),
        "a refused purge deletes nothing"
    );
    assert!(state
        .store
        .get(&test_id("purge001"))
        .await
        .expect("get")
        .is_some());

    // The correct confirmation is honoured.
    let gone = delete(
        &state,
        "purge001",
        DeleteOptions {
            purge: true,
            confirm: Some("purge001".to_owned()),
        },
    )
    .await
    .expect("purge");
    assert!(gone.purged);
    assert!(!state.cfg.data_root(&test_id("purge001")).exists());
}

/// Test 6 — an unknown id is a named `404 instance_not_found`, not a `500`.
///
/// Driven through the real listener, so the assertion covers the router rather
/// than one handler.
#[tokio::test]
async fn an_unknown_id_is_a_named_404() {
    let dir = TempDir::new("unknown");
    let state = Arc::new(state_with(&dir, Arc::new(FakeDocker::new()), fast_config(&dir)).await);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral");
    let addr = listener.local_addr().expect("listener addr");
    let serving = tokio::spawn(async move {
        // The server loop only ends on a listener failure; the test aborts it.
        let _ = crate::serve::serve(listener, Arc::clone(&state)).await;
    });

    let (status, body) = request(addr, Method::GET, "/instances/doesnotexist", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let value: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(
        value["error"]["type"],
        serde_json::json!("instance_not_found")
    );
    assert_eq!(value["error"]["id"], serde_json::json!("doesnotexist"));

    // The same shape for an opaque route: no 500, and no socket dialled.
    let (status, body) = request(addr, Method::POST, "/instances/doesnotexist/cli", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let value: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(
        value["error"]["type"],
        serde_json::json!("instance_not_found")
    );

    // A route that is not the portal's at all is also named.
    let (status, body) = request(addr, Method::GET, "/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let value: serde_json::Value = serde_json::from_slice(&body).expect("json body");
    assert_eq!(value["error"]["type"], serde_json::json!("route_not_found"));

    serving.abort();
}

/// Test 7 — `DELETE /instances/<id>` honours the documented JSON body
/// (`{"purge":true,"confirm":"<id>"}`), not only the query-string form.
///
/// Regression for the observed live behaviour: the body was ignored, so a purge
/// request silently kept the data root.
#[tokio::test]
async fn delete_purge_honours_the_json_body() {
    let dir = TempDir::new("delete-body");
    let state = Arc::new(state_with(&dir, Arc::new(FakeDocker::new()), fast_config(&dir)).await);
    let id = test_id("purgebody1");
    seed_running(&state, "purgebody1").await;
    let root = state.cfg.data_root(&id);
    std::fs::create_dir_all(&root).expect("data root");
    std::fs::write(root.join("marker"), b"durable").expect("marker");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral");
    let addr = listener.local_addr().expect("listener addr");
    let serving = tokio::spawn(async move {
        let _ = crate::serve::serve(listener, Arc::clone(&state)).await;
    });

    let body = serde_json::json!({
        "purge": true,
        "confirm": id.as_str(),
    });
    let (status, response) = request(
        addr,
        Method::DELETE,
        &format!("/instances/{}", id.as_str()),
        Some(Bytes::from(serde_json::to_vec(&body).expect("json body"))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let value: serde_json::Value = serde_json::from_slice(&response).expect("json body");
    assert_eq!(value["purged"], serde_json::json!(true), "{value}");
    assert!(!root.exists(), "the data root must be removed by a body purge");

    serving.abort();
}

/// A create that cannot reach readiness leaves a `failed` row with the exit code
/// and the socket error, never a `running` one.
#[tokio::test]
// invariant: I-5 — `running` is written only after the gate answered.
async fn a_dead_container_leaves_a_failed_row_with_its_code() {
    let dir = TempDir::new("died");
    let state = state_with(&dir, Arc::new(FakeDocker::never_ready()), fast_config(&dir)).await;

    let refusal = match create(
        &state,
        CreateRequest {
            external_id: "died0001".to_owned(),
        },
    )
    .await
    {
        Ok(_) => panic!("a dead container must not read as running"),
        Err(refusal) => refusal,
    };
    assert_eq!(refusal.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(refusal.kind(), "container_unreachable");
    assert_eq!(refusal.body()["error"]["exit_code"], serde_json::json!(1));

    let id = validate_external_id("died0001").expect("valid id");
    let row = state.store.get(&id).await.expect("get").expect("row stays");
    assert_eq!(row.state, InstanceState::Failed);
    assert_eq!(row.exit_code, Some(1));
    assert!(row.last_error.is_some());
}
