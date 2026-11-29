use super::*;
use crate::{COMPRESSION_LEVEL_RAW, DEFAULT_DECAY_RATE, INITIAL_ACTIVATION_COUNT, SEQ_ABSENT};
use mnemos_core::{EngramType, MnemosError, DOMAIN_SHARED};
use mnemos_storage::Storage;

#[test]
fn query_builders_produce_write_requests() {
    let request = create_full_engram(
        "the sky is blue".to_string(),
        0.25,
        0.8,
        vec![0.1, 0.2],
        "2026-09-03T00:00:00Z".to_string(),
        EngramType::Episodic.as_str().to_string(),
        INITIAL_ACTIVATION_COUNT,
        false,
        DEFAULT_DECAY_RATE,
        COMPRESSION_LEVEL_RAW,
        SEQ_ABSENT,
        0,
        SEQ_ABSENT,
        SEQ_ABSENT,
        SEQ_ABSENT,
        String::new(),
    )
    .expect("engram query builds");
    assert_eq!(request.query_name(), Some("create_full_engram"));

    let request = create_concept(
        "sky".to_string(),
        0.9,
        "2026-09-03T00:00:00Z".to_string(),
        0,
        DOMAIN_SHARED.to_string(),
    )
    .expect("concept query builds");
    assert_eq!(request.query_name(), Some("create_concept"));

    let request = connect_recalls_edge(1, 2).expect("recalls edge query builds");
    assert_eq!(request.query_name(), Some("connect_recalls_edge"));

    let request =
        connect_abstracts_to_edge(1, 2).expect("abstracts-to edge query builds");
    assert_eq!(request.query_name(), Some("connect_abstracts_to_edge"));
}

#[test]
fn concept_dedup_queries_build_typed_requests() {
    // No live DB: proves the #[query] wiring (params, kind, name) AND
    // that both halves of the (domain, name) identity reach the query.
    let request =
        get_concept_by_domain_and_name("code.rust".to_string(), "sky".to_string())
            .expect("lookup builds");
    assert_eq!(
        request.query_name(),
        Some("get_concept_by_domain_and_name")
    );
    assert!(matches!(
        request.request_type(),
        helix_db::QueryRequestType::Read
    ));
    let params = request.parameters().expect("parameters present");
    assert!(matches!(
        params.get("name"),
        Some(helix_db::QueryValue::String(s)) if s == "sky"
    ));
    assert!(matches!(
        params.get("domain"),
        Some(helix_db::QueryValue::String(s)) if s == "code.rust"
    ));
    // The AND predicate itself is in the query AST (not in params).
    let wire = request.to_json_string().expect("query serializes");
    assert!(wire.contains("\"and\""), "wire was {wire}");
    assert!(wire.contains("\"domain\""), "wire was {wire}");
    assert!(wire.contains("\"name\""), "wire was {wire}");

    let request = get_concept_source_count(7).expect("count read builds");
    assert_eq!(request.query_name(), Some("get_concept_source_count"));
    assert!(matches!(
        request.request_type(),
        helix_db::QueryRequestType::Read
    ));
    let params = request.parameters().expect("parameters present");
    assert!(matches!(
        params.get("concept_id"),
        Some(helix_db::QueryValue::I64(7))
    ));

    let request = set_concept_source_count(7, 3).expect("count write builds");
    assert_eq!(request.query_name(), Some("set_concept_source_count"));
    let params = request.parameters().expect("parameters present");
    assert!(matches!(
        params.get("concept_id"),
        Some(helix_db::QueryValue::I64(7))
    ));
    assert!(matches!(
        params.get("source_count"),
        Some(helix_db::QueryValue::I64(3))
    ));
}

#[test]
fn order_queries_build_typed_requests() {
    let read = get_seq_state(7).expect("seq state read builds");
    assert_eq!(read.query_name(), Some("get_seq_state"));
    assert!(matches!(
        read.request_type(),
        helix_db::QueryRequestType::Read
    ));
    let params = read.parameters().expect("parameters present");
    assert!(matches!(
        params.get("engram_id"),
        Some(helix_db::QueryValue::I64(7))
    ));

    let write = set_engram_seq_ord(7, 7).expect("seq_ord write builds");
    assert_eq!(write.query_name(), Some("set_engram_seq_ord"));
    assert!(matches!(
        write.request_type(),
        helix_db::QueryRequestType::Write
    ));
}

#[tokio::test]
async fn connect_edge_rejects_unknown_label_without_io() {
    // `Storage::new` performs no network I/O; the label check fails first.
    let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
    let err = connect_edge(&storage, 1, 2, "Bogus").await.unwrap_err();
    assert!(matches!(err, MnemosError::Internal(_)));
}

#[test]
fn document_queries_build_typed_requests() {
    let create = create_document(
        "Title".to_string(),
        "Desc".to_string(),
        "ml".to_string(),
        SEQ_ABSENT,
        "2026-01-01T00:00:00Z".to_string(),
    )
    .expect("create_document builds");
    assert_eq!(create.query_name(), Some("create_document"));
    assert!(matches!(
        create.request_type(),
        helix_db::QueryRequestType::Write
    ));

    let read = get_document(41).expect("get_document builds");
    assert_eq!(read.query_name(), Some("get_document"));
    assert!(matches!(
        read.request_type(),
        helix_db::QueryRequestType::Read
    ));
    let params = read.parameters().expect("parameters present");
    assert!(matches!(
        params.get("document_id"),
        Some(helix_db::QueryValue::I64(41))
    ));

    let tail = set_document_tail(41, 130, 3, 3, "now".to_string())
        .expect("set_document_tail builds");
    assert_eq!(tail.query_name(), Some("set_document_tail"));
    assert!(matches!(
        tail.request_type(),
        helix_db::QueryRequestType::Write
    ));

    for (request, name) in [
        (
            connect_has_chunk(41, 130, 2).expect("has_chunk builds"),
            "connect_has_chunk",
        ),
        (
            connect_chunk_of(130, 41, 2).expect("chunk_of builds"),
            "connect_chunk_of",
        ),
        (
            connect_attached_to(12, 130, "Fig 1".to_string(), 2)
                .expect("attached_to builds"),
            "connect_attached_to",
        ),
    ] {
        assert_eq!(request.query_name(), Some(name));
        assert!(matches!(
            request.request_type(),
            helix_db::QueryRequestType::Write
        ));
    }

    let chunks = list_chunks(41, 8).expect("list_chunks builds");
    assert_eq!(chunks.query_name(), Some("list_chunks"));
    assert!(matches!(
        chunks.request_type(),
        helix_db::QueryRequestType::Read
    ));
    let params = chunks.parameters().expect("parameters present");
    assert!(matches!(
        params.get("limit"),
        Some(helix_db::QueryValue::I64(8))
    ));
}
