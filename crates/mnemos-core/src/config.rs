//! Configuration — env-loadable, serializable.

use serde::{Deserialize, Serialize};

mod limits;

pub use limits::{max_body_bytes_from_env, DEFAULT_MAX_BODY_BYTES};

/// Top-level config: `MnemosConfig::from_env()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MnemosConfig {
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub stimulation: StimulationConfig,
    #[serde(default)]
    pub consolidation: ConsolidationConfig,
    #[serde(default)]
    pub artifacts: ArtifactsConfig,
    #[serde(default)]
    pub documents: DocumentsConfig,
    #[serde(default)]
    pub decisions: DecisionsConfig,
    #[serde(default)]
    pub transport: TransportConfig,
}

impl MnemosConfig {
    /// Load from env vars with sensible local defaults.
    /// `HELIX_URL` (default `http://localhost:6969`),
    /// `OPENAI_API_KEY`, `OPENAI_BASE_URL`, `LLM_MODEL`.
    ///
    /// # Errors
    ///
    /// Currently never fails — returns `Ok` for forward compatibility with
    /// fallible config sources.
    pub fn from_env() -> Result<Self, crate::MnemosError> {
        Ok(Self {
            storage: StorageConfig::from_env(),
            llm: LlmConfig::from_env(),
            stimulation: StimulationConfig::default(),
            consolidation: ConsolidationConfig::default(),
            artifacts: ArtifactsConfig::from_env(),
            documents: DocumentsConfig::from_env(),
            decisions: DecisionsConfig::from_env(),
            transport: TransportConfig::from_env(),
        })
    }
}

/// Storage backend.
///
/// Uses the `helix-db` git SDK (`branch = "main"`) with the `embedded`
/// feature: `Http` talks to a Helix server, `Embedded*` runs the engine
/// in-process via `Client::open`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    /// `HelixDB` HTTP endpoint (used by `Http` backend).
    pub url: String,
    /// Local data root for the `EmbeddedDisk` backend (default).
    pub data_root: String,
    /// Logical database name (all backends).
    pub database: String,
    /// Requested backend (see [`StorageConfig::effective_backend`]).
    #[serde(default)]
    pub backend: StorageBackend,
    /// S3 bucket for `ObjectStorage` (empty = not configured).
    #[serde(default)]
    pub object_bucket: String,
    /// S3 region for `ObjectStorage`.
    #[serde(default = "default_object_region")]
    pub object_region: String,
    /// Custom endpoint for S3-compatible stores (e.g. `MinIO` in `Docker`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_endpoint: Option<String>,
    /// Allow plain-HTTP endpoint (local `MinIO` / tests only).
    #[serde(default)]
    pub object_allow_http: bool,
}

fn default_object_region() -> String {
    "us-east-1".to_string()
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl StorageConfig {
    #[must_use]
    pub fn from_env() -> Self {
        let mut data_root = std::env::var("MNEMOS_DATA_ROOT")
            .unwrap_or_else(|_| "./data/helix".to_string());
        // When binary is at deploy/engram and data_root is "data/helix" (from deploy/.env),
        // resolve it relative to the binary's directory so it stays in deploy/ regardless of CWD.
        // This makes `cd deploy && ./engram` and `./deploy/engram` from repo root both use deploy/data/helix.
        if data_root == "data/helix" || data_root == "./data/helix" {
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    if dir.ends_with("deploy") {
                        data_root = dir.join("data/helix").to_string_lossy().to_string();
                    }
                }
            }
        }
        Self {
            url: std::env::var("HELIX_URL")
                .unwrap_or_else(|_| "http://localhost:6969".to_string()),
            data_root,
            database: std::env::var("MNEMOS_DATABASE")
                .unwrap_or_else(|_| "mnemos".to_string()),
            backend: StorageBackend::from_env(),
            object_bucket: std::env::var("MNEMOS_OBJECT_BUCKET").unwrap_or_default(),
            object_region: std::env::var("MNEMOS_OBJECT_REGION")
                .unwrap_or_else(|_| "us-east-1".to_string()),
            object_endpoint: std::env::var("MNEMOS_OBJECT_ENDPOINT")
                .ok()
                .filter(|s| !s.is_empty()),
            object_allow_http: parse_bool_env("MNEMOS_OBJECT_ALLOW_HTTP", false),
        }
    }

    /// Resolve the requested backend to one that can actually open.
    ///
    /// Fallback chain: disk is the default; a disk request with an empty
    /// `data_root` (disabled/unconfigured) falls back to memory; an object
    /// request without a bucket falls back to disk, then memory. `Http`
    /// never falls back (explicit server mode).
    #[must_use]
    pub fn effective_backend(&self) -> StorageBackend {
        match self.backend {
            StorageBackend::Http | StorageBackend::EmbeddedMemory => self.backend,
            StorageBackend::EmbeddedDisk => {
                if self.data_root.trim().is_empty() {
                    StorageBackend::EmbeddedMemory
                } else {
                    StorageBackend::EmbeddedDisk
                }
            }
            StorageBackend::ObjectStorage => {
                if self.object_bucket.trim().is_empty() {
                    // Object store not configured — degrade gracefully.
                    Self {
                        backend: StorageBackend::EmbeddedDisk,
                        ..self.clone()
                    }
                    .effective_backend()
                } else {
                    StorageBackend::ObjectStorage
                }
            }
        }
    }
}

/// Parse a truthy env var (`1`/`true`/`yes`, case-insensitive).
fn parse_bool_env(name: &str, default: bool) -> bool {
    std::env::var(name).ok().map_or(default, |v| {
        matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    })
}

/// Parse a numeric env var, falling back on unset or malformed input.
pub(crate) fn parse_num_env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<T>().ok())
        .unwrap_or(default)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StorageBackend {
    /// HTTP client against a Helix server (`HELIX_URL`).
    Http,
    /// Embedded engine on local disk (`MNEMOS_DATA_ROOT`). **Default.**
    #[default]
    EmbeddedDisk,
    /// Embedded engine in-process memory (tests, fallback).
    EmbeddedMemory,
    /// Embedded engine on S3-compatible storage (needs bucket config).
    ObjectStorage,
}

impl StorageBackend {
    /// Parse `MNEMOS_BACKEND` (case-insensitive, `/`/`-`/`_` tolerant).
    ///
    /// Accepts: `disk`, `embedded`, `embedded-disk`, `memory`,
    /// `embedded-memory`, `object`, `object-storage`, `s3`, `http`, `server`.
    /// Unknown or unset values fall back to the default (`EmbeddedDisk`).
    #[must_use]
    pub fn from_env() -> Self {
        std::env::var("MNEMOS_BACKEND")
            .ok()
            .map_or(Self::default(), |v| Self::parse(&v))
    }

    /// Parse a backend name (case-insensitive, `/`/`-`/`_` tolerant).
    #[must_use]
    pub fn parse(s: &str) -> Self {
        let n = s
            .to_ascii_lowercase()
            .replace(['-', '_', '/'], "");
        match n.as_str() {
            "http" | "server" => Self::Http,
            "memory" | "embeddedmemory" | "inmemory" => Self::EmbeddedMemory,
            "object" | "objectstorage" | "s3" | "objectstore" => Self::ObjectStorage,
            _ => Self::EmbeddedDisk,
        }
    }
}

/// Unified LLM config (OpenAI-compatible chat + embeddings).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub embedding_model: String,
    /// Optional separate base URL for embeddings (e.g. local Docker `http://localhost:8699/v1`).
    /// Falls back to `base_url` when unset.
    #[serde(default)]
    pub embedding_base_url: String,
    /// Embedding vector dimension for the vector index. From `EMBEDDING_DIM`;
    /// defaults to 384 for local embeddings, 1536 otherwise (OpenAI).
    #[serde(default = "default_embedding_dim")]
    pub embedding_dim: usize,
}

/// Default embedding dimension (OpenAI).
fn default_embedding_dim() -> usize {
    1536
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl LlmConfig {
    #[must_use]
    pub fn from_env() -> Self {
        let base_url = std::env::var("OPENAI_BASE_URL")
            .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
        let embedding_base_url = std::env::var("EMBEDDING_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| base_url.clone());
        Self {
            api_key: std::env::var("OPENAI_API_KEY").unwrap_or_default(),
            base_url,
            model: std::env::var("LLM_MODEL")
                .unwrap_or_else(|_| "gpt-4o-mini".to_string()),
            embedding_model: std::env::var("EMBEDDING_MODEL")
                .unwrap_or_else(|_| "text-embedding-3-small".to_string()),
            embedding_base_url,
            embedding_dim: embedding_dim_from_env(),
        }
    }
}

/// Resolve the embedding vector dimension from env.
///
/// Explicit `EMBEDDING_DIM` always wins; otherwise 384 for local embeddings,
/// 1536 for OpenAI-compatible endpoints. Shared by `LlmConfig::from_env` and
/// the `setup` command path so both read the same source of truth.
#[must_use]
pub fn embedding_dim_from_env() -> usize {
    if let Some(d) = std::env::var("EMBEDDING_DIM")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|d| *d > 0)
    {
        return d;
    }
    let local = std::env::var("EMBEDDING_PROVIDER")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("local"));
    if local {
        384
    } else {
        1536
    }
}

/// Spreading-activation weights (see retrieval doc edge-weight table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StimulationConfig {
    pub alpha_recalls: f64,
    pub alpha_abstracts_to: f64,
    pub alpha_reinforces: f64,
    pub alpha_temporal: f64,
    pub alpha_contradicts: f64,
    pub alpha_defines: f64,
    pub alpha_spawned_from: f64,
    pub beta_recurrent: f64,
    pub gamma_decay: f64,
    pub tau_threshold: f64,
    pub max_iterations: usize,
    pub seed_limit: i64,
}

impl Default for StimulationConfig {
    fn default() -> Self {
        Self {
            alpha_recalls: 0.70,
            alpha_abstracts_to: 0.50,
            alpha_reinforces: 0.60,
            alpha_temporal: 0.30,
            alpha_contradicts: -0.40,
            alpha_defines: 0.20,
            alpha_spawned_from: 0.45,
            beta_recurrent: 0.35,
            gamma_decay: 0.75,
            tau_threshold: 0.15,
            max_iterations: 4,
            seed_limit: 15,
        }
    }
}

/// Thresholds for the consolidation ("sleep") cycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsolidationConfig {
    pub prune_retention: f64,
    pub prune_importance: f64,
    pub compress_retention: f64,
    pub compress_importance: f64,
    pub promote_retention: f64,
    pub promote_min_activations: i64,
    pub mitosis_min_engrams: i64,
}

impl Default for ConsolidationConfig {
    fn default() -> Self {
        Self {
            prune_retention: 0.05,
            prune_importance: 0.1,
            compress_retention: 0.15,
            compress_importance: 0.3,
            promote_retention: 0.8,
            promote_min_activations: 20,
            mitosis_min_engrams: 10,
        }
    }
}

/// File/artifact storage (§docs/documents-artifacts-and-feed Part B, F).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactsConfig {
    /// `MNEMOS_ARTIFACTS`: `0` disables the endpoints and `POST /attach`.
    pub enabled: bool,
    /// `MNEMOS_ARTIFACTS_DIR`. Empty = `$MNEMOS_DATA_ROOT/artifacts`, resolved lazily.
    pub dir: String,
    /// `MNEMOS_ARTIFACTS_MAX_BYTES`: per-file ceiling (default 256 MiB).
    ///
    /// Distinct from `MNEMOS_MAX_BODY_BYTES` (8 MiB), which caps buffered JSON
    /// request bodies. This cap applies to single artifacts: inline bytes,
    /// server-side paths, and the streaming `POST /artifact` route.
    pub max_bytes: i64,
    /// `MNEMOS_ARTIFACTS_ALLOW_EXTERNAL`: allow `storage=file` links to absolute paths.
    pub allow_external: bool,
    /// `MNEMOS_ARTIFACTS_ROOTS`: comma-separated allowed absolute roots for `storage=file`.
    pub roots: Vec<String>,
    /// `MNEMOS_ARTIFACTS_ALLOW_SERVER_PATH`: allow `POST /attach` to read a server-side path.
    pub allow_server_path: bool,
    /// `MNEMOS_ARTIFACTS_INLINE_TEXT_BYTES`: cap for `artifact info --with-text`.
    pub inline_text_bytes: usize,
    /// `MNEMOS_ARTIFACTS_EXPOSE_LOCAL_PATH`: expose the on-disk path to local agents.
    pub expose_local_path: bool,
}

impl Default for ArtifactsConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl ArtifactsConfig {
    /// Load artifact settings from env; defaults keep artifacts on at 256 MiB per file.
    #[must_use]
    pub fn from_env() -> Self {
        let roots = std::env::var("MNEMOS_ARTIFACTS_ROOTS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        Self {
            enabled: parse_bool_env("MNEMOS_ARTIFACTS", true),
            dir: std::env::var("MNEMOS_ARTIFACTS_DIR").unwrap_or_default(),
            max_bytes: parse_num_env("MNEMOS_ARTIFACTS_MAX_BYTES", 268_435_456),
            allow_external: parse_bool_env("MNEMOS_ARTIFACTS_ALLOW_EXTERNAL", false),
            roots,
            allow_server_path: parse_bool_env("MNEMOS_ARTIFACTS_ALLOW_SERVER_PATH", false),
            inline_text_bytes: parse_num_env("MNEMOS_ARTIFACTS_INLINE_TEXT_BYTES", 8192),
            expose_local_path: parse_bool_env("MNEMOS_ARTIFACTS_EXPOSE_LOCAL_PATH", false),
        }
    }

    /// Effective artifact directory (config dir, else `<data_root>/artifacts`).
    #[must_use]
    pub fn effective_dir(&self, storage: &StorageConfig) -> std::path::PathBuf {
        if self.dir.trim().is_empty() {
            std::path::Path::new(&storage.data_root).join("artifacts")
        } else {
            std::path::PathBuf::from(&self.dir)
        }
    }
}

/// Document/feed behaviour (§docs/documents-artifacts-and-feed B6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentsConfig {
    /// `MNEMOS_DOCUMENT_MAX_CHUNKS`: hard cap on chunks per document; refuses, never truncates.
    pub max_chunks: i64,
    /// `MNEMOS_SEQ_FLAT`: `1` = old flat `sequential_chain` shape (compat window).
    pub seq_flat: bool,
}

impl Default for DocumentsConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl DocumentsConfig {
    /// Load document settings from env; there are deliberately no chunk-size knobs.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            max_chunks: parse_num_env("MNEMOS_DOCUMENT_MAX_CHUNKS", 4096),
            seq_flat: parse_bool_env("MNEMOS_SEQ_FLAT", false),
        }
    }
}

/// Decision-provider settings (§docs/multi-domain-and-decision-architecture B2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionsConfig {
    /// `MNEMOS_DECISION_CONFIG`: path to a `TOML`/`JSON` provider registry; empty = env-only.
    pub config_path: String,
    /// `MNEMOS_DECISION_BASE_URL`: `http://` or `http+unix://` endpoint of the env-only provider.
    pub base_url: String,
    /// `MNEMOS_DECISION_MODEL`: model name for the env-only provider.
    pub model: String,
    /// `MNEMOS_DECISION_API_KEY`: bearer token for the env-only provider.
    pub api_key: String,
    /// `MNEMOS_DECISION_TIMEOUT_MS`: per-request timeout in ms (default 8000).
    pub timeout_ms: u64,
    /// `MNEMOS_DECISION_MAX_RETRIES`: transient-failure retries (default 2).
    pub max_retries: u32,
    /// Circuit-breaker failure threshold (default 5; file-only).
    pub circuit_failures: u32,
    /// Circuit-breaker reset delay in ms (default 30000; file-only).
    pub circuit_reset_ms: u64,
    /// `MNEMOS_DECISION_CACHE_PATH`: empty = `$data_root/decision-cache.jsonl`.
    pub cache_path: String,
    /// `MNEMOS_DECISION_CACHE_TTL_SECS`: cache entry lifetime (default 86400).
    pub cache_ttl_secs: u64,
    /// Maximum cached decisions (default 200000; file-only).
    pub cache_max_entries: u64,
    /// `MNEMOS_DECISION_ENABLED`: unset = enabled iff `base_url` is set. Disabled means every
    /// decision returns the documented default and the engine stays fully functional (degraded).
    pub enabled: bool,
}

impl Default for DecisionsConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl DecisionsConfig {
    /// Load decision settings from env.
    ///
    /// A registry file (`MNEMOS_DECISION_CONFIG`) opts decisions in on its own,
    /// because the base URL and model live inside it rather than in env. An
    /// explicit `MNEMOS_DECISION_ENABLED=0` still wins: "off" must mean off,
    /// or a deployment cannot disable decisions without deleting the file.
    #[must_use]
    pub fn from_env() -> Self {
        let base_url = std::env::var("MNEMOS_DECISION_BASE_URL").unwrap_or_default();
        let config_path = std::env::var("MNEMOS_DECISION_CONFIG").unwrap_or_default();
        let enabled = parse_bool_env(
            "MNEMOS_DECISION_ENABLED",
            !base_url.is_empty() || !config_path.trim().is_empty(),
        );
        Self {
            config_path,
            base_url,
            model: std::env::var("MNEMOS_DECISION_MODEL").unwrap_or_default(),
            api_key: std::env::var("MNEMOS_DECISION_API_KEY").unwrap_or_default(),
            timeout_ms: parse_num_env("MNEMOS_DECISION_TIMEOUT_MS", 8000),
            max_retries: parse_num_env("MNEMOS_DECISION_MAX_RETRIES", 2),
            circuit_failures: 5,
            circuit_reset_ms: 30_000,
            cache_path: std::env::var("MNEMOS_DECISION_CACHE_PATH").unwrap_or_default(),
            cache_ttl_secs: parse_num_env("MNEMOS_DECISION_CACHE_TTL_SECS", 86_400),
            cache_max_entries: 200_000,
            enabled,
        }
    }
}

/// Inbound interface and instance identity (§docs/interfaces-and-airgapped-containers).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportConfig {
    /// `MNEMOS_UNIX_SOCKET`: socket to listen on; empty = TCP only (today's behaviour).
    pub unix_socket: String,
    /// `MNEMOS_UNIX_SOCKET_MODE`: octal mode string, e.g. `0660`.
    pub unix_socket_mode: String,
    /// `MNEMOS_UNIX_SOCKET_GROUP`: optional group to chgrp the socket to.
    pub unix_socket_group: String,
    /// `MNEMOS_TCP_ENABLED`: `0` = no TCP listener at all.
    pub tcp_enabled: bool,
    /// `MNEMOS_INSTANCE_ID`: stable id sent to the wrapper as `X-Engram-Instance`.
    pub instance_id: String,
    /// `MNEMOS_SOCKET`: client-side socket to reach the daemon, overriding host/port.
    pub client_socket: String,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl TransportConfig {
    /// Load transport settings from env; default keeps the current TCP-only listener.
    #[must_use]
    pub fn from_env() -> Self {
        let instance_id = std::env::var("MNEMOS_INSTANCE_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("HOSTNAME")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "engram".to_string());
        let instance_id = if is_valid_instance_id(&instance_id) {
            instance_id
        } else {
            // A bad slug silently breaks wrapper attribution — reject it at load.
            eprintln!(
                "invalid instance id {instance_id:?}: expected [a-z0-9-]{{1,32}}; using \"engram\""
            );
            "engram".to_string()
        };
        Self {
            unix_socket: std::env::var("MNEMOS_UNIX_SOCKET").unwrap_or_default(),
            unix_socket_mode: std::env::var("MNEMOS_UNIX_SOCKET_MODE").unwrap_or_default(),
            unix_socket_group: std::env::var("MNEMOS_UNIX_SOCKET_GROUP").unwrap_or_default(),
            tcp_enabled: parse_bool_env("MNEMOS_TCP_ENABLED", true),
            instance_id,
            client_socket: std::env::var("MNEMOS_SOCKET").unwrap_or_default(),
        }
    }
}

/// Parse an octal mode string like `0660`. `None` on invalid input.
#[must_use]
pub fn parse_octal_mode(raw: &str) -> Option<u32> {
    let t = raw.trim().trim_start_matches("0o");
    u32::from_str_radix(t, 8).ok().filter(|m| *m <= 0o7777)
}

/// Validate an instance id slug (`[a-z0-9-]{1,32}`, no leading/trailing dash).
#[must_use]
pub fn is_valid_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk_cfg() -> StorageConfig {
        StorageConfig {
            url: "http://localhost:6969".to_string(),
            data_root: "./data/helix".to_string(),
            database: "mnemos".to_string(),
            backend: StorageBackend::EmbeddedDisk,
            object_bucket: String::new(),
            object_region: "us-east-1".to_string(),
            object_endpoint: None,
            object_allow_http: false,
        }
    }

    #[test]
    fn backend_defaults_to_disk() {
        assert_eq!(StorageBackend::default(), StorageBackend::EmbeddedDisk);
    }

    #[test]
    fn backend_parses_aliases() {
        assert_eq!(StorageBackend::parse("disk"), StorageBackend::EmbeddedDisk);
        assert_eq!(StorageBackend::parse("embedded"), StorageBackend::EmbeddedDisk);
        assert_eq!(StorageBackend::parse("HTTP"), StorageBackend::Http);
        assert_eq!(StorageBackend::parse("memory"), StorageBackend::EmbeddedMemory);
        assert_eq!(StorageBackend::parse("embedded-memory"), StorageBackend::EmbeddedMemory);
        assert_eq!(StorageBackend::parse("s3"), StorageBackend::ObjectStorage);
        assert_eq!(StorageBackend::parse("object-storage"), StorageBackend::ObjectStorage);
        assert_eq!(StorageBackend::parse("nonsense"), StorageBackend::EmbeddedDisk);
    }

    #[test]
    fn disk_without_root_falls_back_to_memory() {
        let cfg = StorageConfig { data_root: String::new(), ..disk_cfg() };
        assert_eq!(cfg.effective_backend(), StorageBackend::EmbeddedMemory);
    }

    #[test]
    fn object_without_bucket_falls_back_to_disk() {
        let cfg = StorageConfig {
            backend: StorageBackend::ObjectStorage,
            ..disk_cfg()
        };
        assert_eq!(cfg.effective_backend(), StorageBackend::EmbeddedDisk);
    }

    #[test]
    fn object_with_bucket_stays() {
        let cfg = StorageConfig {
            backend: StorageBackend::ObjectStorage,
            object_bucket: "helix-production".to_string(),
            ..disk_cfg()
        };
        assert_eq!(cfg.effective_backend(), StorageBackend::ObjectStorage);
    }

    #[test]
    fn http_never_falls_back() {
        let cfg = StorageConfig { backend: StorageBackend::Http, ..disk_cfg() };
        assert_eq!(cfg.effective_backend(), StorageBackend::Http);
    }

    #[test]
    fn artifacts_defaults() {
        let cfg = ArtifactsConfig::default();
        assert!(cfg.enabled);
        assert!(cfg.dir.is_empty());
        assert_eq!(cfg.max_bytes, 268_435_456);
        assert!(!cfg.allow_external);
        assert!(cfg.roots.is_empty());
        assert!(!cfg.allow_server_path);
        assert_eq!(cfg.inline_text_bytes, 8192);
        assert!(!cfg.expose_local_path);
    }

    #[test]
    fn documents_defaults() {
        let cfg = DocumentsConfig::default();
        assert_eq!(cfg.max_chunks, 4096);
        assert!(!cfg.seq_flat);
    }

    #[test]
    fn decisions_defaults() {
        let cfg = DecisionsConfig::default();
        assert!(cfg.config_path.is_empty());
        assert!(cfg.base_url.is_empty());
        assert!(cfg.model.is_empty());
        assert!(cfg.api_key.is_empty());
        assert_eq!(cfg.timeout_ms, 8000);
        assert_eq!(cfg.max_retries, 2);
        assert_eq!(cfg.circuit_failures, 5);
        assert_eq!(cfg.circuit_reset_ms, 30_000);
        assert!(cfg.cache_path.is_empty());
        assert_eq!(cfg.cache_ttl_secs, 86_400);
        assert_eq!(cfg.cache_max_entries, 200_000);
    }

    #[test]
    fn decisions_default_disabled_without_base_url() {
        let cfg = DecisionsConfig::default();
        assert!(cfg.base_url.is_empty());
        assert!(!cfg.enabled);
    }

    #[test]
    fn transport_defaults() {
        let cfg = TransportConfig::default();
        assert!(cfg.unix_socket.is_empty());
        assert!(cfg.unix_socket_mode.is_empty());
        assert!(cfg.unix_socket_group.is_empty());
        assert!(cfg.tcp_enabled);
        assert!(is_valid_instance_id(&cfg.instance_id));
        assert!(cfg.client_socket.is_empty());
    }

    #[test]
    fn octal_mode_parsing() {
        assert_eq!(parse_octal_mode("0660"), Some(0o660));
        assert_eq!(parse_octal_mode("0o660"), Some(0o660));
        assert_eq!(parse_octal_mode(""), None);
        assert_eq!(parse_octal_mode("abc"), None);
        assert_eq!(parse_octal_mode("9999"), None);
    }

    #[test]
    fn instance_id_validation() {
        assert!(is_valid_instance_id("engram-a1b2"));
        let too_long = "a".repeat(33);
        for bad in ["Engram", "-a", "a-", "a b", "", too_long.as_str()] {
            assert!(!is_valid_instance_id(bad), "accepted bad id {bad:?}");
        }
    }

    #[test]
    fn artifacts_effective_dir() {
        let storage = disk_cfg();
        let default_dir = ArtifactsConfig {
            dir: String::new(),
            ..ArtifactsConfig::default()
        };
        assert_eq!(
            default_dir.effective_dir(&storage),
            std::path::PathBuf::from("./data/helix/artifacts")
        );
        let explicit_dir = ArtifactsConfig {
            dir: "custom/artifacts".to_string(),
            ..ArtifactsConfig::default()
        };
        assert_eq!(
            explicit_dir.effective_dir(&storage),
            std::path::PathBuf::from("custom/artifacts")
        );
    }
}
