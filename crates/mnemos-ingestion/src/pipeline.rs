use mnemos_contradiction::ContradictionDetector;
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_ml_trait::{ConceptExtractor, EmotionalTagger, ImportanceScorer};
use mnemos_storage::Storage;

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
        }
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
