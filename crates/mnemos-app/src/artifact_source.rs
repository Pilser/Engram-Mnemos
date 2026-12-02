//! The daemon's real [`ArtifactSource`]: graph metadata plus CAS bytes.
//!
//! `mnemos-mcp-http` owns the trait and the binary response; this module owns
//! the only piece that needs configuration — where bytes live. Keeping the
//! adapter here leaves the HTTP crate dependency-free and gives both listeners
//! (TCP and Unix) the same source.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use mnemos_artifacts::{resolve_byte_path, ArtifactDownload, ArtifactDownloads, Cas};
use mnemos_core::ArtifactsConfig;
use mnemos_mcp_http::{ArtifactLookup, ArtifactSource, DownloadMeta};

/// Adapter from the read-only artifact resolver to the HTTP byte source.
pub(crate) struct DaemonArtifactSource {
    pub(crate) downloads: Arc<ArtifactDownloads>,
}

impl DaemonArtifactSource {
    /// Build a source from a shared read-only resolver.
    #[must_use]
    pub(crate) fn new(downloads: Arc<ArtifactDownloads>) -> Self {
        Self { downloads }
    }
}

impl ArtifactSource for DaemonArtifactSource {
    fn lookup(&self, id: u64) -> Pin<Box<dyn Future<Output = ArtifactLookup> + Send + '_>> {
        let downloads = Arc::clone(&self.downloads);
        Box::pin(async move {
            let row = match downloads.lookup(id).await {
                Ok(row) => row,
                Err(error) => {
                    mnemos_telemetry::global().record(
                        "mnemos-app",
                        "artifact_source.lookup",
                        false,
                        &error.to_string(),
                    );
                    return ArtifactLookup::Missing;
                }
            };
            lookup_from_row(downloads.cas(), downloads.config(), row)
        })
    }

    fn attached_to(&self, id: u64) -> Pin<Box<dyn Future<Output = Vec<u64>> + Send + '_>> {
        let downloads = Arc::clone(&self.downloads);
        Box::pin(async move {
            match downloads.attached_to(id).await {
                Ok(ids) => ids,
                Err(error) => {
                    mnemos_telemetry::global().record(
                        "mnemos-app",
                        "artifact_source.attached_to",
                        false,
                        &error.to_string(),
                    );
                    // A failed lookup is not permission to fabricate edges.
                    Vec::new()
                }
            }
        })
    }

    fn cas(&self) -> Option<&Cas> {
        Some(self.downloads.cas())
    }

    fn artifacts_config(&self) -> Option<&ArtifactsConfig> {
        Some(self.downloads.config())
    }
}

/// Map the resolver's optional row to an HTTP lookup outcome. An absent row
/// is `Missing` (404); all other cases come from [`resolve_lookup`].
pub(crate) fn lookup_from_row(
    cas: &Cas,
    config: &ArtifactsConfig,
    row: Option<ArtifactDownload>,
) -> ArtifactLookup {
    match row {
        Some(meta) => resolve_lookup(cas, config, meta),
        None => ArtifactLookup::Missing,
    }
}

/// Map one metadata row to an HTTP lookup outcome.
///
/// Pure and storage-free so the Found/Gone/Missing distinction is testable
/// with a tempdir CAS. A missing local file is `Gone(sha)` (410), never
/// `Missing` (404): the node exists, its bytes do not.
pub(crate) fn resolve_lookup(
    cas: &Cas,
    config: &ArtifactsConfig,
    meta: ArtifactDownload,
) -> ArtifactLookup {
    let path = match resolve_byte_path(cas, config, &meta) {
        Ok(path) => path,
        Err(_) => return ArtifactLookup::Forbidden,
    };
    if let Some(path) = &path {
        if !path.is_file() {
            return ArtifactLookup::Gone(meta.sha256);
        }
    }
    ArtifactLookup::Found(DownloadMeta {
        artifact_id: meta.artifact_id,
        sha256: meta.sha256,
        storage: meta.storage,
        kind: meta.kind,
        mime: meta.mime,
        title: meta.title,
        size_bytes: meta.size_bytes,
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 64 hex digits: the fixture digest used by the disk tests.
    const SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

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

    fn temp_root(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("mnemos-artifact-source-{}-{label}", std::process::id()))
    }

    fn meta(storage: &str) -> ArtifactDownload {
        ArtifactDownload {
            artifact_id: 42,
            sha256: SHA.to_string(),
            storage: storage.to_string(),
            locator: String::new(),
            size_bytes: 5,
            mime: "text/plain".to_string(),
            kind: "document".to_string(),
            title: "note.txt".to_string(),
        }
    }

    fn store(cas: &Cas, bytes: &[u8]) {
        let path = cas.path_for(SHA).expect("fixture sha is valid hex");
        std::fs::create_dir_all(path.parent().expect("shard dir")).expect("create shard");
        std::fs::write(&path, bytes).expect("write fixture bytes");
    }

    #[test]
    fn disk_source_reports_found_gone_and_missing() {
        let dir = temp_root("disk");
        let _ = std::fs::remove_dir_all(&dir);
        let cas = Cas::new(&dir);
        store(&cas, b"hello");

        // Known sha, bytes present → Found with the graph's mime and size.
        let found = resolve_lookup(&cas, &config(), meta("cas"));
        let found = match found {
            ArtifactLookup::Found(meta) => meta,
            _ => panic!("expected Found for a present CAS file"),
        };
        assert_eq!(found.mime, "text/plain");
        assert_eq!(found.size_bytes, 5);
        assert!(found.path.is_some());

        // Same node, bytes deleted → Gone naming the sha (410, not 404).
        let path = cas.path_for(SHA).expect("valid sha");
        std::fs::remove_file(&path).expect("delete stored bytes");
        let gone = resolve_lookup(&cas, &config(), meta("cas"));
        match gone {
            ArtifactLookup::Gone(sha) => assert_eq!(sha, SHA),
            _ => panic!("expected Gone for a deleted CAS file"),
        }

        // An unknown id has no row → Missing (404), not Gone.
        match lookup_from_row(&cas, &config(), None) {
            ArtifactLookup::Missing => {}
            _ => panic!("expected Missing for an unknown id"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn url_has_no_path_and_file_needs_opt_in() {
        let cas = Cas::new(temp_root("policy"));
        match resolve_lookup(&cas, &config(), meta("url")) {
            ArtifactLookup::Found(meta) => assert!(meta.path.is_none()),
            _ => panic!("expected Found(url) with no local path"),
        }
        match resolve_lookup(&cas, &config(), meta("file")) {
            ArtifactLookup::Forbidden => {}
            _ => panic!("expected Forbidden without external-file opt-in"),
        }
    }
}
