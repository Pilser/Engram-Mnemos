//! Runtime invariants C12 and C13. Each test owns a fresh in-memory store.

use crate::{Cli, ForgetOptions, ForgetTarget};
use async_trait::async_trait;
use mnemos_consolidation::ConsolidationPipeline;
use mnemos_core::{
    ConsolidationConfig, ExtractedConcept, MnemosError, Result, StimulationConfig,
};
use mnemos_edge_weights::EdgeWeights;
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_ingestion::IngestionPipeline;
use mnemos_retrieval::RetrievalPipeline;
use mnemos_storage::Storage;
use mnemos_stimulation::StimulationEngine;
use mnemos_testkit::{exclusive_store, FixedEmbedder, TEST_EMBEDDING_DIM};

struct FixtureTagger;
struct FixtureScorer;
struct FixtureExtractor;

#[async_trait]
impl mnemos_ml_trait::EmotionalTagger for FixtureTagger {
    async fn tag(&self, _text: &str) -> Result<f64> {
        Ok(0.0)
    }
}

#[async_trait]
impl mnemos_ml_trait::ImportanceScorer for FixtureScorer {
    async fn score(&self, _text: &str) -> Result<f64> {
        Ok(0.5)
    }
}

#[async_trait]
impl mnemos_ml_trait::ConceptExtractor for FixtureExtractor {
    async fn extract(&self, _text: &str) -> Result<Vec<ExtractedConcept>> {
        Ok(Vec::new())
    }
}

fn embedder() -> Box<dyn EmbeddingProvider> {
    Box::new(FixedEmbedder::new(TEST_EMBEDDING_DIM))
}

async fn test_cli() -> Cli {
    // Exclusive for the whole test: the engine's index registration is
    // process-global, and each #[tokio::test] has its own runtime, so a store
    // cannot be shared across tests. Bind the guard for the test's duration.
    let exclusive = exclusive_store().await;
    let storage = exclusive.storage.clone();
    let ingestion = IngestionPipeline::new(
        Box::new(FixtureTagger),
        Box::new(FixtureScorer),
        Box::new(FixtureExtractor),
        embedder(),
        storage.clone(),
    );
    let retrieval = RetrievalPipeline::new(
        storage.clone(),
        StimulationEngine::new(StimulationConfig::default(), EdgeWeights::defaults()),
        EdgeWeights::defaults(),
        embedder(),
    );
    let consolidation =
        ConsolidationPipeline::new(storage.clone(), ConsolidationConfig::default());
    Cli::new(ingestion, retrieval, consolidation, storage)
}

/// C12 — dropping a node removes every incident edge, in both directions.
#[tokio::test]
async fn c12_deleting_a_node_leaves_no_dangling_edges() {
    let cli = test_cli().await;
    let first = cli.ingest("first memory").await.expect("first ingest");
    let second = cli.ingest("second memory").await.expect("second ingest");
    cli.link(first, second, mnemos_core::edges::RELATED_TO, "1.0", 0)
        .await
        .expect("link nodes");
    assert!(
        cli.links(second)
            .await
            .expect("links before delete")
            .iter()
            .any(|edge| edge.from == first && edge.to == second),
        "fixture edge was not created"
    );

    cli.forget(ForgetTarget::Engram(first), ForgetOptions::default())
        .await
        .expect("forget first node");
    let after = cli.links(second).await.expect("links after delete");
    assert!(
        after.iter().all(|edge| edge.from != first && edge.to != first),
        "dangling edge references the deleted node {first}"
    );
    assert!(
        cli.links(first).await.expect("deleted node links").is_empty(),
        "deleted node still has edges"
    );
}

/// C13 — ids are monotonic across delete/create; a deleted id stays dead.
#[tokio::test]
async fn c13_ids_are_never_reused() {
    let cli = test_cli().await;
    let first = cli.ingest("first memory").await.expect("first ingest");
    cli.forget(ForgetTarget::Engram(first), ForgetOptions::default())
        .await
        .expect("forget first node");
    let second = cli.ingest("second memory").await.expect("second ingest");

    assert!(second > first, "id {second} reused deleted id {first}");
    match cli.node_label(first).await {
        Err(MnemosError::NotFound(_)) => {}
        other => panic!("deleted id {first} still resolves: {other:?}"),
    }
    assert!(
        cli.node_label(second).await.is_ok(),
        "replacement node is not readable"
    );
}
