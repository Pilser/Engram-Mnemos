//! Tests for the streaming `POST /artifact` upload route.

use super::*;
use crate::artifact::ArtifactLookup;
use http_body_util::{BodyExt as _, Full};
use mnemos_artifacts::{Cas, StoredFile};
use mnemos_core::ArtifactsConfig;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct CasSource {
    cas: Cas,
    config: ArtifactsConfig,
}

impl ArtifactSource for CasSource {
    fn lookup(&self, _id: u64) -> Pin<Box<dyn Future<Output = ArtifactLookup> + Send + '_>> {
        Box::pin(async { ArtifactLookup::Missing })
    }

    fn cas(&self) -> Option<&Cas> {
        Some(&self.cas)
    }

    fn artifacts_config(&self) -> Option<&ArtifactsConfig> {
        Some(&self.config)
    }
}

/// Records the staged handoff exactly like the registry does: the upload
/// already committed the bytes, so no second copy is made here.
struct RecordingAttacher {
    stored: Arc<Mutex<Option<StoredFile>>>,
}

impl ArtifactAttacher for RecordingAttacher {
    fn attach(
        &self,
        req: AttachRequest,
    ) -> Pin<Box<dyn Future<Output = Result<AttachOutcome>> + Send + '_>> {
        let stored = Arc::clone(&self.stored);
        Box::pin(async move {
            assert!(req.path.is_none(), "streamed upload must not re-copy a path");
            let file = req.staged.clone().expect("upload hands over staged bytes");
            assert!(req.description == "probe");
            assert_eq!(req.tags, vec!["a".to_string(), "b".to_string()]);
            assert_eq!(req.attach_to, vec![7_u64]);
            assert_eq!(req.kind, "");
            assert_eq!(req.domain, "");
            *stored.lock().expect("recorder lock") = Some(file.clone());
            Ok(AttachOutcome {
                artifact_id: 42,
                deduped: file.existed,
            })
        })
    }
}

fn temp_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("mnemos-upload-{}-{label}", std::process::id()))
}

#[test]
fn query_decoding_handles_escapes_and_multibyte_text() {
    assert_eq!(decode("a+b"), "a b");
    assert_eq!(decode("caf%C3%A9"), "café");
    // A truncated or invalid escape is literal text, never a panic.
    assert_eq!(decode("%aé"), "%aé");
    assert_eq!(decode("100%"), "100%");
    assert_eq!(decode("%zz"), "%zz");
}

#[tokio::test]
async fn streamed_upload_matches_attach_bytes_sha256() {
    let root = temp_root("sha");
    let _ = std::fs::remove_dir_all(&root);
    let cas = Cas::new(&root);
    let bytes: Vec<u8> = (0..100 * 1024).map(|index| (index % 251) as u8).collect();

    // The `/attach` bytes path is the reference digest.
    let reference = cas.store_from_bytes(&bytes).await.expect("reference store");
    let recorder = RecordingAttacher {
        stored: Arc::new(Mutex::new(None)),
    };
    let source = CasSource {
        cas: cas.clone(),
        config: ArtifactsConfig {
            max_bytes: i64::MAX,
            ..ArtifactsConfig::default()
        },
    };
    let req = hyper::Request::builder()
        .method("POST")
        .uri("/artifact?description=probe&tag=a&tag=b&attach_engram=7")
        .header("content-type", "application/octet-stream")
        .body(Full::new(Bytes::from(bytes)))
        .expect("upload request builds");

    let response = handle_upload(&source, &recorder, req).await;
    assert_eq!(response.status(), hyper::StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect upload response")
        .to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).expect("json response");
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["artifact_id"], 42);
    // `deduped` comes from the CAS: the reference digest was already
    // present, so the streamed commit deduped against it.
    assert_eq!(value["data"]["deduped"], true);
    let stored = recorder.stored.lock().expect("recorder lock").clone();
    assert_eq!(
        stored.expect("upload stored a file").sha256,
        reference.sha256
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn upload_without_description_is_400_and_names_the_field() {
    let root = temp_root("missing-description");
    let _ = std::fs::remove_dir_all(&root);
    let cas = Cas::new(&root);
    let source = CasSource {
        cas: cas.clone(),
        config: ArtifactsConfig {
            max_bytes: i64::MAX,
            ..ArtifactsConfig::default()
        },
    };
    let recorder = RecordingAttacher {
        stored: Arc::new(Mutex::new(None)),
    };
    let req = hyper::Request::builder()
        .method("POST")
        .uri("/artifact?title=x")
        .body(Full::new(Bytes::from_static(b"abc")))
        .expect("upload request builds");
    let response = handle_upload(&source, &recorder, req).await;
    assert_eq!(response.status(), hyper::StatusCode::BAD_REQUEST);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect response")
        .to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).expect("json response");
    assert_eq!(value["ok"], false);
    assert!(value["error"].as_str().expect("error text").contains("description"));
    let _ = std::fs::remove_dir_all(&root);
}

/// `MNEMOS_ARTIFACTS_MAX_BYTES` is a different limit from the 8 MiB JSON
/// body cap: the stream is cut off mid-body and its temp file is removed.
#[tokio::test]
async fn oversized_upload_is_413_and_leaves_no_temp_file() {
    let root = temp_root("oversize");
    let _ = std::fs::remove_dir_all(&root);
    let cas = Cas::new(&root);
    let source = CasSource {
        cas: cas.clone(),
        config: ArtifactsConfig {
            max_bytes: 1024,
            ..ArtifactsConfig::default()
        },
    };
    let recorder = RecordingAttacher {
        stored: Arc::new(Mutex::new(None)),
    };
    let req = hyper::Request::builder()
        .method("POST")
        .uri("/artifact?description=big")
        .body(Full::new(Bytes::from(vec![1_u8; 4096])))
        .expect("oversized upload builds");

    let response = handle_upload(&source, &recorder, req).await;
    assert_eq!(response.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect response")
        .to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&body).expect("json response");
    assert_eq!(value["ok"], false);
    assert!(value["error"]
        .as_str()
        .expect("error text")
        .contains("MNEMOS_ARTIFACTS_MAX_BYTES"));
    assert!(recorder.stored.lock().expect("recorder lock").is_none());
    assert!(cas.scan().expect("scan").is_empty());
    assert_eq!(
        std::fs::read_dir(root.join("tmp"))
            .expect("tmp dir")
            .count(),
        0,
        "aborted upload must delete its staged file"
    );
    let _ = std::fs::remove_dir_all(&root);
}
}
