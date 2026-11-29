//! Small numeric helpers shared across crates.

use chrono::DateTime;

use crate::types::EMBEDDING_DIM;

/// Compute cosine similarity in f64 precision.
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for i in 0..a.len() {
        let x = f64::from(a[i]);
        let y = f64::from(b[i]);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = (na * nb).sqrt();
    if denom < 1e-10 {
        0.0
    } else {
        dot / denom
    }
}

/// Mean-pool embeddings into a centroid.
#[must_use]
pub fn compute_centroid(embeddings: &[Vec<f32>]) -> Vec<f32> {
    if embeddings.is_empty() {
        return vec![0.0; EMBEDDING_DIM];
    }
    let dim = embeddings[0].len();
    let mut out = vec![0.0f32; dim];
    for emb in embeddings {
        for (i, v) in emb.iter().enumerate().take(dim) {
            out[i] += *v;
        }
    }
    let n = embeddings.len() as f32;
    for v in &mut out {
        *v /= n;
    }
    out
}

/// Parse RFC 3339 timestamp to unix seconds; 0.0 on failure.
#[must_use]
pub fn parse_timestamp_rfc3339(ts: &str) -> f64 {
    DateTime::parse_from_rfc3339(ts)
        .map_or(0.0, |dt| dt.timestamp() as f64)
}

#[cfg(test)]
mod tests;
