//! Tests for the new node types.

use super::*;

// Guards WP-01's only real invariant: a store written before the new
// fields existed must still parse. If any future field lands without
// #[serde(default)], this fails before it can break a live database.
#[test]
fn legacy_engram_json_deserializes_with_new_fields_none() {
    let json = r#"{
        "id": 1,
        "episode_raw": "legacy memory",
        "emotional_charge": 0.25,
        "importance_score": 0.75,
        "decay_rate": 0.1,
        "activation_count": 2,
        "timestamp": "2024-01-01T00:00:00Z",
        "engram_type": "episodic",
        "compression_level": 0,
        "contradiction_flag": false
    }"#;
    let engram: crate::Engram = serde_json::from_str(json).expect("legacy fixture must parse");
    assert_eq!(engram.seq_head, None);
    assert_eq!(engram.seq_pos, None);
    assert_eq!(engram.seq_ord, None);
    assert_eq!(engram.document_id, None);
    assert_eq!(engram.chunk_ord, None);
    assert_eq!(engram.domain, None);
}

// A duplicated label silently merges two edge types in the graph.
// Cheap to check, expensive to debug.
#[test]
fn edge_labels_are_unique() {
    use std::collections::HashSet;
    let labels = [
        crate::edges::RECALLS,
        crate::edges::ABSTRACTS_TO,
        crate::edges::REINFORCES,
        crate::edges::CONTRADICTS,
        crate::edges::DEFINES,
        crate::edges::SPAWNED_FROM,
        crate::edges::TEMPORAL_SEQUENCE,
        crate::edges::HAS_CHUNK,
        crate::edges::CHUNK_OF,
        crate::edges::REFERENCES,
        crate::edges::ATTACHED_TO,
        crate::edges::MENTIONS,
        crate::edges::IN_DOMAIN,
        crate::edges::DERIVED_FROM,
        crate::edges::RELATED_TO,
        crate::edges::SUPERSEDES,
        crate::edges::SAME_AS,
        crate::edges::RELATED_ACROSS,
    ];
    let unique: HashSet<&str> = labels.iter().copied().collect();
    assert_eq!(unique.len(), labels.len());
}
