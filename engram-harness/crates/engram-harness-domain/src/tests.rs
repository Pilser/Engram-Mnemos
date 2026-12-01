//! Pure unit tests for WP-H01: no daemon, no disk.

use std::collections::HashMap;
use std::path::PathBuf;

use uuid::Uuid;

use crate::env::{instance_env, INJECTED_KEYS};
use crate::id::{validate_external_id, ExternalId, IdError};
use crate::labels::{id_from_labels, labels, LABEL_ID, LABEL_STATE};
use crate::naming::{
    container_name, control_socket_path, data_root, provider_socket_path, CONTAINER_DATA_ROOT,
    CONTAINER_PROVIDER_DIR, CONTAINER_SOCKET_DIR,
};
use crate::spec::{GlobalEnv, InstanceSpec};
use crate::state::InstanceState;

const DASHLESS_UUID: &str = "550e8400e29b41d4a716446655440000";

/// Container-side values whose rendered path must be absolute and under `/data/helix`
/// or `/run/...`. The provider URLs are checked separately because they start with
/// the `http+unix://` scheme.
const PATH_KEYS: [&str; 10] = [
    "MNEMOS_UNIX_SOCKET",
    "MNEMOS_SOCKET",
    "MNEMOS_DATA_ROOT",
    "MNEMOS_ARTIFACTS_DIR",
    "MNEMOS_INDEX_STAMP",
    "MNEMOS_WEIGHTS_FILE",
    "MNEMOS_FEEDBACK_LOG",
    "MNEMOS_TELEMETRY_DIR",
    "MNEMOS_RERANKER_MODEL",
    "MNEMOS_DECISION_CACHE_PATH",
];

fn id() -> ExternalId {
    validate_external_id(DASHLESS_UUID).expect("dashless uuid is a valid id")
}

fn cfg() -> GlobalEnv {
    GlobalEnv {
        socket_group: "engram".to_owned(),
    }
}

fn spec(id: &ExternalId) -> InstanceSpec {
    InstanceSpec {
        id: id.clone(),
        image: "engram:0.1.0".to_owned(),
        data_dir: PathBuf::from("/var/lib/engram-harness"),
        control_socket: PathBuf::from("/run/engram/supervisor.sock"),
        provider_socket: PathBuf::from("/run/wrap/supervisor.sock"),
        env: Vec::new(),
    }
}

fn env_map(s: &InstanceSpec, c: &GlobalEnv) -> HashMap<String, String> {
    instance_env(s, c)
        .into_iter()
        .map(|entry| {
            let (key, value) = entry.split_once('=').expect("KEY=VALUE entry");
            (key.to_owned(), value.to_owned())
        })
        .collect()
}

#[test]
fn t1_rejects_every_invalid_id_form() {
    // invariant: I-1
    let dashed = "550e8400-e29b-41d4-a716-446655440000";
    assert_eq!(dashed.len(), 36);
    // The frozen contract allows dashes inside a slug (e.g. `acme-prod-01`), so a
    // dashed UUID's only violation is its 36-byte length: TooLong, not Charset.
    // `TooLong` is checked before charset deliberately — the length is the fact an
    // integrator needs in the 422 body. See `docs/contracts/external-id.md`.
    match validate_external_id(dashed) {
        Ok(_) => panic!("a dashed uuid must be refused, never normalised"),
        Err(IdError::TooLong { len }) => assert_eq!(len, 36),
        Err(other) => panic!("unexpected refusal: {other:?}"),
    }
    assert_eq!(
        validate_external_id(&"a".repeat(33)),
        Err(IdError::TooLong { len: 33 })
    );
    assert_eq!(validate_external_id("A"), Err(IdError::Charset { ch: 'A' }));
    assert_eq!(validate_external_id("-a"), Err(IdError::DashEdge));
    assert_eq!(validate_external_id("a-"), Err(IdError::DashEdge));
    assert_eq!(validate_external_id(""), Err(IdError::Empty));

    // Deserializing goes through the same validation, with no rewrite.
    let bad_json = format!("\"{}\"", "a".repeat(33));
    assert!(serde_json::from_str::<ExternalId>(&bad_json).is_err());
    assert!(serde_json::from_str::<ExternalId>("\"ACME-01\"").is_err());
}

#[test]
fn t2_accepts_dashless_uuid_byte_identical() {
    // invariant: I-1
    // `Simple` derefs to `str` but has no `as_str`; build the canonical form once.
    let generated = Uuid::new_v4().simple().to_string();
    for raw in [DASHLESS_UUID, generated.as_str()] {
        let parsed = validate_external_id(raw).expect("dashless uuid is valid");
        assert_eq!(parsed.as_str(), raw);
        let json = serde_json::to_string(&parsed).expect("serialize id");
        assert_eq!(json, format!("\"{raw}\""));
        let back: ExternalId = serde_json::from_str(&json).expect("deserialize id");
        assert_eq!(back, parsed);
    }
    assert_eq!(
        validate_external_id("acme-prod-01")
            .expect("slug form is valid")
            .as_str(),
        "acme-prod-01"
    );
}

#[test]
fn t3_one_id_across_naming_and_env() {
    // invariant: I-2
    let id = id();
    let sp = spec(&id);
    let root = PathBuf::from("/var/lib/engram-harness");
    let env = env_map(&sp, &cfg());

    let expected_name = format!("eng-{DASHLESS_UUID}");
    let expected_root = root.join(DASHLESS_UUID);
    let expected_control = format!("{CONTAINER_SOCKET_DIR}/{DASHLESS_UUID}.sock");
    let expected_provider = format!("{CONTAINER_PROVIDER_DIR}/{DASHLESS_UUID}.sock");

    assert_eq!(container_name(&id), expected_name);
    assert_eq!(data_root(&root, &id), expected_root);
    assert_eq!(control_socket_path(&id).display().to_string(), expected_control);
    assert_eq!(provider_socket_path(&id).display().to_string(), expected_provider);
    assert_eq!(
        env.get("MNEMOS_INSTANCE_ID").map(String::as_str),
        Some(DASHLESS_UUID)
    );
    assert_eq!(
        env.get("MNEMOS_DATABASE").map(String::as_str),
        Some(DASHLESS_UUID)
    );
    assert_eq!(
        env.get("MNEMOS_UNIX_SOCKET").map(String::as_str),
        Some(expected_control.as_str())
    );
    assert_eq!(
        env.get("MNEMOS_SOCKET").map(String::as_str),
        Some(expected_control.as_str())
    );
    assert_eq!(
        env.get("MNEMOS_UNIX_SOCKET_GROUP").map(String::as_str),
        Some("engram")
    );
    let expected_url = format!("http+unix://{expected_provider}?host=localhost");
    assert_eq!(
        env.get("OPENAI_BASE_URL").map(String::as_str),
        Some(expected_url.as_str())
    );
}

#[test]
fn t4_injected_env_complete_keyless_and_absolute() {
    let env = env_map(&spec(&id()), &cfg());

    assert_eq!(env.len(), INJECTED_KEYS.len());
    for key in INJECTED_KEYS {
        assert!(env.contains_key(key), "missing INJECTED key {key}");
    }
    for (key, value) in &env {
        assert!(
            value.is_empty() || !key.ends_with("_API_KEY"),
            "non-empty provider key leaked: {key}"
        );
    }
    for key in [
        "OPENAI_API_KEY",
        "MNEMOS_DECISION_API_KEY",
        "XAI_API_KEY",
        "DEEPSEEK_API_KEY",
        "ANTHROPIC_API_KEY",
    ] {
        assert_eq!(env.get(key).map(String::as_str), Some(""));
    }
    assert_eq!(env.get("MNEMOS_TELEMETRY").map(String::as_str), Some("0"));
    assert_eq!(
        env.get("HELIX_TELEMETRY_LEVEL").map(String::as_str),
        Some("off")
    );
    assert_eq!(env.get("DO_NOT_TRACK").map(String::as_str), Some("1"));
    assert_eq!(env.get("MNEMOS_TCP_ENABLED").map(String::as_str), Some("0"));
    assert_eq!(
        env.get("MNEMOS_DATA_ROOT").map(String::as_str),
        Some(CONTAINER_DATA_ROOT)
    );
    for key in PATH_KEYS {
        let value = env.get(key).unwrap_or_else(|| panic!("missing {key}"));
        assert!(value.starts_with('/'), "{key}={value} is not absolute");
        assert!(
            value.starts_with(CONTAINER_DATA_ROOT)
                || value.starts_with(CONTAINER_SOCKET_DIR)
                || value.starts_with(CONTAINER_PROVIDER_DIR),
            "{key}={value} is outside the container data/socket roots"
        );
    }
    let provider_prefix = format!("http+unix://{CONTAINER_PROVIDER_DIR}/");
    for key in ["OPENAI_BASE_URL", "EMBEDDING_BASE_URL", "MNEMOS_DECISION_BASE_URL"] {
        let value = env.get(key).unwrap_or_else(|| panic!("missing {key}"));
        assert!(
            value.starts_with(provider_prefix.as_str()),
            "{key}={value} does not go through the provider proxy"
        );
        assert!(value.ends_with("?host=localhost"));
    }
}

#[test]
fn t5_labels_round_trip_and_revalidate() {
    let id = id();
    let map = labels(&id);
    assert_eq!(map.get(LABEL_ID).map(String::as_str), Some(id.as_str()));
    assert_eq!(
        map.get(LABEL_STATE).map(String::as_str),
        Some(InstanceState::Creating.as_str())
    );
    assert_eq!(id_from_labels(&map), Some(id.clone()));

    let mut bad = map;
    bad.insert(
        LABEL_ID.to_owned(),
        "550E8400-E29B-41D4-A716-446655440000".to_owned(),
    );
    assert_eq!(id_from_labels(&bad), None);
    bad.insert(LABEL_ID.to_owned(), String::new());
    assert_eq!(id_from_labels(&bad), None);
    assert_eq!(id_from_labels(&HashMap::new()), None);
}
