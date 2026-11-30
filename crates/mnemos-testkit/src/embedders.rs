//! Deterministic embedding providers. No model, network or API key.

use async_trait::async_trait;
use mnemos_core::Result;
use mnemos_embedding_trait::EmbeddingProvider;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Same text in, same vector out; one hot component, so identical texts have
/// cosine similarity 1 and different buckets are orthogonal.
pub struct FixedEmbedder {
    dim: usize,
}

impl FixedEmbedder {
    #[must_use]
    pub fn new(dim: usize) -> Self {
        Self { dim: dim.max(1) }
    }
}

#[async_trait]
impl EmbeddingProvider for FixedEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        let index = usize::try_from(hasher.finish() % self.dim as u64).unwrap_or(0);
        let mut vector = vec![0.0_f32; self.dim];
        vector[index] = 1.0;
        Ok(vector)
    }

    fn dimension(&self) -> usize {
        self.dim
    }
}

/// A [`FixedEmbedder`] that counts calls, for "zero provider calls" claims.
pub struct CountingEmbedder {
    inner: FixedEmbedder,
    calls: Arc<AtomicUsize>,
}

impl CountingEmbedder {
    #[must_use]
    pub fn new(dim: usize) -> Self {
        Self {
            inner: FixedEmbedder::new(dim),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Total `embed` calls observed so far (the default batch implementation
    /// routes through `embed`, so it counts too).
    #[must_use]
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Shareable counter handle, for assertions after the embedder is moved.
    #[must_use]
    pub fn handle(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.calls)
    }
}

#[async_trait]
impl EmbeddingProvider for CountingEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.embed(text).await
    }

    fn dimension(&self) -> usize {
        self.inner.dimension()
    }
}
