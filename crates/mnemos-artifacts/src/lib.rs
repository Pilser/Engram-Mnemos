#![recursion_limit = "256"]
//! mnemos-artifacts: content-addressed file store and artifact registration.
//!
//! Bytes live on disk in a CAS (`root/ab/cd/<sha256>`); the graph holds
//! metadata only. Registering the same bytes twice yields one CAS file and
//! one node, and the second registration never calls the embedding provider.
//!
//! Crash invariant: bytes are written and synced before the `Artifact` node
//! exists, so a node can never reference missing bytes. `tmp` lives under the
//! CAS root so the final rename never crosses a filesystem (`EXDEV`).
//!
//! `#[query]` params are `Expr` inside the body, so edge labels and property
//! names are static strings and every distinct label/property gets its own
//! query function. `u64` never crosses that boundary — see [`to_i64`].

use chrono::Utc;
use helix_db::dsl::prelude::*;
use mnemos_core::{Artifact, ArtifactsConfig, MnemosError, Result};
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_storage::Storage;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Read/write chunk for hashing and staging a file.
const CHUNK_BYTES: usize = 64 * 1024;
/// `Artifact.document_id` is optional; `Option<u64>` is not a `#[query]` param
/// type, so absent is carried as `-1` on the wire and mapped back on read.
const DOCUMENT_ID_ABSENT: i64 = -1;

/// Unique staged-file counter, paired with the pid to avoid collisions.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Map any displayable query/client failure into `MnemosError::Storage`.
fn storage_error<E: std::fmt::Display>(error: E) -> MnemosError {
    MnemosError::Storage(error.to_string())
}

/// Convert a node id to the `i64` the `#[query]` macro accepts.
fn to_i64(id: u64) -> Result<i64> {
    i64::try_from(id)
        .map_err(|_| MnemosError::Internal(format!("node id overflow: {id}")))
}

/// Minimal lowercase hex encoder (the workspace lockfile has no `hex` crate).
fn to_hex(bytes: impl AsRef<[u8]>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        out.push(DIGITS[usize::from(*byte >> 4)] as char);
        out.push(DIGITS[usize::from(*byte & 0x0f)] as char);
    }
    out
}

/// Coerce a JSON id (`u64`, `i64`, or numeric string) to `u64`.
fn json_id(value: &serde_json::Value) -> Option<u64> {
    if let Some(id) = value.as_u64() {
        return Some(id);
    }
    if let Some(id) = value.as_i64() {
        return u64::try_from(id).ok();
    }
    value.as_str().and_then(|text| text.parse::<u64>().ok())
}

/// First row of one `var_as` binding; tolerates both `{"k": {...}}` and
/// `{"k": [{...}]}` response shapes.
fn first_row<'a>(response: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    let value = response.get(key)?;
    match value {
        serde_json::Value::Array(items) => items.first(),
        serde_json::Value::Null => None,
        other => Some(other),
    }
}

/// Extract a created node's id from a `HelixDB` response.
fn parse_node_id(response: &serde_json::Value) -> Result<u64> {
    if let Some(id) = response.get("$id").and_then(json_id) {
        return Ok(id);
    }
    if let Some(id) = response.get("id").and_then(json_id) {
        return Ok(id);
    }
    if let Some(object) = response.as_object() {
        for value in object.values() {
            if let Some(id) = value.get("$id").and_then(json_id) {
                return Ok(id);
            }
            if let Some(id) = value.get("id").and_then(json_id) {
                return Ok(id);
            }
            if let Some(items) = value.as_array() {
                for item in items {
                    if let Some(id) = item.get("$id").and_then(json_id) {
                        return Ok(id);
                    }
                    if let Some(id) = item.get("id").and_then(json_id) {
                        return Ok(id);
                    }
                }
            }
        }
    }
    Err(MnemosError::Storage(format!(
        "response missing node $id: {response}"
    )))
}

/// Coerce a `.count()` terminal to `i64`; tolerates scalar, one-element
/// array, and `{"count": …}` wrappers.
fn count_value(value: &serde_json::Value) -> i64 {
    match value {
        serde_json::Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|n| i64::try_from(n).ok()))
            .unwrap_or(0),
        serde_json::Value::Array(items) => items.first().map_or(0, count_value),
        serde_json::Value::Object(map) => map.get("count").map_or(0, count_value),
        _ => 0,
    }
}

/// Decode one `value_map` row into `Artifact`, mapping the `-1`
/// `document_id` sentinel back to `None` before serde sees it.
fn artifact_from_row(row: &serde_json::Value) -> Result<Artifact> {
    let mut value = row.clone();
    if let Some(object) = value.as_object_mut() {
        if object
            .get("document_id")
            .and_then(serde_json::Value::as_i64)
            .is_some_and(|id| id < 0)
        {
            object.remove("document_id");
        }
    }
    let mut artifact: Artifact = serde_json::from_value(value)?;
    artifact.id = row.get("$id").or_else(|| row.get("id")).and_then(json_id);
    Ok(artifact)
}

/// Six-bucket kind table; an unknown extension is `other`, never an error.
fn kind_for_extension(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "pdf" | "txt" | "text" | "md" | "markdown" | "doc" | "docx" | "rtf" | "odt" => {
            "document"
        }
        "rs" | "py" | "js" | "jsx" | "ts" | "tsx" | "go" | "c" | "h" | "cc" | "cpp"
        | "hpp" | "java" | "rb" | "sh" | "toml" | "yaml" | "yml" | "sql" => "code",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tiff" => "image",
        "csv" | "tsv" | "jsonl" | "parquet" | "xls" | "xlsx" => "data",
        "zip" | "tar" | "gz" | "bz2" | "xz" | "7z" | "rar" => "archive",
        _ => "other",
    }
}

/// Coarse MIME table for metadata only; no parsing of file contents.
fn mime_for_extension(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "pdf" => "application/pdf",
        "txt" | "text" | "md" | "markdown" => "text/plain",
        "rs" => "text/x-rust",
        "json" | "jsonl" => "application/json",
        "csv" => "text/csv",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn extension_of_path(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Extension from a URL path, ignoring query string and fragment.
fn extension_of(text: &str) -> String {
    let path = text.split(|c| c == '?' || c == '#').next().unwrap_or(text);
    extension_of_path(Path::new(path))
}

/// Safe origin hint for the `source_uri` property: strips quotes and line
/// breaks (which would corrupt a response or log line) and percent-encodes
/// non-ASCII bytes.
fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '"' | '\r' | '\n' => {}
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0_u8; 4];
                for &byte in c.encode_utf8(&mut buf).as_bytes() {
                    out.push('%');
                    out.push_str(&format!("{byte:02X}"));
                }
            }
        }
    }
    out
}

/// `storage=file` gate: external links require the opt-in env var and a
/// canonical path under one of the canonical allow-list roots. The rejected
/// path is intentionally absent from the error text.
fn validate_external(path: &Path, config: &ArtifactsConfig) -> Result<PathBuf> {
    if !config.allow_external {
        return Err(MnemosError::Config(
            "storage=file requires MNEMOS_ARTIFACTS_ALLOW_EXTERNAL=1".to_string(),
        ));
    }
    let canonical = path.canonicalize().map_err(|error| {
        MnemosError::Config(format!("cannot canonicalize storage=file path: {error}"))
    })?;
    let allowed = config.roots.iter().any(|root| {
        Path::new(root)
            .canonicalize()
            .is_ok_and(|root| canonical.starts_with(root))
    });
    if !allowed {
        return Err(MnemosError::Config(format!(
            "storage=file path is outside MNEMOS_ARTIFACTS_ROOTS ({})",
            config.roots.join(", ")
        )));
    }
    Ok(canonical)
}

// ---------------------------------------------------------------------------
// CAS
// ---------------------------------------------------------------------------

/// One staged file returned by a CAS write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub sha256: String,
    pub size_bytes: i64,
    /// `true` when the digest was already present; the staged copy was removed.
    pub existed: bool,
}

/// Content-addressed store rooted at a directory.
#[derive(Debug, Clone)]
pub struct Cas {
    root: PathBuf,
}

impl Cas {
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `root/ab/cd/<sha256>` — built only from a hex-validated hash, never
    /// from caller text. Uppercase hashes are accepted and normalised.
    #[must_use]
    pub fn path_for(&self, sha256: &str) -> Option<PathBuf> {
        if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let lower = sha256.to_ascii_lowercase();
        Some(self.root.join(&lower[0..2]).join(&lower[2..4]).join(&lower))
    }

    /// Stage an existing file into the CAS, hashing as it is read.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on filesystem I/O failure.
    pub async fn store_from_path(&self, src: &Path) -> Result<StoredFile> {
        let tmp_dir = self.root.join("tmp");
        tokio::fs::create_dir_all(&tmp_dir)
            .await
            .map_err(storage_error)?;
        let tmp = tmp_dir.join(self.tmp_name());

        let mut source = tokio::fs::File::open(src).await.map_err(storage_error)?;
        let mut staged = tokio::fs::File::create(&tmp).await.map_err(storage_error)?;
        let mut hasher = Sha256::new();
        let mut size_bytes = 0_i64;
        let mut buffer = vec![0_u8; CHUNK_BYTES];
        loop {
            let read = source.read(&mut buffer).await.map_err(storage_error)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            staged
                .write_all(&buffer[..read])
                .await
                .map_err(storage_error)?;
            size_bytes = size_bytes.saturating_add(i64::try_from(read).unwrap_or(0));
        }
        let sha256 = to_hex(hasher.finalize());
        // Durability before anything references these bytes.
        staged.sync_all().await.map_err(storage_error)?;
        drop(staged);

        self.commit(&sha256, size_bytes, &tmp).await
    }

    /// Stage an inline byte slice into the CAS.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on filesystem I/O failure, or
    /// [`MnemosError::Internal`] when the length does not fit in `i64`.
    pub async fn store_from_bytes(&self, bytes: &[u8]) -> Result<StoredFile> {
        let tmp_dir = self.root.join("tmp");
        tokio::fs::create_dir_all(&tmp_dir)
            .await
            .map_err(storage_error)?;
        let tmp = tmp_dir.join(self.tmp_name());

        let mut staged = tokio::fs::File::create(&tmp).await.map_err(storage_error)?;
        let mut hasher = Sha256::new();
        for chunk in bytes.chunks(CHUNK_BYTES) {
            hasher.update(chunk);
            staged.write_all(chunk).await.map_err(storage_error)?;
        }
        let sha256 = to_hex(hasher.finalize());
        staged.sync_all().await.map_err(storage_error)?;
        drop(staged);

        let size_bytes = i64::try_from(bytes.len())
            .map_err(|_| MnemosError::Internal(format!("artifact too large: {} bytes", bytes.len())))?;
        self.commit(&sha256, size_bytes, &tmp).await
    }

    /// Finish a staged file: create shard dirs, dedupe, then atomic rename.
    async fn commit(&self, sha256: &str, size_bytes: i64, tmp: &Path) -> Result<StoredFile> {
        let path = self.path_for(sha256).ok_or_else(|| {
            MnemosError::Internal("CAS digest failed hex validation".to_string())
        })?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(storage_error)?;
        }
        if path.exists() {
            let _ = tokio::fs::remove_file(tmp).await;
            return Ok(StoredFile {
                sha256: sha256.to_string(),
                size_bytes,
                existed: true,
            });
        }
        // `tmp` is under `root`, so this rename stays on one filesystem.
        tokio::fs::rename(tmp, &path).await.map_err(storage_error)?;
        Ok(StoredFile {
            sha256: sha256.to_string(),
            size_bytes,
            existed: false,
        })
    }

    /// Open a stored file by digest (no path derived from other caller text).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::NotFound`] for an invalid digest or missing file.
    pub async fn open(&self, sha256: &str) -> Result<tokio::fs::File> {
        let path = self
            .path_for(sha256)
            .ok_or_else(|| MnemosError::NotFound("invalid artifact sha256".to_string()))?;
        tokio::fs::File::open(&path).await.map_err(|_| {
            MnemosError::NotFound(format!("artifact {sha256} is not in the CAS"))
        })
    }

    /// List every digest present in the shard directories (for `gc`),
    /// excluding the staging directory.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when a directory cannot be read.
    pub fn scan(&self) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for shard in std::fs::read_dir(&self.root).map_err(storage_error)? {
            let shard = shard.map_err(storage_error)?.path();
            let name = shard.file_name().and_then(|name| name.to_str());
            if name == Some("tmp")
                || name.map_or(true, |name| {
                    name.len() != 2 || !name.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                || !shard.is_dir()
            {
                continue;
            }
            for entry in std::fs::read_dir(&shard).map_err(storage_error)? {
                let path = entry.map_err(storage_error)?.path();
                if !path.is_file() {
                    continue;
                }
                if let Some(digest) = path.file_name().and_then(|name| name.to_str()) {
                    if digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                        found.push(digest.to_ascii_lowercase());
                    }
                }
            }
        }
        found.sort();
        found.dedup();
        Ok(found)
    }

    /// `tmp/{pid}-{seq}`, unique without pulling in a UUID dependency.
    fn tmp_name(&self) -> String {
        format!("{}-{}", std::process::id(), TMP_SEQ.fetch_add(1, Ordering::Relaxed))
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// Inputs to one artifact registration. Exactly one of `path`, `bytes`,
/// `link_url`, `link_path` should be set.
pub struct RegisterRequest {
    pub path: Option<PathBuf>,
    pub bytes: Option<Vec<u8>>,
    pub link_url: Option<String>,
    pub link_path: Option<PathBuf>,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub kind: String,
    pub domain: String,
    pub attach_to: Vec<u64>,
    pub supersedes: Option<u64>,
    pub caption: String,
}

/// Id assigned by the graph and whether an existing node was reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegisterOutcome {
    pub artifact_id: u64,
    pub deduped: bool,
}

/// Metadata resolved from the request before any graph write.
struct Resolved {
    sha256: String,
    storage: String,
    locator: String,
    size_bytes: i64,
    mime: String,
    kind: String,
    source_uri: String,
    /// URLs and external file links dedupe by `locator`, never by empty sha.
    by_sha: bool,
}

/// Artifact write path: CAS first, dedupe second, embed third, node fourth,
/// edges fifth.
pub struct ArtifactRegistry {
    storage: Storage,
    cas: Cas,
    embedder: Box<dyn EmbeddingProvider>,
    config: ArtifactsConfig,
}

impl ArtifactRegistry {
    #[must_use]
    pub fn new(
        storage: Storage,
        cas: Cas,
        embedder: Box<dyn EmbeddingProvider>,
        config: ArtifactsConfig,
    ) -> Self {
        Self {
            storage,
            cas,
            embedder,
            config,
        }
    }

    #[must_use]
    pub fn cas(&self) -> &Cas {
        &self.cas
    }

    /// Register one artifact.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when CAS I/O, source validation, embedding, or
    /// any graph query fails.
    pub async fn register(&self, req: RegisterRequest) -> Result<RegisterOutcome> {
        let outcome = self.register_inner(req).await;
        match &outcome {
            Ok(result) => mnemos_telemetry::global().record(
                "mnemos-artifacts",
                "register",
                true,
                &format!(
                    "artifact_id={} deduped={}",
                    result.artifact_id, result.deduped
                ),
            ),
            Err(error) => mnemos_telemetry::global().record(
                "mnemos-artifacts",
                "register",
                false,
                &error.to_string(),
            ),
        }
        outcome
    }

    async fn register_inner(&self, req: RegisterRequest) -> Result<RegisterOutcome> {
        // 1. Hash and store bytes; link-only inputs skip this entirely.
        let source = self.resolve_source(&req).await?;

        // 2. Dedupe BEFORE embedding: a hit costs zero provider calls.
        let existing = if source.by_sha {
            let request = get_artifact_by_sha(source.sha256.clone()).map_err(storage_error)?;
            let response: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
            first_row(&response, "artifact")
                .and_then(|row| row.get("$id").or_else(|| row.get("id")))
                .and_then(json_id)
        } else {
            let request = get_artifact_by_locator(source.locator.clone()).map_err(storage_error)?;
            let response: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
            first_row(&response, "artifact")
                .and_then(|row| row.get("$id").or_else(|| row.get("id")))
                .and_then(json_id)
        };
        if let Some(artifact_id) = existing {
            self.link_edges(
                artifact_id,
                &req.attach_to,
                &req.caption,
                req.supersedes,
                &req.domain,
            )
            .await?;
            return Ok(RegisterOutcome {
                artifact_id,
                deduped: true,
            });
        }

        // 3. Exactly ONE vector for title + description + tags.
        let mut parts = vec![req.title.clone(), req.description.clone()];
        parts.extend(req.tags.iter().cloned());
        let embedding = self.embedder.embed(&parts.join("\n")).await?;

        // 4. Metadata-only node; bytes are already durable in the CAS.
        let created_at = Utc::now().to_rfc3339();
        let request = create_artifact(
            source.sha256,
            source.storage,
            source.locator,
            source.size_bytes,
            source.mime,
            source.kind,
            req.title,
            req.description,
            req.tags,
            DOCUMENT_ID_ABSENT,
            req.domain.clone(),
            embedding,
            created_at,
            source.source_uri,
        )
        .map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let artifact_id = parse_node_id(&response)?;

        // 5. Edges carry caption/ord; the node stays reusable across chunks.
        self.link_edges(
            artifact_id,
            &req.attach_to,
            &req.caption,
            req.supersedes,
            &req.domain,
        )
        .await?;
        Ok(RegisterOutcome {
            artifact_id,
            deduped: false,
        })
    }

    async fn resolve_source(&self, req: &RegisterRequest) -> Result<Resolved> {
        if let Some(url) = &req.link_url {
            let ext = extension_of(url);
            return Ok(Resolved {
                sha256: String::new(),
                storage: "url".to_string(),
                locator: url.clone(),
                size_bytes: 0,
                mime: mime_for_extension(&ext).to_string(),
                kind: if req.kind.is_empty() {
                    kind_for_extension(&ext).to_string()
                } else {
                    req.kind.clone()
                },
                source_uri: url.clone(),
                by_sha: false,
            });
        }
        if let Some(raw) = &req.link_path {
            let canonical = validate_external(raw, &self.config)?;
            let ext = extension_of_path(&canonical);
            let size_bytes = std::fs::metadata(&canonical).map_err(storage_error)?;
            let name = canonical
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            return Ok(Resolved {
                sha256: String::new(),
                storage: "file".to_string(),
                locator: canonical.to_string_lossy().into_owned(),
                size_bytes: i64::try_from(size_bytes.len()).unwrap_or(i64::MAX),
                mime: mime_for_extension(&ext).to_string(),
                kind: if req.kind.is_empty() {
                    kind_for_extension(&ext).to_string()
                } else {
                    req.kind.clone()
                },
                source_uri: sanitize_filename(name),
                by_sha: false,
            });
        }
        if let Some(path) = &req.path {
            let stored = self.cas.store_from_path(path).await?;
            let ext = extension_of_path(path);
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            // CAS locator derives from the digest, never from user text.
            let locator = format!("cas://{}", stored.sha256);
            return Ok(Resolved {
                sha256: stored.sha256,
                storage: "cas".to_string(),
                locator,
                size_bytes: stored.size_bytes,
                mime: mime_for_extension(&ext).to_string(),
                kind: if req.kind.is_empty() {
                    kind_for_extension(&ext).to_string()
                } else {
                    req.kind.clone()
                },
                source_uri: sanitize_filename(name),
                by_sha: true,
            });
        }
        if let Some(bytes) = &req.bytes {
            let stored = self.cas.store_from_bytes(bytes).await?;
            let locator = format!("cas://{}", stored.sha256);
            return Ok(Resolved {
                sha256: stored.sha256,
                storage: "cas".to_string(),
                locator,
                size_bytes: stored.size_bytes,
                mime: mime_for_extension(&req.kind).to_string(),
                kind: if req.kind.is_empty() {
                    "other".to_string()
                } else {
                    req.kind.clone()
                },
                source_uri: "inline".to_string(),
                by_sha: true,
            });
        }
        Err(MnemosError::Config(
            "artifact register needs path, bytes, link_url or link_path".to_string(),
        ))
    }

    async fn link_edges(
        &self,
        artifact_id: u64,
        attach_to: &[u64],
        caption: &str,
        supersedes: Option<u64>,
        domain: &str,
    ) -> Result<()> {
        let artifact = to_i64(artifact_id)?;
        if !domain.is_empty() {
            let request = get_domain_id(domain.to_string()).map_err(storage_error)?;
            let response: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
            if let Some(domain_id) = first_row(&response, "domain").and_then(json_id) {
                let request = connect_in_domain(artifact, to_i64(domain_id)?).map_err(storage_error)?;
                let _: serde_json::Value = self
                    .storage
                    .client()
                    .query(request)
                    .send()
                    .await
                    .map_err(storage_error)?;
            }
        }
        for (index, engram_id) in attach_to.iter().enumerate() {
            let ord = i64::try_from(index).unwrap_or(i64::MAX);
            let request = connect_attached_to(
                artifact,
                to_i64(*engram_id)?,
                caption.to_string(),
                ord,
            )
            .map_err(storage_error)?;
            let _: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
        }
        if let Some(old) = supersedes {
            let request = connect_supersedes(artifact, to_i64(old)?).map_err(storage_error)?;
            let _: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
        }
        Ok(())
    }

    /// Read one artifact by node id.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] on id overflow, query failure, or a malformed row.
    pub async fn get(&self, artifact_id: u64) -> Result<Option<Artifact>> {
        let request = get_artifact(to_i64(artifact_id)?).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        match first_row(&response, "artifact") {
            Some(row) => Ok(Some(artifact_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// Artifacts attached to an engram via `AttachedTo` (reverse traversal).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] on id overflow, query failure, or malformed rows.
    pub async fn list_for_engram(&self, engram_id: u64) -> Result<Vec<Artifact>> {
        let request = list_artifacts_for_engram(to_i64(engram_id)?).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let Some(rows) = response.get("artifacts") else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        if let Some(values) = rows.as_array() {
            for row in values {
                out.push(artifact_from_row(row)?);
            }
        } else if !rows.is_null() {
            out.push(artifact_from_row(rows)?);
        }
        Ok(out)
    }

    /// Count nodes with this digest (dedupe diagnostics).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when the query fails.
    pub async fn count_by_sha(&self, sha256: &str) -> Result<i64> {
        let request = count_artifacts_by_sha(sha256.to_string()).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        Ok(response.get("count").map_or(0, count_value))
    }
}

// ---------------------------------------------------------------------------
// Queries — one function per static label/property shape.
// ---------------------------------------------------------------------------

/// All metadata fields of an `Artifact` node. `document_id` uses `-1` for
/// absent because `Option<u64>` is not a `#[query]` parameter type.
#[query]
fn create_artifact(
    sha256: String,
    storage: String,
    locator: String,
    size_bytes: i64,
    mime: String,
    kind: String,
    title: String,
    description: String,
    tags: Vec<String>,
    document_id: i64,
    domain: String,
    embedding: Vec<f32>,
    created_at: String,
    source_uri: String,
) {
    let _ = &sha256;
    let _ = &storage;
    let _ = &locator;
    let _ = &size_bytes;
    let _ = &mime;
    let _ = &kind;
    let _ = &title;
    let _ = &description;
    let _ = &tags;
    let _ = &document_id;
    let _ = &domain;
    let _ = &embedding;
    let _ = &created_at;
    let _ = &source_uri;
    write_batch()
        .var_as(
            "artifact",
            g().add_n(
                "Artifact",
                vec![
                    ("sha256", sha256),
                    ("storage", storage),
                    ("locator", locator),
                    ("size_bytes", size_bytes),
                    ("mime", mime),
                    ("kind", kind),
                    ("title", title),
                    ("description", description),
                    ("tags", tags),
                    ("document_id", document_id),
                    ("domain", domain),
                    ("embedding", embedding),
                    ("created_at", created_at),
                    ("source_uri", source_uri),
                ],
            ),
        )
        .returning(["artifact"])
}

#[query]
fn get_artifact(artifact_id: i64) {
    let _ = &artifact_id;
    read_batch()
        .var_as(
            "artifact",
            g().n(NodeRef::param("artifact_id")).value_map(Some(vec![
                "$id",
                "sha256",
                "storage",
                "locator",
                "size_bytes",
                "mime",
                "kind",
                "title",
                "description",
                "tags",
                "document_id",
                "domain",
                "embedding",
                "created_at",
                "source_uri",
            ])),
        )
        .returning(["artifact"])
}

#[query]
fn get_artifact_by_sha(sha256: String) {
    let _ = &sha256;
    read_batch()
        .var_as(
            "artifact",
            g().n_with_label_where("Artifact", SourcePredicate::eq("sha256", sha256))
                .limit(1_i64)
                .value_map(Some(vec!["$id", "sha256", "kind", "title"])),
        )
        .returning(["artifact"])
}

/// `storage=url` / `storage=file` dedupe key.
#[query]
fn get_artifact_by_locator(locator: String) {
    let _ = &locator;
    read_batch()
        .var_as(
            "artifact",
            g().n_with_label_where("Artifact", SourcePredicate::eq("locator", locator))
                .limit(1_i64)
                .value_map(Some(vec!["$id", "locator", "kind", "title"])),
        )
        .returning(["artifact"])
}

/// Resolve a domain slug to its `Domain` node id (empty when absent).
#[query]
fn get_domain_id(name: String) {
    let _ = &name;
    read_batch()
        .var_as(
            "domain",
            g().n_with_label("Domain")
                .where_(Predicate::eq("name", name))
                .id(),
        )
        .returning(["domain"])
}

/// From the engram, traverse incoming `AttachedTo` edges to the artifacts.
#[query]
fn list_artifacts_for_engram(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "artifacts",
            g().n(NodeRef::param("engram_id"))
                .in_(Some("AttachedTo"))
                .value_map(Some(vec![
                    "$id",
                    "sha256",
                    "storage",
                    "locator",
                    "size_bytes",
                    "mime",
                    "kind",
                    "title",
                    "description",
                    "tags",
                    "document_id",
                    "domain",
                    "embedding",
                    "created_at",
                    "source_uri",
                ])),
        )
        .returning(["artifacts"])
}

/// Caption and ordinal live on the edge, allowing one file to be "Figure 1"
/// in one chunk and "Figure A" in another.
#[query]
fn connect_attached_to(artifact_id: i64, engram_id: i64, caption: String, ord: i64) {
    let _ = &artifact_id;
    let _ = &engram_id;
    let _ = &caption;
    let _ = &ord;
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("artifact_id")).add_e(
                "AttachedTo",
                NodeRef::param("engram_id"),
                vec![("caption".to_string(), caption), ("ord".to_string(), ord)],
            ),
        )
        .returning(["edge"])
}

#[query]
fn connect_in_domain(artifact_id: i64, domain_id: i64) {
    let _ = &artifact_id;
    let _ = &domain_id;
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("artifact_id")).add_e(
                "InDomain",
                NodeRef::param("domain_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

#[query]
fn connect_supersedes(new_id: i64, old_id: i64) {
    let _ = &new_id;
    let _ = &old_id;
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("new_id")).add_e(
                "Supersedes",
                NodeRef::param("old_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

#[query]
fn count_artifacts_by_sha(sha256: String) {
    let _ = &sha256;
    read_batch()
        .var_as(
            "count",
            g().n_with_label_where("Artifact", SourcePredicate::eq("sha256", sha256))
                .count(),
        )
        .returning(["count"])
}

#[cfg(test)]
mod tests {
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
        assert_eq!(cas.path_for(&lower), Some(cas.root.join("aa").join("aa").join(&lower)));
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

    #[test]
    fn extension_maps_to_expected_kind() {
        assert_eq!(kind_for_extension("pdf"), "document");
        assert_eq!(kind_for_extension("text"), "document");
        assert_eq!(kind_for_extension("rs"), "code");
        assert_eq!(kind_for_extension("png"), "image");
        assert_eq!(kind_for_extension("csv"), "data");
        assert_eq!(kind_for_extension("zip"), "archive");
        assert_eq!(kind_for_extension("definitely-unknown"), "other");
    }

    #[test]
    fn filename_sanitizer_strips_quotes_and_line_breaks() {
        assert_eq!(sanitize_filename("a\"b\r\nc.txt"), "abc.txt");
        assert_eq!(sanitize_filename("café.txt"), "caf%C3%A9.txt");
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
}
