use mnemos_contradiction::ContradictionDetector;
use mnemos_decision_gateway::Gateway;
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_ml_trait::{ConceptExtractor, EmotionalTagger, ImportanceScorer};
use mnemos_storage::Storage;
use std::sync::Arc;

/// Full ingestion pipeline: ML providers plus the storage backend.
///
/// `Storage` is held by value (it is not `Clone`). An optional
/// [`ContradictionDetector`] (see
/// [`Self::with_contradiction_detector`]) scans each linked concept
/// best-effort after ingest.
pub struct IngestionPipeline {
    pub(crate) tagger: Box<dyn EmotionalTagger>,
    pub(crate) scorer: Box<dyn ImportanceScorer>,
    pub(crate) extractor: Box<dyn ConceptExtractor>,
    pub(crate) embedder: Box<dyn EmbeddingProvider>,
    pub(crate) storage: Storage,
    pub(crate) detector: Option<ContradictionDetector>,
    /// Absent means fully degraded ingest: the legacy tagger/scorer/extractor
    /// path runs unchanged. Present means ONE batched gateway call decides
    /// routing, tier, importance, valence, dedupe and concept links.
    pub(crate) gateway: Option<Arc<Gateway>>,
}

impl IngestionPipeline {
    /// Assemble the pipeline from its providers and storage backend.
    ///
    /// No contradiction detector is attached; use
    /// [`Self::with_contradiction_detector`] to add one.
    #[must_use]
    pub fn new(
        tagger: Box<dyn EmotionalTagger>,
        scorer: Box<dyn ImportanceScorer>,
        extractor: Box<dyn ConceptExtractor>,
        embedder: Box<dyn EmbeddingProvider>,
        storage: Storage,
    ) -> Self {
        Self {
            tagger,
            scorer,
            extractor,
            embedder,
            storage,
            detector: None,
            gateway: None,
        }
    }

    /// Attach a decision gateway. Omitting it keeps the legacy provider path
    /// byte-for-byte: no gateway call, no dedupe, no changed fields.
    #[must_use]
    pub fn with_gateway(mut self, gateway: Arc<Gateway>) -> Self {
        self.gateway = Some(gateway);
        self
    }

    /// Attach a contradiction detector; its per-concept scan runs
    /// best-effort after linking (failures are recorded via telemetry and
    /// never fail ingest).
    #[must_use]
    pub fn with_contradiction_detector(mut self, detector: ContradictionDetector) -> Self {
        self.detector = Some(detector);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The detector builder takes a detector by value and returns the pipeline.
    #[test]
    fn detector_builder_signature() {
        fn _builder(
            pipeline: IngestionPipeline,
            detector: ContradictionDetector,
        ) -> IngestionPipeline {
            pipeline.with_contradiction_detector(detector)
        }
        let _ = _builder;
    }
}
