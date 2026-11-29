use crate::RetrievalPipeline;
use mnemos_core::{Result as CoreResult, StimulationConfig};
use mnemos_edge_weights::EdgeWeights;
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_stimulation::StimulationEngine;
use mnemos_storage::Storage;
use std::future::Future;
use std::pin::Pin;

/// Fixed-vector embedder. Hand-written `Future` impl so unit tests need
/// no extra dependencies (`async-trait` is not in `[dev-dependencies]`).
/// Signature mirrors the `async-trait 0.1` expansion exactly: one
/// lifetime per elided reference (`&self` -> `'life0`, `text` ->
/// `'life1`) plus `'async_trait` on the boxed future.
struct FixedEmbedder(Vec<f32>);

impl EmbeddingProvider for FixedEmbedder {
    fn embed<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _text: &'life1 str,
    ) -> Pin<Box<dyn Future<Output = CoreResult<Vec<f32>>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let v = self.0.clone();
        Box::pin(async move { Ok(v) })
    }
}

/// Live round-trip: vector search -> CRR -> activation bump -> reward.
/// Requires a running `HelixDB` with the MNEMOS schema + vector index.
#[tokio::test]
#[ignore = "needs live HelixDB at HELIX_URL (default http://localhost:6969)"]
async fn recall_and_reward_against_live_db() {
    let storage = Storage::from_config(&mnemos_core::StorageConfig::default())
        .await
        .expect("storage builds without network I/O");
    let stimulation =
        StimulationEngine::new(StimulationConfig::default(), EdgeWeights::defaults());
    let mut pipe = RetrievalPipeline::new(
        storage,
        stimulation,
        EdgeWeights::defaults(),
        Box::new(FixedEmbedder(vec![0.1; 8])),
    );
    let results = pipe.recall("a joyful celebration", 5).await.expect("recall");
    assert!(results.len() <= 5);
    pipe.reward(&[0.5; 8], 1.0).await.expect("explicit-attribution reward");
    pipe.reward(&[], 1.0).await.expect("stored-attribution reward");
}
