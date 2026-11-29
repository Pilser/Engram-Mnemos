use super::*;
use crate::parse::json_optional_i64;
use serde_json::json;

#[test]
fn seq_fields_resolve_explicit_pos_and_standalone_head() {
    let chained = SeqFields {
        head: Some(4),
        pos: 3,
        explicit_pos: Some(9),
        ..SeqFields::default()
    };
    let resolved = chained.resolve(100);
    assert_eq!(resolved.head, 4);
    // Explicit fan-out position overrides the computed one.
    assert_eq!(resolved.pos, 9);
    assert_eq!(resolved.ord, 100);

    let standalone = SeqFields {
        pos: 0,
        ..SeqFields::default()
    };
    let resolved = standalone.resolve(7);
    // No head on a standalone ingest: not a one-element chain.
    assert_eq!(resolved.head, SEQ_ABSENT);
    assert_eq!(resolved.pos, 0);
    assert_eq!(resolved.ord, 7);
}

#[test]
fn sentinel_round_trip_reads_back_as_absent() {
    let fields = SeqFields {
        head: Some(5),
        pos: 2,
        document_id: None,
        chunk_ord: None,
        domain: None,
        ..SeqFields::default()
    };
    let resolved = fields.resolve(100);
    assert_eq!(resolved.document_id, SEQ_ABSENT);
    assert_eq!(resolved.chunk_ord, SEQ_ABSENT);
    assert_eq!(resolved.domain, "");
    // -1 is absent, but real zeroes are preserved.
    assert_eq!(
        json_optional_i64(&serde_json::Value::Number(
            serde_json::Number::from(resolved.document_id)
        )),
        None
    );
    assert_eq!(
        json_optional_i64(&serde_json::Value::Number(serde_json::Number::from(0))),
        Some(0)
    );
    assert_eq!(optional_id(&json!(-1)), None);
    assert_eq!(optional_id(&json!(0)), Some(0));
}
