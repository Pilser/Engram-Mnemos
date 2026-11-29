use super::*;
use async_trait::async_trait;
use helix_db::dsl::prelude::IndexSpec;
use mnemos_consolidation::ConsolidationPipeline;
use mnemos_core::{
    ConsolidationConfig, EngramId, ExtractedConcept, ResonanceResult, Result, StimulationConfig,
};
use mnemos_edge_weights::EdgeWeights;
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_ingestion::IngestionPipeline;
use mnemos_ml_trait::{ConceptExtractor, EmotionalTagger, ImportanceScorer};
use mnemos_retrieval::{RetrievalPipeline, SequenceInfo};
use mnemos_storage::Storage;
use mnemos_stimulation::StimulationEngine;
use serde_json::json;

#[test]
fn next_ord_appends_after_the_highest_existing_order() {
    assert_eq!(next_ord(&[]), 0);
    assert_eq!(next_ord(&[0, 1, 5]), 6);
    assert_eq!(next_ord(&[-4, -2]), -1);
}

#[test]
fn edge_rows_read_projected_ids_labels_and_caption() {
    let response = json!({"out": [
        {"$id": 9, "$from": 1, "$to": 2, "$label": "AttachedTo", "caption": "Fig 1", "ord": 3},
        {"$id": 10, "$from": 1, "$to": 2, "$label": "AttachedTo", "caption": "Fig 6", "ord": 4}
    ], "in": []});
    let rows = parse_edge_rows(&response, "out");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].edge_id, 9);
    assert_eq!(rows[1].caption, "Fig 6");
    assert_eq!(rows[1].ord, 4);
    assert!(parse_edge_rows(&response, "in").is_empty());
}

#[test]
fn mutation_queries_build_without_a_db() {
    let read = list_edges_for(1).expect("list_edges_for builds");
    assert!(matches!(
        read.request_type(),
        helix_db::QueryRequestType::Read
    ));
    let write = link_attached_to(1, 2, "Fig 1".to_string(), 3).expect("link builds");
    assert!(matches!(
        write.request_type(),
        helix_db::QueryRequestType::Write
    ));
    let drop = drop_node(1).expect("drop_node builds");
    assert!(matches!(
        drop.request_type(),
        helix_db::QueryRequestType::Write
    ));
}

#[test]
fn link_labels_are_all_from_mnemos_core_edges() {
    assert_eq!(
        link_labels(),
        &[
            mnemos_core::edges::ATTACHED_TO,
            mnemos_core::edges::RELATED_TO,
            mnemos_core::edges::SUPERSEDES,
            mnemos_core::edges::REFERENCES,
        ]
    );
}

#[test]
fn parse_sha_accepts_bare_and_array_bindings() {
    let sha = "ab".repeat(32);
    assert_eq!(
        parse_sha(&json!({"artifact": [{"sha256": sha.clone()}]})),
        Some(sha)
    );
    assert_eq!(parse_sha(&json!({})), None);
}

struct MockTagger;
struct MockScorer;
struct MockExtractor;
struct MockEmbedder;

#[async_trait]
impl EmotionalTagger for MockTagger {
    async fn tag(&self, _text: &str) -> Result<f64> {
        Ok(0.25)
    }
}

#[async_trait]
impl ImportanceScorer for MockScorer {
    async fn score(&self, _text: &str) -> Result<f64> {
        Ok(0.8)
    }
}

#[async_trait]
impl ConceptExtractor for MockExtractor {
    async fn extract(&self, _text: &str) -> Result<Vec<ExtractedConcept>> {
        Ok(vec![ExtractedConcept {
            name: "sky".to_string(),
            confidence: 0.9,
        }])
    }
}

#[async_trait]
impl EmbeddingProvider for MockEmbedder {
    async fn embed(&self, _text: &str) -> Result<Vec<f32>> {
        Ok(vec![0.1; 8])
    }
}

/// Build a facade over mock providers. `Storage::new` performs no
/// network I/O, so this is a pure constructor with no live DB.
fn test_cli() -> Cli {
    let ingestion = IngestionPipeline::new(
        Box::new(MockTagger),
        Box::new(MockScorer),
        Box::new(MockExtractor),
        Box::new(MockEmbedder),
        Storage::new("http://localhost:6969", "mnemos").expect("storage builds"),
    );
    let retrieval = RetrievalPipeline::new(
        Storage::new("http://localhost:6969", "mnemos").expect("storage builds"),
        StimulationEngine::new(StimulationConfig::default(), EdgeWeights::defaults()),
        EdgeWeights::defaults(),
        Box::new(MockEmbedder),
    );
    let consolidation = ConsolidationPipeline::new(
        Storage::new("http://localhost:6969", "mnemos").expect("storage builds"),
        ConsolidationConfig::default(),
    );
    Cli::new(
        ingestion,
        retrieval,
        consolidation,
        Storage::new("http://localhost:6969", "mnemos").expect("storage builds"),
    )
}

#[test]
fn constructs_with_mock_providers_without_db() {
    let _cli = test_cli();
}

#[test]
fn memory_stats_query_builds() {
    // No live DB: proves the #[query] wiring (name + read kind).
    let request = get_memory_stats().expect("stats query builds");
    assert_eq!(request.query_name(), Some("get_memory_stats"));
    assert!(matches!(
        request.request_type(),
        helix_db::QueryRequestType::Read
    ));
}

#[test]
fn ten_index_specs_are_ordered_and_unique() {
    let dim = std::num::NonZeroUsize::new(384).expect("384 is nonzero");
    let specs = index_specs(dim);
    let names: Vec<&'static str> = specs.iter().map(|(_, name)| *name).collect();
    assert_eq!(
        names,
        vec![
            "Engram.embedding",
            "Engram.domain",
            "Engram.document_id",
            "Engram.seq_ord",
            "Artifact.embedding",
            "Artifact.description",
            "Artifact.sha256",
            "Artifact.domain",
            "Concept.name",
            "Concept.domain",
        ]
    );
    assert_eq!(names.len(), 10);
    let mut seen = std::collections::HashSet::new();
    for name in names {
        assert!(seen.insert(name), "duplicate index name: {name}");
    }
    let vector_count = specs
        .iter()
        .filter(|(spec, _)| matches!(spec, IndexSpec::NodeVector { .. }))
        .count();
    assert_eq!(vector_count, 2);
}

#[test]
fn create_index_request_builds_named_write_request() {
    let dim = std::num::NonZeroUsize::new(384).expect("384 is nonzero");
    for (spec, name) in index_specs(dim) {
        let request = create_index_request(spec, name);
        assert_eq!(request.query_name(), Some(name));
        assert!(matches!(
            request.request_type(),
            helix_db::QueryRequestType::Write
        ));
    }
}

#[test]
fn index_was_present_reads_ddl_receipt() {
    let active = json!({"index": {"kind": "already_active", "index_id": "1", "generation": "1"}});
    assert!(index_was_present(&active));
    let accepted = json!({"index": {"kind": "accepted", "operation_id": "07070707-0707-0707-0707-070707070707", "index_id": "1", "generation": "1"}});
    assert!(!index_was_present(&accepted));
    assert!(!index_was_present(&json!({"index": {"unknown": true}})));
}

#[test]
fn count_binding_handles_response_shapes() {
    assert_eq!(count_binding(&json!({"engrams": 5}), "engrams"), 5);
    assert_eq!(count_binding(&json!({"engrams": [7]}), "engrams"), 7);
    assert_eq!(
        count_binding(&json!({"engrams": [{"count": 3}]}), "engrams"),
        3
    );
    assert_eq!(
        count_binding(&json!({"engrams": {"count": 4}}), "engrams"),
        4
    );
    assert_eq!(count_binding(&json!({}), "engrams"), 0);
    assert_eq!(count_binding(&json!({"engrams": null}), "engrams"), 0);
}

fn order_result(
    seq_pos: Option<i64>,
    seq_head: Option<EngramId>,
    chunk_ord: Option<i64>,
) -> ResonanceResult {
    ResonanceResult {
        engram_id: 7,
        resonance_score: 0.9,
        episode_raw: "episode".to_string(),
        emotional_charge: 0.0,
        importance_score: 0.5,
        identity_alignment: 1.0,
        semantic_sim: 0.9,
        recency_weight: 1.0,
        reward_score: 0.0,
        reward_factor: 1.0,
        seq_head,
        seq_pos,
        document_id: None,
        chunk_ord,
        domain: None,
        artifacts: Vec::new(),
        documents: Vec::new(),
    }
}

#[test]
fn row_annotation_renders_from_row_without_a_walk() {
    let modern = order_result(Some(3), Some(1), Some(4));
    let text = render_row_annotation(&modern, false).expect("modern row annotates");
    assert_eq!(text, "[sequential: pos=3 head=1 chunk_ord=4]\n");

    // The flat compat shape drops row-only extras and keeps old fields.
    let flat = render_row_annotation(&modern, true).expect("flat row annotates");
    assert_eq!(flat, "[sequential: pos=3 head=1 prev=- next=-]\n");

    // A legacy row has no order on the row, so the caller falls back to
    // the walk path instead of rendering a bogus position.
    let legacy = order_result(None, None, None);
    assert!(render_row_annotation(&legacy, false).is_none());
}

#[test]
fn legacy_annotation_keeps_walk_fields() {
    let seq = SequenceInfo {
        sequential: true,
        position: 2,
        head_id: Some(1),
        prev_id: Some(2),
        next_ids: vec![4, 5],
    };
    assert_eq!(
        render_legacy_annotation(&seq),
        "[sequential: pos=2 head=1 prev=2 next=4,5]\n"
    );
}

#[test]
fn feed_rows_sorted_with_sentinels_skipped() {
    let response = json!({"chunks": [
        {"$id": 3, "episode_raw": "third", "chunk_ord": 2, "seq_pos": 2},
        {"$id": 1, "episode_raw": "first", "chunk_ord": 0, "seq_pos": 0},
        {"$id": 2, "episode_raw": "not a chunk", "chunk_ord": -1, "seq_pos": -1}
    ]});
    let chunks = parse_feed_chunks(&response);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].chunk_ord, 0);
    assert_eq!(chunks[0].seq_pos, Some(0));
    assert_eq!(chunks[1].engram_id, 3);
    assert_eq!(chunks[1].chunk_ord, 2);
}

#[test]
fn ord_gaps_finds_holes_but_not_beyond_next_ord() {
    assert_eq!(ord_gaps(&[0, 1, 3], 4), vec![2]);
    assert!(ord_gaps(&[0, 1, 2], 3).is_empty());
    assert!(ord_gaps(&[], 0).is_empty());
    // An ord at or past next_ord is not a "gap" inside 0..next_ord.
    assert_eq!(ord_gaps(&[0, 5], 2), vec![1]);
}

#[test]
fn next_ord_reconciles_when_list_outgrows_counter() {
    // Stale counter after a lost tail write: trust the three linked rows.
    assert_eq!(reconcile_next_ord(2, 2, &[0, 1, 2]), 3);
    // A gap still advances past the highest observed ord.
    assert_eq!(reconcile_next_ord(2, 2, &[0, 1, 3]), 4);
    // Healthy counter: keep the maintained value.
    assert_eq!(reconcile_next_ord(3, 3, &[0, 1, 2]), 3);
}

#[test]
fn document_info_query_builds_and_props_parse() {
    let request = get_document_props(41).expect("props query builds");
    assert_eq!(request.query_name(), Some("get_document_props"));
    assert!(matches!(
        request.request_type(),
        helix_db::QueryRequestType::Read
    ));

    let response = json!({"document": [{
        "$id": 41,
        "title": "Paper",
        "domain": "ml",
        "source_artifact": -1,
        "chunk_count": 2,
        "next_ord": 2,
        "tail_id": -1,
        "created_at": "t0",
        "updated_at": "t1"
    }]});
    let props = parse_document_props(&response).expect("props parse");
    assert_eq!(props.title, "Paper");
    assert_eq!(props.domain, "ml");
    assert_eq!(props.chunk_count, 2);
    assert_eq!(props.tail_id, None);
    assert!(parse_document_props(&json!({"document": []})).is_none());
}

#[tokio::test]
#[ignore = "needs live HelixDB at http://localhost:6969"]
async fn live_ingest_roundtrip() {
    let cli = test_cli();
    let _id = cli.ingest("The sky is blue.").await.expect("ingest");
}

#[tokio::test]
#[ignore = "needs live HelixDB at http://localhost:6969"]
async fn live_recall_and_reward() {
    let cli = test_cli();
    let results = cli.recall("blue sky", 5).await.expect("recall");
    assert!(results.len() <= 5);
    cli.reward(&[0.5; 8], 1.0).await.expect("explicit reward");
    cli.reward(&[], 1.0).await.expect("fallback reward");
}

#[tokio::test]
#[ignore = "needs live HelixDB at http://localhost:6969"]
async fn live_consolidate_reports() {
    let cli = test_cli();
    let report = cli.consolidate().await.expect("consolidate");
    assert_eq!(report.contradictions_linked, 0);
}

#[tokio::test]
#[ignore = "needs live HelixDB at http://localhost:6969"]
async fn live_stats_counts() {
    let cli = test_cli();
    let stats = cli.stats().await.expect("stats");
    let _ = stats.total_engrams;
}
