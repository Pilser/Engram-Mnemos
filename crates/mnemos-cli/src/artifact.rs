//! Artifact attach/find surface: thin wrappers over `ArtifactRegistry`.
//!
//! No business logic lives here. `attach` registers bytes or a link through
//! the registry's CAS-first write path; `find` forwards one already-built
//! query. In particular, `find` never embeds: it passes the caller's
//! embedding through unchanged, and a missing embedding means text-only
//! search (a locally hashed stand-in is not in the stored vector space).

use std::path::PathBuf;

use mnemos_artifacts::{FindHit, FindQuery, RegisterOutcome, RegisterRequest};
use mnemos_core::{MnemosError, Result};

/// Inputs to one artifact registration.
///
/// Mirrors `mnemos_artifacts::RegisterRequest` as a serde-friendly value so
/// HTTP, MCP, and the shell CLI can all hand the same struct to [`Cli::attach`].
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AttachRequest {
    pub path: Option<PathBuf>,
    pub bytes: Option<Vec<u8>>,
    /// Bytes already committed to the CAS by a streaming upload. Carried so the
    /// registry registers metadata without copying the file a second time.
    ///
    /// Not part of the serde wire format: this is an in-process handoff, and
    /// callers over HTTP/MCP always send `bytes` or `path` instead.
    #[serde(skip)]
    pub staged: Option<mnemos_artifacts::StoredFile>,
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

impl From<AttachRequest> for RegisterRequest {
    fn from(req: AttachRequest) -> Self {
        Self {
            path: req.path,
            bytes: req.bytes,
            staged: req.staged,
            link_url: req.link_url,
            link_path: req.link_path,
            title: req.title,
            description: req.description,
            tags: req.tags,
            kind: req.kind,
            domain: req.domain,
            attach_to: req.attach_to,
            supersedes: req.supersedes,
            caption: req.caption,
        }
    }
}

/// Id assigned by the graph and whether an existing node was reused.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AttachOutcome {
    pub artifact_id: u64,
    pub deduped: bool,
}

impl From<RegisterOutcome> for AttachOutcome {
    fn from(outcome: RegisterOutcome) -> Self {
        Self {
            artifact_id: outcome.artifact_id,
            deduped: outcome.deduped,
        }
    }
}

/// Discovery inputs. `sha256` short-circuits every other signal.
///
/// `embedding` is supplied by the caller and forwarded unchanged; when it is
/// `None` the vector leg is skipped and search is text-only.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FindOptions {
    pub query: Option<String>,
    pub sha256: Option<String>,
    pub limit: usize,
    pub domains: Vec<String>,
    pub cross_domain: bool,
    pub kind: Option<String>,
    pub tags: Vec<String>,
    pub embedding: Option<Vec<f32>>,
}

impl From<FindOptions> for FindQuery {
    fn from(options: FindOptions) -> Self {
        Self {
            query: options.query,
            sha256: options.sha256,
            limit: options.limit,
            domains: options.domains,
            cross_domain: options.cross_domain,
            kind: options.kind,
            tags: options.tags,
            embedding: options.embedding,
        }
    }
}

/// Error returned when a surface calls `attach`/`find` before the binary has
/// supplied a registry. An empty list would silently mean "nothing found",
/// which is a lie about an unconfigured process.
fn registry_not_configured() -> MnemosError {
    MnemosError::Storage("artifact registry is not configured in this process".to_string())
}

impl crate::Cli {
    /// `engram attach <path> --describe "..." ...`
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when no registry was configured, and
    /// propagates CAS, source-validation, embedding, or graph errors from
    /// [`ArtifactRegistry::register`].
    pub async fn attach(&self, req: AttachRequest) -> Result<AttachOutcome> {
        let registry = self.artifacts.as_ref().ok_or_else(registry_not_configured)?;
        registry.register(req.into()).await.map(AttachOutcome::from)
    }

    /// `engram find "<query>" [--sha <sha256>] [--limit N] ...`
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when no registry was configured, and
    /// propagates query failures from [`ArtifactRegistry::find`]. No provider
    /// is consulted on this path.
    pub async fn find_artifacts(&self, q: FindOptions) -> Result<Vec<FindHit>> {
        let registry = self.artifacts.as_ref().ok_or_else(registry_not_configured)?;
        registry.find(&q.into()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Cli;
    use async_trait::async_trait;
    use mnemos_consolidation::ConsolidationPipeline;
    use mnemos_core::{ConsolidationConfig, ExtractedConcept, StimulationConfig};
    use mnemos_edge_weights::EdgeWeights;
    use mnemos_embedding_trait::EmbeddingProvider;
    use mnemos_ingestion::IngestionPipeline;
    use mnemos_ml_trait::{ConceptExtractor, EmotionalTagger, ImportanceScorer};
    use mnemos_retrieval::RetrievalPipeline;
    use mnemos_storage::Storage;
    use mnemos_stimulation::StimulationEngine;

    struct MockTagger;
    struct MockScorer;
    struct MockExtractor;
    struct MockEmbedder;

    #[async_trait]
    impl EmotionalTagger for MockTagger {
        async fn tag(&self, _text: &str) -> Result<f64> {
            Ok(0.25)
        }
    }

    #[async_trait]
    impl ImportanceScorer for MockScorer {
        async fn score(&self, _text: &str) -> Result<f64> {
            Ok(0.8)
        }
    }

    #[async_trait]
    impl ConceptExtractor for MockExtractor {
        async fn extract(&self, _text: &str) -> Result<Vec<ExtractedConcept>> {
            Ok(vec![])
        }
    }

    #[async_trait]
    impl EmbeddingProvider for MockEmbedder {
        async fn embed(&self, _text: &str) -> Result<Vec<f32>> {
            Ok(vec![0.1; 8])
        }
    }

    /// A facade with no registry, like every pre-existing caller of `Cli::new`.
    fn unconfigured_cli() -> Cli {
        let storage = Storage::new("http://localhost:6969", "mnemos").expect("storage builds");
        let ingestion = IngestionPipeline::new(
            Box::new(MockTagger),
            Box::new(MockScorer),
            Box::new(MockExtractor),
            Box::new(MockEmbedder),
            storage.clone(),
        );
        let retrieval = RetrievalPipeline::new(
            storage.clone(),
            StimulationEngine::new(StimulationConfig::default(), EdgeWeights::defaults()),
            EdgeWeights::defaults(),
            Box::new(MockEmbedder),
        );
        let consolidation =
            ConsolidationPipeline::new(storage.clone(), ConsolidationConfig::default());
        Cli::new(ingestion, retrieval, consolidation, storage)
    }

    #[tokio::test]
    async fn attach_without_registry_names_the_reason() {
        let cli = unconfigured_cli();
        let result = match cli.attach(AttachRequest::default()).await {
            Ok(_) => panic!("attach must refuse an unconfigured registry"),
            Err(error) => error,
        };
        match result {
            MnemosError::Storage(message) => {
                assert!(
                    message.contains("artifact registry is not configured in this process"),
                    "unexpected error: {message}"
                );
            }
            other => panic!("expected a storage error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn find_without_a_provider_still_refuses_instead_of_embedding() {
        let cli = unconfigured_cli();
        let options = FindOptions {
            query: Some("spec".to_string()),
            embedding: Some(vec![0.5, 0.25]),
            ..FindOptions::default()
        };
        let result = match cli.find_artifacts(options).await {
            Ok(_) => panic!("find must refuse an unconfigured registry"),
            Err(error) => error,
        };
        assert!(
            result.to_string().contains("artifact registry is not configured"),
            "unexpected error: {result}"
        );
    }

    #[test]
    fn find_options_forward_the_callers_embedding_unchanged() {
        let embedding = vec![0.25_f32, -1.5, 3.75];
        let options = FindOptions {
            query: Some("rust ownership".to_string()),
            limit: 7,
            domains: vec!["medicine".to_string()],
            tags: vec!["spec".to_string()],
            cross_domain: true,
            embedding: Some(embedding.clone()),
            ..FindOptions::default()
        };
        let query = FindQuery::from(options);
        assert_eq!(query.embedding, Some(embedding));
        assert_eq!(query.query.as_deref(), Some("rust ownership"));
        assert_eq!(query.limit, 7);
        assert_eq!(query.domains, vec!["medicine".to_string()]);
        assert_eq!(query.tags, vec!["spec".to_string()]);
        assert!(query.cross_domain);
    }

    #[test]
    fn find_options_without_embedding_stay_text_only() {
        let options = FindOptions {
            query: Some("spec".to_string()),
            ..FindOptions::default()
        };
        let query = FindQuery::from(options);
        assert!(query.embedding.is_none());
    }

    #[test]
    fn attach_request_maps_every_field_into_register_request() {
        let request = AttachRequest {
            path: Some(PathBuf::from("/tmp/spec.pdf")),
            title: "Spec".to_string(),
            description: "Design doc".to_string(),
            tags: vec!["design".to_string()],
            kind: "document".to_string(),
            domain: "shared".to_string(),
            attach_to: vec![3, 4],
            supersedes: Some(2),
            caption: "Figure 1".to_string(),
            ..AttachRequest::default()
        };
        let mapped = RegisterRequest::from(request);
        assert_eq!(mapped.path, Some(PathBuf::from("/tmp/spec.pdf")));
        assert_eq!(mapped.title, "Spec");
        assert_eq!(mapped.description, "Design doc");
        assert_eq!(mapped.tags, vec!["design".to_string()]);
        assert_eq!(mapped.kind, "document");
        assert_eq!(mapped.domain, "shared");
        assert_eq!(mapped.attach_to, vec![3, 4]);
        assert_eq!(mapped.supersedes, Some(2));
        assert_eq!(mapped.caption, "Figure 1");
        // A normal attach has no pre-committed CAS file.
        assert!(mapped.staged.is_none());
    }

    /// The streamed-upload handoff survives the `AttachRequest` →
    /// `RegisterRequest` conversion, so the registry never re-copies bytes.
    #[test]
    fn staged_bytes_survive_the_mapping() {
        let staged = mnemos_artifacts::StoredFile {
            sha256: "a".repeat(64),
            size_bytes: 3,
            existed: false,
        };
        let request = AttachRequest {
            staged: Some(staged.clone()),
            description: "streamed".to_string(),
            ..AttachRequest::default()
        };
        let mapped = RegisterRequest::from(request);
        assert_eq!(mapped.staged, Some(staged));
        assert!(mapped.path.is_none());
        assert!(mapped.bytes.is_none());
    }
}
