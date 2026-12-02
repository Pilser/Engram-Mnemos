//! Read-only artifact lookup for the HTTP byte route.
//!
//! Shares the graph query and CAS path rules with [`ArtifactRegistry`] but
//! needs no embedder: a byte source only reads metadata and resolves a path.

use crate::{
    cas::Cas,
    queries::{get_artifact, list_engrams_for_artifact},
    rows::{artifact_from_row, first_row, parse_ids},
    storage_error, to_i64,
};
use mnemos_core::{ArtifactsConfig, MnemosError, Result};
use mnemos_storage::Storage;
use std::path::PathBuf;

/// The `Artifact` fields a download needs. Description and embedding are
/// deliberately dropped — they are never sent over the binary route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDownload {
    pub artifact_id: u64,
    pub sha256: String,
    pub storage: String,
    pub locator: String,
    pub size_bytes: i64,
    pub mime: String,
    pub kind: String,
    pub title: String,
}

/// Read-only resolver for artifact metadata and local byte paths.
///
/// Cloned cheaply (the storage handle is itself a clone) so both the TCP and
/// Unix listeners in the daemon can hold one.
#[derive(Clone)]
pub struct ArtifactDownloads {
    storage: Storage,
    cas: Cas,
    config: ArtifactsConfig,
}

impl ArtifactDownloads {
    /// Wrap a storage handle, CAS root, and artifact policy.
    #[must_use]
    pub fn new(storage: Storage, cas: Cas, config: ArtifactsConfig) -> Self {
        Self {
            storage,
            cas,
            config,
        }
    }

    /// The CAS root this resolver reads bytes from.
    #[must_use]
    pub fn cas(&self) -> &Cas {
        &self.cas
    }

    /// The artifact policy used for `storage=file` allow-list checks.
    #[must_use]
    pub fn config(&self) -> &ArtifactsConfig {
        &self.config
    }

    /// Read one artifact by node id. `None` means the id is unknown.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] on id overflow, query failure, or a malformed row.
    pub async fn lookup(&self, id: u64) -> Result<Option<ArtifactDownload>> {
        let request = get_artifact(to_i64(id)?).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let Some(row) = first_row(&response, "artifact") else {
            return Ok(None);
        };
        let artifact = artifact_from_row(row)?;
        Ok(Some(ArtifactDownload {
            artifact_id: id,
            sha256: artifact.sha256,
            storage: artifact.storage,
            locator: artifact.locator,
            size_bytes: artifact.size_bytes,
            mime: artifact.mime,
            kind: artifact.kind,
            title: artifact.title,
        }))
    }

    /// Engram ids with an `AttachedTo` edge to this artifact, from the graph.
    ///
    /// A real traversal, never inferred from titles or descriptions. An
    /// artifact with no edges yields an empty list.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] on id overflow or query failure.
    pub async fn attached_to(&self, id: u64) -> Result<Vec<u64>> {
        let request = list_engrams_for_artifact(to_i64(id)?).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        Ok(parse_ids(&response, "engrams"))
    }
}

/// Resolve the local byte path for one artifact.
///
/// - `cas` → `root/ab/cd/<sha>` built only from a hex-validated digest.
/// - `file` → canonical locator only when external files are enabled and the
///   path sits under an allow-list root; otherwise `Err` (the caller answers 403).
/// - `url` / unknown storage → `None` (the caller answers 410 Gone).
///
/// Kept as a free function so the mapping is testable against a tempdir CAS
/// without opening a database.
///
/// # Errors
///
/// Returns [`MnemosError::Config`] when a `storage=file` path is not allowed.
pub fn resolve_byte_path(
    cas: &Cas,
    config: &ArtifactsConfig,
    meta: &ArtifactDownload,
) -> Result<Option<PathBuf>> {
    match meta.storage.as_str() {
        "cas" => Ok(cas.path_for(&meta.sha256)),
        "file" => {
            if !config.allow_external {
                return Err(MnemosError::Config(
                    "storage=file requires MNEMOS_ARTIFACTS_ALLOW_EXTERNAL=1".to_string(),
                ));
            }
            let path = PathBuf::from(&meta.locator);
            let canonical = path.canonicalize().map_err(|error| {
                MnemosError::Config(format!("cannot canonicalize artifact path: {error}"))
            })?;
            let allowed = config.roots.iter().any(|root| {
                PathBuf::from(root)
                    .canonicalize()
                    .is_ok_and(|root| canonical.starts_with(root))
            });
            if !allowed {
                return Err(MnemosError::Config(
                    "artifact path is outside MNEMOS_ARTIFACTS_ROOTS".to_string(),
                ));
            }
            Ok(Some(canonical))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ArtifactsConfig {
        ArtifactsConfig {
            enabled: true,
            dir: String::new(),
            max_bytes: 4096,
            allow_external: false,
            roots: Vec::new(),
            allow_server_path: false,
            inline_text_bytes: 8192,
            expose_local_path: false,
        }
    }

    fn meta(storage: &str, sha256: &str, locator: &str) -> ArtifactDownload {
        ArtifactDownload {
            artifact_id: 7,
            sha256: sha256.to_string(),
            storage: storage.to_string(),
            locator: locator.to_string(),
            size_bytes: 5,
            mime: "text/plain".to_string(),
            kind: "document".to_string(),
            title: "note.txt".to_string(),
        }
    }

    #[test]
    fn cas_path_uses_the_sha_and_refuses_a_bad_digest() {
        let cas = Cas::new("/tmp/mnemos-artifacts-source-test");
        let sha = "a".repeat(64);
        let found = resolve_byte_path(&cas, &config(), &meta("cas", &sha, "ignored"))
            .expect("cas lookup")
            .expect("sha resolves to a path");
        assert_eq!(found, cas.path_for(&sha).expect("valid sha"));
        assert!(resolve_byte_path(
            &cas,
            &config(),
            &meta("cas", "../escape", "ignored")
        )
        .expect("bad digest is not an error")
        .is_none());
    }

    #[test]
    fn url_has_no_local_path_and_file_needs_opt_in() {
        let cas = Cas::new("/tmp/mnemos-artifacts-source-test");
        assert!(resolve_byte_path(
            &cas,
            &config(),
            &meta("url", "", "https://example.test/x")
        )
        .expect("url lookup")
        .is_none());
        let err = match resolve_byte_path(
            &cas,
            &config(),
            &meta("file", "", "/tmp/x.txt"),
        ) {
            Ok(_) => panic!("external file must be refused without opt-in"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("ALLOW_EXTERNAL"));
    }
}
