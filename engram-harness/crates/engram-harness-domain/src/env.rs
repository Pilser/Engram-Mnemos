//! Render the INJECTED env table from `docs/contracts/env-split.md`.

use std::path::Path;

use crate::naming::{control_socket_path, provider_socket_path, CONTAINER_DATA_ROOT};
use crate::spec::{GlobalEnv, InstanceSpec};

/// Every INJECTED key, in contract order. A test uses this to prove completeness.
pub const INJECTED_KEYS: [&str; 27] = [
    // Identity and transport
    "MNEMOS_INSTANCE_ID",
    "MNEMOS_UNIX_SOCKET",
    "MNEMOS_SOCKET",
    "MNEMOS_UNIX_SOCKET_MODE",
    "MNEMOS_UNIX_SOCKET_GROUP",
    "MNEMOS_TCP_ENABLED",
    // Storage
    "MNEMOS_BACKEND",
    "MNEMOS_DATA_ROOT",
    "MNEMOS_DATABASE",
    "MNEMOS_ARTIFACTS_DIR",
    "MNEMOS_INDEX_STAMP",
    // Paths that must not be left unset
    "MNEMOS_WEIGHTS_FILE",
    "MNEMOS_FEEDBACK_LOG",
    "MNEMOS_TELEMETRY_DIR",
    "MNEMOS_RERANKER_MODEL",
    "MNEMOS_DECISION_CACHE_PATH",
    // Providers — the keyless guarantee
    "OPENAI_BASE_URL",
    "EMBEDDING_BASE_URL",
    "MNEMOS_DECISION_BASE_URL",
    "OPENAI_API_KEY",
    "MNEMOS_DECISION_API_KEY",
    "XAI_API_KEY",
    "DEEPSEEK_API_KEY",
    "ANTHROPIC_API_KEY",
    // Telemetry — two systems, both off
    "MNEMOS_TELEMETRY",
    "HELIX_TELEMETRY_LEVEL",
    "DO_NOT_TRACK",
];

/// Pinned index-stamp filename under `CONTAINER_DATA_ROOT`.
const INDEX_STAMP: &str = ".indexes-v2.ok";

/// Build an absolute container-side path under `/data/helix`.
fn data_path(leaf: &str) -> String {
    Path::new(CONTAINER_DATA_ROOT).join(leaf).display().to_string()
}

/// Render the INJECTED env for one instance. Never includes a provider key.
///
/// Returns `Vec<String>` of `KEY=VALUE` entries, in the order of the INJECTED
/// tables in `env-split.md`. A key contains no `=`, so split on the first `=` to
/// recover pairs. Container-side paths come from the naming constants and the
/// validated id, never from the host-side path fields of `InstanceSpec`.
#[must_use]
pub fn instance_env(spec: &InstanceSpec, cfg: &GlobalEnv) -> Vec<String> {
    let id = spec.id.as_str();
    let control = control_socket_path(&spec.id).display().to_string();
    // One proxy serves every instance, so the path is a constant. The id
    // travels in `X-Engram-Instance`, which Engram sends on every call.
    let provider_url = format!(
        "http+unix://{}?host=localhost",
        provider_socket_path().display()
    );

    vec![
        // Identity and transport
        format!("MNEMOS_INSTANCE_ID={id}"),
        format!("MNEMOS_UNIX_SOCKET={control}"),
        format!("MNEMOS_SOCKET={control}"),
        // `0666`: the harness runs OUTSIDE the container as a different uid and
        // is not in the image's group, so it cannot dial a `0660` socket. Setting
        // the group does not help either — Engram resolves the group *by name*
        // inside the container, and the harness's uid is not in it. Filesystem
        // permission on a busybox of sockets is not the security boundary here;
        // the mounted directory is, and the portal is the only caller.
        "MNEMOS_UNIX_SOCKET_MODE=0666".to_owned(),
        format!("MNEMOS_UNIX_SOCKET_GROUP={}", cfg.socket_group),
        "MNEMOS_TCP_ENABLED=0".to_owned(),
        // Storage
        "MNEMOS_BACKEND=disk".to_owned(),
        format!("MNEMOS_DATA_ROOT={CONTAINER_DATA_ROOT}"),
        format!("MNEMOS_DATABASE={id}"),
        format!("MNEMOS_ARTIFACTS_DIR={}", data_path("artifacts")),
        format!("MNEMOS_INDEX_STAMP={}", data_path(INDEX_STAMP)),
        // The five paths that must not be left unset
        format!("MNEMOS_WEIGHTS_FILE={}", data_path("mnemos-weights.json")),
        format!("MNEMOS_FEEDBACK_LOG={}", data_path("feedback.jsonl")),
        format!("MNEMOS_TELEMETRY_DIR={}", data_path("telemetry")),
        format!("MNEMOS_RERANKER_MODEL={}", data_path("reranker.json")),
        format!(
            "MNEMOS_DECISION_CACHE_PATH={}",
            data_path("decision-cache.jsonl")
        ),
        // Providers — the keyless guarantee
        format!("OPENAI_BASE_URL={provider_url}"),
        format!("EMBEDDING_BASE_URL={provider_url}"),
        format!("MNEMOS_DECISION_BASE_URL={provider_url}"),
        "OPENAI_API_KEY=".to_owned(),
        "MNEMOS_DECISION_API_KEY=".to_owned(),
        "XAI_API_KEY=".to_owned(),
        "DEEPSEEK_API_KEY=".to_owned(),
        "ANTHROPIC_API_KEY=".to_owned(),
        // Telemetry — two different systems, both off
        // Telemetry — two different systems. `HELIX_TELEMETRY_LEVEL` is the
        // third-party one that egresses; it must be off. `MNEMOS_TELEMETRY` is
        // Engram's LOCAL counters with no egress, and `/status` derives
        // `degraded` and `providers.*.errors` from them — setting it to 0 makes a
        // container with a dead provider report itself healthy.
        "MNEMOS_TELEMETRY=1".to_owned(),
        "HELIX_TELEMETRY_LEVEL=off".to_owned(),
        "DO_NOT_TRACK=1".to_owned(),

        // Model selection. The HARNESS owns these — one image, one model set —
        // and the container must not invent them. With `LLM_MODEL` unset Engram
        // posts an empty `model` field, which the upstream rejects and which
        // surfaces only as "emotional valence scoring failed", three layers away
        // from the cause. `EMBEDDING_DIM` matters twice over: it must match the
        // vector index the store was built with, or Engram refuses to start.
        format!("LLM_PROVIDER={}", cfg.llm_provider),
        format!("LLM_MODEL={}", cfg.llm_model),
        format!("EMBEDDING_PROVIDER={}", cfg.embedding_provider),
        format!("EMBEDDING_MODEL={}", cfg.embedding_model),
        format!("EMBEDDING_DIM={}", cfg.embedding_dim),
        format!("MNEMOS_DECISION_MODEL={}", cfg.decision_model),
    ]
}
