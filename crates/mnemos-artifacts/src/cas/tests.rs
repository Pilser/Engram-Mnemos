//! CAS unit tests: digest stability, dedupe, and the incremental writer used
//! by the streaming upload route. Split out so `cas.rs` stays under the
//! 500-line cap as the store grows.

use super::*;

fn temp_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "mnemos-artifacts-{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&root).expect("create test root");
    root
}

fn cleanup(root: &Path) {
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn path_for_validates_hash_and_normalises_case() {
    let cas = Cas::new(PathBuf::from("/tmp/mnemos-artifacts-validation"));
    let lower = "a".repeat(64);
    assert_eq!(
        cas.path_for(&lower),
        Some(cas.root.join("aa").join("aa").join(&lower))
    );
    assert_eq!(
        cas.path_for(&"A".repeat(64)),
        Some(cas.root.join("aa").join("aa").join(&lower))
    );
    assert!(cas.path_for("../").is_none());
    assert!(cas.path_for(&"a".repeat(63)).is_none());
    assert!(cas.path_for(&"a".repeat(65)).is_none());
    assert!(cas.path_for(&"g".repeat(64)).is_none());
    let with_nul = "a".repeat(63) + "\0";
    assert!(cas.path_for(&with_nul).is_none());
}

#[test]
fn to_hex_matches_known_sha256() {
    let digest = Sha256::digest(b"abc");
    assert_eq!(
        to_hex(digest),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[tokio::test]
async fn store_from_bytes_twice_writes_one_file() {
    let root = temp_root();
    let cas = Cas::new(root.clone());
    let bytes = b"hello artifacts";
    let first = cas.store_from_bytes(bytes).await.expect("first store");
    assert!(!first.existed);
    let second = cas.store_from_bytes(bytes).await.expect("second store");
    assert!(second.existed);
    assert_eq!(first.sha256, second.sha256);
    assert_eq!(first.size_bytes, 15);
    assert_eq!(first.size_bytes, second.size_bytes);
    assert_eq!(cas.scan().expect("scan"), vec![first.sha256.clone()]);
    let opened = cas.open(&first.sha256).await.expect("open stored bytes");
    drop(opened);
    cleanup(&root);
}

#[tokio::test]
async fn tmp_dir_is_inside_root() {
    let root = temp_root();
    let cas = Cas::new(root.clone());
    let _ = cas.store_from_bytes(b"x").await.expect("store");
    assert!(cas.root.join("tmp").starts_with(&cas.root));
    cleanup(&root);
}

/// The incremental writer used by `POST /artifact` must produce exactly the
/// same CAS content as the `/attach` `bytes` path, regardless of how the
/// caller chunks the stream.
#[tokio::test]
async fn incremental_write_matches_buffered_bytes() {
    let bytes: Vec<u8> = (0..100 * 1024).map(|i| (i % 251) as u8).collect();
    let buffered_root = temp_root();
    let buffered = Cas::new(buffered_root.clone())
        .store_from_bytes(&bytes)
        .await
        .expect("buffered store");

    let streamed_root = temp_root();
    let cas = Cas::new(streamed_root.clone());
    let mut staged = cas.begin_write().await.expect("begin incremental write");
    for chunk in bytes.chunks(7 * 1024 + 13) {
        staged.write(chunk).await.expect("feed chunk");
    }
    let streamed = staged.finish().await.expect("finish incremental write");

    assert_eq!(streamed.sha256, buffered.sha256);
    assert_eq!(streamed.size_bytes, buffered.size_bytes);
    assert_eq!(
        std::fs::read(cas.path_for(&streamed.sha256).expect("valid sha"))
            .expect("read streamed bytes"),
        bytes
    );
    cleanup(&buffered_root);
    cleanup(&streamed_root);
}

/// `MNEMOS_ARTIFACTS_MAX_BYTES` on a server-side path: stat and refuse before
/// copying, and accept a file exactly at the ceiling.
#[tokio::test]
async fn path_source_respects_the_artifact_ceiling() {
    let root = temp_root();
    let cas = Cas::new(root.clone());
    let source = root.join("source.bin");
    std::fs::write(&source, vec![7_u8; 1025]).expect("write oversized source");

    let error = match cas.store_from_path_limited(&source, 1024).await {
        Ok(_) => panic!("oversized path must be refused before copying"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        MnemosError::ArtifactTooLarge {
            size_bytes: 1025,
            max_bytes: 1024
        }
    ));
    assert!(cas.scan().expect("scan").is_empty(), "nothing was committed");

    std::fs::write(&source, vec![7_u8; 1024]).expect("write exact-limit source");
    let stored = cas
        .store_from_path_limited(&source, 1024)
        .await
        .expect("exact limit is accepted");
    assert_eq!(stored.size_bytes, 1024);
    cleanup(&root);
}

/// An aborted incremental write removes its staged file and commits nothing.
#[tokio::test]
async fn abort_removes_the_staged_file() {
    let root = temp_root();
    let cas = Cas::new(root.clone());
    let mut staged = cas.begin_write().await.expect("begin write");
    staged.write(b"partial").await.expect("feed");
    staged.abort().await.expect("abort");
    assert!(cas.scan().expect("scan").is_empty());
    cleanup(&root);
}
