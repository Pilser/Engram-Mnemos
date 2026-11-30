//! HDBSCAN stays: clustering embeddings is arithmetic, not a decision.

use crate::MitosisSplitter;

impl MitosisSplitter {
    /// Pure HDBSCAN wrapper: cluster `embeddings` with `min_cluster_size`.
    ///
    /// Returns one `i64` label per input embedding:
    /// - `-1` = noise (outlier, stays with parent)
    /// - `0..n_clusters-1` = cluster assignment
    ///
    /// Empty input returns an empty vec. On any HDBSCAN error, every point is
    /// labeled noise (`-1`).
    ///
    /// ## hdbscan 0.12 API mapping
    /// `Hdbscan::cluster()` returns `Vec<i32>` where `-1` is noise and
    /// non-negative values are cluster ids. We map `i32` → `i64` for the
    /// public API; the noise label stays `-1`.
    pub fn cluster_embeddings(embeddings: &[Vec<f32>], min_cluster_size: usize) -> Vec<i64> {
        if embeddings.is_empty() {
            return Vec::new();
        }
        let hyper_params = hdbscan::HdbscanHyperParams::builder()
            .min_cluster_size(min_cluster_size.max(2))
            .build();
        let clusterer = hdbscan::Hdbscan::new(embeddings, hyper_params);
        match clusterer.cluster() {
            Ok(labels) => labels.into_iter().map(i64::from).collect(),
            Err(_) => vec![-1_i64; embeddings.len()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cluster_embeddings_two_blobs_plus_outlier() {
        // Two tight 3-dim blobs far apart, plus one distant outlier.
        let embeddings = vec![
            vec![0.0, 0.0, 0.0],
            vec![0.1, 0.0, 0.0],
            vec![0.0, 0.1, 0.0],
            vec![0.0, 0.0, 0.1],
            vec![0.1, 0.1, 0.0],
            vec![10.0, 10.0, 10.0],
            vec![10.1, 10.0, 10.0],
            vec![10.0, 10.1, 10.0],
            vec![10.0, 10.0, 10.1],
            vec![10.1, 10.1, 10.0],
            vec![50.0, 50.0, 50.0], // outlier / noise
        ];
        let labels = MitosisSplitter::cluster_embeddings(&embeddings, 3);
        assert_eq!(labels.len(), embeddings.len());

        // The outlier must be noise (-1).
        assert_eq!(labels[10], -1, "distant outlier should be noise");

        // There should be exactly 2 distinct non-noise cluster ids.
        let clusters: std::collections::HashSet<i64> =
            labels.iter().filter(|&&l| l >= 0).copied().collect();
        assert_eq!(clusters.len(), 2, "expected 2 clusters, got {clusters:?}");

        // Points within each blob share a label.
        let blob0_label = labels[0];
        for i in 0..5 {
            assert_eq!(labels[i], blob0_label, "blob0 point {i} label mismatch");
        }
        let blob1_label = labels[5];
        for i in 5..10 {
            assert_eq!(labels[i], blob1_label, "blob1 point {i} label mismatch");
        }
        assert_ne!(blob0_label, blob1_label, "blobs must differ");
    }

    #[test]
    fn cluster_embeddings_single_blob_one_label() {
        let embeddings = vec![
            vec![0.0, 0.0],
            vec![0.1, 0.0],
            vec![0.0, 0.1],
            vec![0.1, 0.1],
            vec![0.05, 0.05],
        ];
        let labels = MitosisSplitter::cluster_embeddings(&embeddings, 3);
        // Single blob → all in one cluster (one non-noise label), or all noise
        // if HDBSCAN can't form a cluster. Either way, at most 1 cluster id.
        let clusters: std::collections::HashSet<i64> =
            labels.iter().filter(|&&l| l >= 0).copied().collect();
        assert!(clusters.len() <= 1, "single blob → ≤1 cluster, got {clusters:?}");
    }

    #[test]
    fn cluster_embeddings_empty_input() {
        let labels = MitosisSplitter::cluster_embeddings(&[], 3);
        assert!(labels.is_empty());
    }
}
