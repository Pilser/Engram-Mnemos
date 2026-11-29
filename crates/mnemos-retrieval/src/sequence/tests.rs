use super::*;

#[test]
fn sequence_walk_serializes_levels_and_omits_missing_document() {
    let walk = SequenceWalk {
        start_id: 7,
        direction: "down".to_string(),
        document_id: None,
        levels: vec![
            SequenceLevel {
                pos: 1,
                ids: vec![8, 9],
            },
            SequenceLevel {
                pos: 2,
                ids: vec![10],
            },
        ],
    };
    let json = serde_json::to_value(&walk).expect("walk serializes");
    assert!(json.get("document_id").is_none());
    assert_eq!(json["start_id"], 7);
    assert_eq!(json["direction"], "down");
    assert_eq!(json["levels"][0]["pos"], 1);
    assert_eq!(json["levels"][0]["ids"], serde_json::json!([8, 9]));
    assert_eq!(json["levels"][1]["ids"], serde_json::json!([10]));
}

#[test]
fn order_sentinels_normalize_to_none_but_zero_survives() {
    let mut row = serde_json::json!({
        "$id": 3,
        "seq_head": -1,
        "seq_pos": 0,
        "seq_ord": 42,
        "document_id": -1,
        "chunk_ord": 0,
        "domain": "",
    });
    normalize_order_row(&mut row);
    let state = parse_order_state(&row).expect("row has an id sentinel absorbed");
    assert_eq!(state.head, None);
    assert_eq!(state.pos, Some(0));
    assert_eq!(state.document_id, None);
    assert_eq!(state.chunk_ord, Some(0));
    assert_eq!(state.domain, None);

    // A real row with an id parses fully, including a real document id.
    let with_id = serde_json::json!({
        "$id": 3,
        "seq_head": 1,
        "seq_pos": 2,
        "document_id": 41,
        "chunk_ord": 0,
        "domain": "code.rust",
    });
    let state = parse_order_state(&with_id).expect("id present");
    assert_eq!(state.head, Some(1));
    assert_eq!(state.pos, Some(2));
    assert_eq!(state.document_id, Some(41));
    assert_eq!(state.chunk_ord, Some(0));
    assert_eq!(state.domain.as_deref(), Some("code.rust"));
}

#[test]
fn temporal_neighbors_keep_fan_out_and_sort_by_pos_then_ord() {
    let response = serde_json::json!({
        "next": [
            {"$id": 12, "seq_pos": 2, "seq_ord": 12},
            {"$id": 10, "seq_pos": 1, "seq_ord": 10},
            {"$id": 11, "seq_pos": 1, "seq_ord": 11},
            {"$id": 10, "seq_pos": 1, "seq_ord": 10},
        ]
    });
    assert_eq!(
        parse_temporal_neighbors(&response, "next"),
        vec![(10, 1), (11, 1), (12, 2)]
    );
}
