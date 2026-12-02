use crate::cas::Cas;
use crate::mime::{
    extension_of, extension_of_path, kind_for_extension, mime_for_extension, sanitize_filename,
};
use crate::queries::*;
use crate::rows::{artifact_from_row, count_value, first_row, json_id, parse_node_id};
use crate::size_limit::check_artifact_size;
use crate::{storage_error, to_i64};
use chrono::Utc;
use mnemos_core::{Artifact, ArtifactsConfig, MnemosError, Result};
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_storage::Storage;
use std::path::{Path, PathBuf};

/// `Artifact.document_id` is optional; `Option<u64>` is not a `#[query]` param
/// type, so absent is carried as `-1` on the wire and mapped back on read.
const DOCUMENT_ID_ABSENT: i64 = -1;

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
// Registration
// ---------------------------------------------------------------------------

/// Inputs to one artifact registration. Exactly one of `path`, `bytes`,
/// `staged`, `link_url`, `link_path` should be set.
pub struct RegisterRequest {
    pub path: Option<PathBuf>,
    pub bytes: Option<Vec<u8>>,
    /// Bytes already streamed into the CAS by a caller (`POST /artifact`).
    ///
    /// The CAS write happened incrementally, so registration must NOT copy the
    /// file a second time: [`ArtifactRegistry::register`] finds the existing
    /// CAS file by digest and registers metadata only.
    pub staged: Option<crate::cas::StoredFile>,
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

    /// Shared storage handle for read-only discovery queries (`find`, recall
    /// payloads). Kept crate-private so write paths stay in this module.
    #[must_use]
    pub(crate) fn storage(&self) -> &Storage {
        &self.storage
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
            Ok(result) => {
                mnemos_telemetry::global().record(
                    "mnemos-artifacts",
                    "register",
                    true,
                    &format!(
                        "artifact_id={} deduped={}",
                        result.artifact_id, result.deduped
                    ),
                );
                mnemos_telemetry::global().incr("artifacts.register", 1);
            }
            Err(error) => {
                mnemos_telemetry::global().record(
                    "mnemos-artifacts",
                    "register",
                    false,
                    &error.to_string(),
                );
                mnemos_telemetry::global().incr("artifacts.register.error", 1);
            }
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
            // `store_from_path_limited` stats and refuses before copying.
            let stored = self
                .cas
                .store_from_path_limited(path, self.config.max_bytes)
                .await?;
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
            let size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
            check_artifact_size(size, self.config.max_bytes)?;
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
        if let Some(staged) = &req.staged {
            // The bytes are already durable in the CAS; a streamed upload must
            // not be re-copied on the way to a node.
            check_artifact_size(staged.size_bytes, self.config.max_bytes)?;
            let locator = format!("cas://{}", staged.sha256);
            return Ok(Resolved {
                sha256: staged.sha256.clone(),
                storage: "cas".to_string(),
                locator,
                size_bytes: staged.size_bytes,
                mime: mime_for_extension(&req.kind).to_string(),
                kind: if req.kind.is_empty() {
                    "other".to_string()
                } else {
                    req.kind.clone()
                },
                source_uri: "stream".to_string(),
                by_sha: true,
            });
        }
        Err(MnemosError::Config(
            "artifact register needs path, bytes, staged, link_url or link_path".to_string(),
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
