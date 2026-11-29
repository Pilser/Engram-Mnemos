//! Tests for the numeric helpers.

use super::*;

#[test]
fn cosine_identical_is_one() {
    let v = vec![1.0, 0.0, 0.5];
    assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-6);
}

#[test]
fn centroid_averages() {
    let c = compute_centroid(&[vec![1.0, 3.0], vec![3.0, 1.0]]);
    assert!((c[0] - 2.0).abs() < 1e-6);
    assert!((c[1] - 2.0).abs() < 1e-6);
}
