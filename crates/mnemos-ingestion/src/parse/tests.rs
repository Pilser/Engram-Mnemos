use super::*;
use serde_json::json;

#[test]
fn parse_node_id_from_batched_response() {
    let response = json!({"engram": [{"$id": 42, "episode_raw": "hi"}]});
    assert_eq!(parse_node_id(&response).unwrap(), 42);
}

#[test]
fn parse_node_id_direct() {
    assert_eq!(parse_node_id(&json!({"$id": 7})).unwrap(), 7);
    assert_eq!(parse_node_id(&json!({"id": 9})).unwrap(), 9);
    assert_eq!(parse_node_id(&json!([{"$id": 11}])).unwrap(), 11);
}

#[test]
fn parse_node_id_missing_is_storage_error() {
    let err = parse_node_id(&json!({"engram": []})).unwrap_err();
    assert!(matches!(err, MnemosError::Storage(_)));
}

#[test]
fn clamp_importance_bounds_override() {
    assert_eq!(clamp_importance(0.9), 0.9);
    assert_eq!(clamp_importance(0.0), 0.0);
    assert_eq!(clamp_importance(1.0), 1.0);
    assert_eq!(clamp_importance(-0.5), 0.0);
    assert_eq!(clamp_importance(1.7), 1.0);
    assert_eq!(clamp_importance(f64::NAN), 0.0);
    assert_eq!(clamp_importance(f64::INFINITY), 1.0);
    assert_eq!(clamp_importance(f64::NEG_INFINITY), 0.0);
}

#[test]
fn parse_concept_lookup_shapes() {
    let found = json!({"concept": [{"$id": 5, "name": "sky", "source_count": 3}]});
    assert_eq!(parse_concept_lookup(&found), Some((5, Some(3))));

    let no_count = json!({"concept": [{"$id": 6, "name": "sky"}]});
    assert_eq!(parse_concept_lookup(&no_count), Some((6, None)));

    let single = json!({"concept": {"$id": 7, "source_count": 1}});
    assert_eq!(parse_concept_lookup(&single), Some((7, Some(1))));

    assert_eq!(parse_concept_lookup(&json!({"concept": []})), None);
    assert_eq!(parse_concept_lookup(&json!({"concept": null})), None);
    assert_eq!(parse_concept_lookup(&json!({})), None);
    assert_eq!(parse_concept_lookup(&json!({"concept": [{}]})), None);
}

#[test]
fn parse_source_count_shapes() {
    assert_eq!(
        parse_source_count(&json!({"concept": [{"source_count": 4}]})),
        Some(4)
    );
    assert_eq!(
        parse_source_count(&json!({"concept": {"source_count": 2}})),
        Some(2)
    );
    assert_eq!(parse_source_count(&json!({"concept": [{}]})), None);
    assert_eq!(parse_source_count(&json!({"concept": []})), None);
    assert_eq!(parse_source_count(&json!({})), None);
}

#[test]
fn parse_document_reads_props_and_maps_sentinels_to_none() {
    let response = json!({"document": [{
        "$id": 41,
        "title": "Attention Is All You Need",
        "description": "paper",
        "domain": "ml",
        "source_artifact": -1,
        "chunk_count": 3,
        "next_ord": 3,
        "tail_id": 130,
        "created_at": "t0",
        "updated_at": "t1"
    }]});
    let doc = parse_document(&response).expect("document parses");
    assert_eq!(doc.id, Some(41));
    assert_eq!(doc.title, "Attention Is All You Need");
    assert_eq!(doc.source_artifact, None);
    assert_eq!(doc.chunk_count, 3);
    assert_eq!(doc.next_ord, 3);
    assert_eq!(doc.tail_id, Some(130));
    assert_eq!(doc.domain, "ml");

    let empty = json!({"document": []});
    assert!(parse_document(&empty).is_none());
}

#[test]
fn parse_chunk_rows_keeps_zero_and_skips_absent_ord() {
    let response = json!({"chunks": [
        {"$id": 1, "chunk_ord": 0},
        {"$id": 2, "chunk_ord": -1},
        {"$id": 3, "chunk_ord": 2}
    ]});
    assert_eq!(
        parse_chunk_rows(&response),
        vec![(1, 0), (3, 2)]
    );
}
