//! Runtime invariants C4 and C5. Each test owns a fresh store and CAS dir.

use crate::{resolve_byte_path, ArtifactDownloads, ArtifactRegistry, Cas, RegisterRequest};
use helix_db::dsl::prelude::*;
use mnemos_core::{ArtifactsConfig, MnemosError};
use mnemos_storage::Storage;
use mnemos_testkit::{temp_dir, test_store, FixedEmbedder, TEST_EMBEDDING_DIM};
use serde_json::Value;

/// 32 bytes that must never appear in a graph property.
const SENTINEL: &[u8; 32] = b"MNEMOS_SENTINEL_0123456789abcdef";

fn config(root: &std::path::Path) -> ArtifactsConfig {
    ArtifactsConfig {
        enabled: true,
        dir: root.to_string_lossy().into_owned(),
        max_bytes: 1_048_576,
        allow_external: false,
        roots: Vec::new(),
        allow_server_path: false,
        inline_text_bytes: 8192,
        expose_local_path: false,
    }
}

fn request(bytes: Option<Vec<u8>>, title: &str, link_url: Option<String>) -> RegisterRequest {
    RegisterRequest {
        path: None,
        bytes,
        staged: None,
        link_url,
        link_path: None,
        title: title.to_string(),
        description: "public metadata only".to_string(),
        tags: Vec::new(),
        kind: "txt".to_string(),
        domain: String::new(),
        attach_to: Vec::new(),
        supersedes: None,
        caption: String::new(),
    }
}

fn registry(storage: Storage, cas: Cas, cfg: ArtifactsConfig) -> ArtifactRegistry {
    ArtifactRegistry::new(
        storage,
        cas,
        Box::new(FixedEmbedder::new(TEST_EMBEDDING_DIM)),
        cfg,
    )
}

/// C4 — file bytes never appear in any node property.
///
/// Same stack note as C5.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c4_no_file_bytes_in_any_node_property() {
    let dir = temp_dir("c4");
    let storage = test_store().await;
    let cas = Cas::new(dir.path());
    let cfg = config(dir.path());
    let registry = registry(storage.clone(), cas.clone(), cfg.clone());

    let mut bytes = SENTINEL.to_vec();
    bytes.extend_from_slice(b"\npublic suffix");
    let outcome = registry
        .register(request(Some(bytes.clone()), "Byte sentinel report", None))
        .await
        .expect("register artifact");
    let row = registry
        .get(outcome.artifact_id)
        .await
        .expect("read artifact")
        .expect("artifact exists");
    assert_eq!(row.title, "Byte sentinel report");
    assert_eq!(row.size_bytes, i64::try_from(bytes.len()).expect("size fits"));

    // Dump every property of every node; the title proves properties are in
    // the response, so a missing sentinel is a real negative, not an empty dump.
    // Dump both labels the registry writes. `n(NodeRef::all())` returns
    // nothing through this DSL build, so query by label instead — the point
    // of the test is the properties, not the traversal.
    let request = helix_db::QueryRequest::read(
        read_batch()
            .var_as(
                "artifacts",
                g().n_with_label("Artifact").value_map(None::<Vec<&str>>),
            )
            .var_as(
                "engrams",
                g().n_with_label("Engram").value_map(None::<Vec<&str>>),
            )
            .returning(["artifacts", "engrams"]),
    );
    let response: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .expect("dump all nodes");
    let dump = serde_json::to_string(&response).expect("serialize node dump");
    assert!(dump.contains("Byte sentinel report"), "node dump is empty");
    assert!(
        !dump.contains(std::str::from_utf8(SENTINEL).expect("sentinel is UTF-8")),
        "file bytes leaked into the graph"
    );
}

/// C5 — bytes land before the node; an orphan is removable, and a node whose
/// bytes are gone still exposes metadata while its byte path is unreadable
/// (the HTTP layer maps that state to 410 Gone).
///
/// Multi-thread + a 4 MB worker stack: the default 2 MB `#[tokio::test]`
/// stack overflows in debug builds once the registry + store futures are
/// inlined into one frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c5_bytes_before_node_and_missing_bytes() {
    let dir = temp_dir("c5");
    let storage = test_store().await;
    let cas = Cas::new(dir.path());
    let cfg = config(dir.path());
    let registry = registry(storage.clone(), cas.clone(), cfg.clone());

    // Crash window: bytes exist, no Artifact node references them yet.
    let stored = cas.store_from_bytes(b"orphan bytes").await.expect("store bytes");
    assert_eq!(
        registry
            .count_by_sha(&stored.sha256)
            .await
            .expect("count by sha"),
        0
    );
    assert!(cas.open(&stored.sha256).await.is_ok(), "bytes predate the node");
    assert!(
        cas.scan().expect("scan").contains(&stored.sha256),
        "orphan is visible to gc"
    );
    let orphan_path = cas.path_for(&stored.sha256).expect("valid digest");
    std::fs::remove_file(&orphan_path).expect("gc removes the unreferenced file");
    assert!(!cas.scan().expect("scan after gc").contains(&stored.sha256));

    // Reverse: a node exists but its bytes are missing.
    let outcome = registry
        .register(request(Some(b"present then deleted".to_vec()), "Lost bytes", None))
        .await
        .expect("register artifact");
    let sha = registry
        .get(outcome.artifact_id)
        .await
        .expect("read artifact")
        .expect("artifact exists")
        .sha256;
    let byte_path = cas.path_for(&sha).expect("valid digest");
    std::fs::remove_file(&byte_path).expect("simulate missing bytes");

    let downloads = ArtifactDownloads::new(storage.clone(), cas.clone(), cfg.clone());
    let meta = downloads
        .lookup(outcome.artifact_id)
        .await
        .expect("lookup metadata")
        .expect("node still exists");
    assert_eq!(meta.sha256, sha);
    assert_eq!(meta.title, "Lost bytes");
    match cas.open(&sha).await {
        Err(MnemosError::NotFound(_)) => {}
        Err(error) => panic!("missing bytes must be NotFound, got {error}"),
        Ok(_) => panic!("missing bytes must not open"),
    }
    let resolved = resolve_byte_path(&cas, &cfg, &meta)
        .expect("cas path resolves")
        .expect("cas storage has a local path");
    assert!(!resolved.is_file(), "byte route must report Gone (410)");
}

/// Job 5 — `MNEMOS_ARTIFACTS_MAX_BYTES` is enforced by the registration path,
/// not just the pure helper: inline bytes over the cap are refused before any
/// CAS write, and a payload exactly at the cap is accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn artifact_max_bytes_gates_registration() {
    let dir = temp_dir("max-bytes");
    let storage = test_store().await;
    let cas = Cas::new(dir.path());
    let mut cfg = config(dir.path());
    cfg.max_bytes = 64;
    let registry = registry(storage.clone(), cas.clone(), cfg.clone());

    let error = match registry
        .register(request(Some(vec![1_u8; 65]), "Too big", None))
        .await
    {
        Ok(_) => panic!("bytes over the artifact cap must be refused"),
        Err(error) => error,
    };
    match error {
        MnemosError::ArtifactTooLarge {
            size_bytes,
            max_bytes,
        } => {
            assert_eq!(size_bytes, 65);
            assert_eq!(max_bytes, 64);
        }
        other => panic!("expected ArtifactTooLarge, got {other:?}"),
    }
    assert!(cas.scan().expect("scan").is_empty(), "nothing was written");

    let outcome = registry
        .register(request(Some(vec![1_u8; 64]), "At the cap", None))
        .await
        .expect("a payload exactly at the cap is accepted");
    let row = registry
        .get(outcome.artifact_id)
        .await
        .expect("read artifact")
        .expect("artifact exists");
    assert_eq!(row.size_bytes, 64);
}
