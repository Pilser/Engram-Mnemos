use super::*;
use crate::{parse::parse_concept_lookup, queries::get_concept_by_domain_and_name};
use async_trait::async_trait;
use mnemos_core::{ExtractedConcept, MnemosError};
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_ml_trait::{ConceptExtractor, EmotionalTagger, ImportanceScorer};
use mnemos_storage::Storage;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct MockTagger;
struct MockScorer;
struct MockExtractor;
struct MockEmbedder;

#[async_trait]
impl EmotionalTagger for MockTagger {
    async fn tag(&self, _text: &str) -> mnemos_core::Result<f64> {
        Ok(0.25)
    }
}

#[async_trait]
impl ImportanceScorer for MockScorer {
    async fn score(&self, _text: &str) -> mnemos_core::Result<f64> {
        Ok(0.8)
    }
}

/// Panics if the scorer LLM is consulted: proves an explicit importance
/// override skips the scorer call entirely.
struct PanickingScorer;

#[async_trait]
impl ImportanceScorer for PanickingScorer {
    async fn score(&self, _text: &str) -> mnemos_core::Result<f64> {
        panic!("scorer must be skipped when importance is overridden");
    }
}

/// Counts scorer calls: proves the `None` (auto) path still consults
/// the scorer before any storage I/O.
struct CountingScorer {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ImportanceScorer for CountingScorer {
    async fn score(&self, _text: &str) -> mnemos_core::Result<f64> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(0.8)
    }
}

#[async_trait]
impl ConceptExtractor for MockExtractor {
    async fn extract(&self, _text: &str) -> mnemos_core::Result<Vec<ExtractedConcept>> {
        Ok(vec![ExtractedConcept {
            name: "sky".to_string(),
            confidence: 0.9,
        }])
    }
}

#[async_trait]
impl EmbeddingProvider for MockEmbedder {
    async fn embed(&self, _text: &str) -> mnemos_core::Result<Vec<f32>> {
        Ok(vec![0.1; 8])
    }
}

#[tokio::test]
async fn ingest_with_importance_skips_scorer_when_overridden() {
    // No live DB: the panicking scorer would fire before any I/O, so
    // reaching the (failing) storage write proves `Some(0.9)` was used
    // without consulting the scorer.
    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let pipeline = IngestionPipeline::new(
        Box::new(MockTagger),
        Box::new(PanickingScorer),
        Box::new(MockExtractor),
        Box::new(MockEmbedder),
        storage,
    );
    let err = pipeline
        .ingest_with_importance("The sky is blue.", EngramType::Episodic, Some(0.9))
        .await
        .unwrap_err();
    assert!(matches!(err, MnemosError::Storage(_)));
}

#[tokio::test]
async fn ingest_without_override_consults_scorer() {
    // No live DB: the scorer runs before the (failing) storage write,
    // so exactly one call plus a storage error proves the auto path.
    let calls = Arc::new(AtomicUsize::new(0));
    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let pipeline = IngestionPipeline::new(
        Box::new(MockTagger),
        Box::new(CountingScorer {
            calls: Arc::clone(&calls),
        }),
        Box::new(MockExtractor),
        Box::new(MockEmbedder),
        storage,
    );
    let err = pipeline
        .ingest("The sky is blue.", EngramType::Episodic)
        .await
        .unwrap_err();
    assert!(matches!(err, MnemosError::Storage(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn contradiction_hook_without_detector_is_noop() {
    // No detector attached and no live DB needed: the hook returns
    // without touching the network (a network attempt would fail).
    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let pipeline = IngestionPipeline::new(
        Box::new(MockTagger),
        Box::new(MockScorer),
        Box::new(MockExtractor),
        Box::new(MockEmbedder),
        storage,
    );
    pipeline.run_contradiction_hook(1).await;
}

#[tokio::test]
#[ignore = "needs live HelixDB"]
async fn pipeline_ingest_roundtrip() {
    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let pipeline = IngestionPipeline::new(
        Box::new(MockTagger),
        Box::new(MockScorer),
        Box::new(MockExtractor),
        Box::new(MockEmbedder),
        storage,
    );
    let _id = pipeline
        .ingest("The sky is blue.", EngramType::Episodic)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs live HelixDB"]
async fn pipeline_dedup_reuses_concept_and_bumps_source_count() {
    // `MockExtractor` always yields the single concept "sky": two
    // ingests must reuse one Concept node and bump it twice. The
    // before/after delta keeps the test robust to re-runs against a
    // non-empty DB.
    async fn lookup(storage: &Storage) -> Option<(EngramId, Option<i64>)> {
        let request = get_concept_by_domain_and_name(
            DOMAIN_UNSORTED.to_string(),
            "sky".to_string(),
        )
        .unwrap();
        let response: serde_json::Value =
            storage.client().query(request).send().await.unwrap();
        parse_concept_lookup(&response)
    }

    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let before = lookup(&storage).await.map_or(0, |(_, c)| c.unwrap_or(0));

    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let pipeline = IngestionPipeline::new(
        Box::new(MockTagger),
        Box::new(MockScorer),
        Box::new(MockExtractor),
        Box::new(MockEmbedder),
        storage,
    );
    let first = pipeline
        .ingest("The sky is blue.", EngramType::Episodic)
        .await
        .unwrap();
    let second = pipeline
        .ingest("The sky is blue.", EngramType::Episodic)
        .await
        .unwrap();
    assert_ne!(first, second);

    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let (concept_id, count) = lookup(&storage).await.expect("sky concept exists");
    assert_eq!(
        count.unwrap_or(0),
        before + 2,
        "two ingests must bump source_count twice on concept {concept_id}"
    );
}

#[tokio::test]
#[ignore = "needs live HelixDB"]
async fn pipeline_ingest_without_detector_skips_hook() {
    // No detector attached: the contradiction hook is skipped and
    // ingest succeeds. (Attaching a real detector needs an
    // `LlmProvider` mock from the parallel `mnemos-contradiction`
    // crate; the hook call site itself is pinned by
    // `contradiction_detector_matches_frozen_contract`.)
    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let pipeline = IngestionPipeline::new(
        Box::new(MockTagger),
        Box::new(MockScorer),
        Box::new(MockExtractor),
        Box::new(MockEmbedder),
        storage,
    );
    let _id = pipeline
        .ingest_with_importance("The sky is blue.", EngramType::Episodic, Some(0.9))
        .await
        .unwrap();
}
