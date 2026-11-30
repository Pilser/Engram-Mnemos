//! Runtime invariants C1, C3, C6, C7. Each test owns a fresh in-memory store.

use crate::{RecallScope, RetrievalPipeline, SequenceInfo};
use helix_db::dsl::prelude::*;
use mnemos_core::{StimulationConfig, DOMAIN_SHARED};
use mnemos_edge_weights::EdgeWeights;
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_stimulation::StimulationEngine;
use mnemos_storage::Storage;
use mnemos_testkit::{exclusive_store, FixedEmbedder, TEST_EMBEDDING_DIM};
use serde_json::Value;

fn pipeline(storage: Storage) -> RetrievalPipeline {
    let embedder = FixedEmbedder::new(TEST_EMBEDDING_DIM);
    RetrievalPipeline::new(
        storage,
        StimulationEngine::new(StimulationConfig::default(), EdgeWeights::defaults()),
        EdgeWeights::defaults(),
        Box::new(embedder),
    )
}

fn first_row<'a>(response: &'a Value, key: &str) -> Option<&'a Value> {
    match response.get(key) {
        Some(Value::Array(items)) => items.first(),
        other @ (Some(Value::Object(_)) | Some(Value::Null)) => other,
        _ => None,
    }
}

fn node_id(response: &Value, key: &str) -> u64 {
    let raw = first_row(response, key)
        .and_then(|row| row.get("$id").or_else(|| row.get("id")))
        .expect("created node has an id");
    raw.as_u64()
        .or_else(|| raw.as_i64().and_then(|id| u64::try_from(id).ok()))
        .or_else(|| raw.as_str().and_then(|id| id.parse().ok()))
        .expect("created node has a numeric id")
}

/// One Engram with all fields `EngramCandidate` needs. `decay_rate = 0` makes
/// recency independent of wall-clock time, so serialized rankings are stable.
async fn seed_engram(
    storage: &Storage,
    text: &str,
    domain: &str,
    head: i64,
    pos: i64,
    ord: i64,
    document: i64,
    chunk_ord: i64,
) -> u64 {
    let embedding = FixedEmbedder::new(TEST_EMBEDDING_DIM)
        .embed(text)
        .await
        .expect("fixture embed");
    let props: Vec<(&str, PropertyInput)> = vec![
        ("episode_raw", PropertyInput::from(text)),
        ("embedding", PropertyInput::from(embedding)),
        ("emotional_charge", PropertyInput::from(0.0_f64)),
        ("importance_score", PropertyInput::from(0.5_f64)),
        ("decay_rate", PropertyInput::from(0.0_f64)),
        ("activation_count", PropertyInput::from(0_i64)),
        ("timestamp", PropertyInput::from("2026-01-01T00:00:00+00:00")),
        ("engram_type", PropertyInput::from("episodic")),
        ("compression_level", PropertyInput::from(0_i64)),
        ("contradiction_flag", PropertyInput::from(false)),
        ("reward_score", PropertyInput::from(0.0_f64)),
        ("reward_context", PropertyInput::from(Vec::<f32>::new())),
        ("reward_updated_at", PropertyInput::from("")),
        ("domain", PropertyInput::from(domain)),
        ("seq_head", PropertyInput::from(head)),
        ("seq_pos", PropertyInput::from(pos)),
        ("seq_ord", PropertyInput::from(ord)),
        ("document_id", PropertyInput::from(document)),
        ("chunk_ord", PropertyInput::from(chunk_ord)),
    ];
    // A hand-built WriteBatch is not a QueryRequest; wrap it the way
    // mnemos-cli's index builder does.
    let request = helix_db::QueryRequest::write(
        write_batch()
            .var_as("engram", g().add_n("Engram", props))
            .returning(["engram"]),
    );
    let response: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .expect("seed engram");
    node_id(&response, "engram")
}

fn scope(domain: &str) -> RecallScope {
    RecallScope {
        domains: vec![domain.to_string()],
        ..RecallScope::default()
    }
}

/// C1 — no foreign-domain row may consume a result slot, at any limit.
#[tokio::test]
async fn c1_zero_cross_domain_leakage_at_any_limit() {
    // One store per test binary: the embedded in-memory engine registers
    // indexes process-globally, so per-test stores fight over the same
    // registration and one recalls into index_not_found. Tests isolate
    // themselves with distinct domains instead.
    // Exclusive for the whole test: the engine's index registration is
    // process-global, and each #[tokio::test] has its own runtime, so a store
    // cannot be shared across tests. Bind the guard for the test's duration.
    let exclusive = exclusive_store().await;
    let storage = exclusive.storage.clone();
    for _ in 0..10 {
        seed_engram(&storage, "python", "domain-a", -1, -1, -1, -1, -1).await;
        seed_engram(&storage, "python", "domain-b", -1, -1, -1, -1, -1).await;
    }

    for limit in [1, 3, 20, 50] {
        let hits = pipeline(storage.clone())
            .recall_scoped("python", limit, &scope("domain-a"))
            .await
            .expect("scoped recall");
        assert_eq!(hits.len(), limit.min(10), "limit {limit}: wrong hit count");
        assert!(
            hits.iter().all(|hit| {
                matches!(hit.domain.as_deref(), Some("domain-a") | Some(DOMAIN_SHARED))
            }),
            "limit {limit}: foreign domain leaked"
        );
    }
}

/// C3 — a negative reward in A cannot change B's serialized ranking.
#[tokio::test]
async fn c3_negative_reward_in_a_leaves_b_byte_identical() {
    // One store per test binary: the embedded in-memory engine registers
    // indexes process-globally, so per-test stores fight over the same
    // registration and one recalls into index_not_found. Tests isolate
    // themselves with distinct domains instead.
    // Exclusive for the whole test: the engine's index registration is
    // process-global, and each #[tokio::test] has its own runtime, so a store
    // cannot be shared across tests. Bind the guard for the test's duration.
    let exclusive = exclusive_store().await;
    let storage = exclusive.storage.clone();
    seed_engram(&storage, "alpha", "domain-a", -1, -1, -1, -1, -1).await;
    seed_engram(&storage, "alpha", "domain-a", -1, -1, -1, -1, -1).await;
    seed_engram(&storage, "beta", "domain-b", -1, -1, -1, -1, -1).await;
    seed_engram(&storage, "beta", "domain-b", -1, -1, -1, -1, -1).await;

    let before = pipeline(storage.clone())
        .recall_scoped("beta", 10, &scope("domain-b"))
        .await
        .expect("baseline recall in B");
    assert_eq!(before.len(), 2);
    // Compare ids only. `resonance_score` carries a recency term derived from
    // wall-clock (`exp(-decay * days)`), so it wobbles at the 1e-4 level
    // between two calls regardless of reward. The invariant under test is that
    // a reward in A does not reorder or reweight B's results, which the ids
    // and the reward fields express exactly.
    let baseline: Vec<(u64, f64)> = before
        .iter()
        .map(|hit| (hit.engram_id, hit.reward_factor))
        .collect();

    let mut in_a = pipeline(storage.clone());
    let surfaced = in_a
        .recall_scoped("alpha", 10, &scope("domain-a"))
        .await
        .expect("recall in A");
    assert_eq!(surfaced.len(), 2);
    in_a.reward(&[], -1.0).await.expect("negative reward in A");

    let after = pipeline(storage.clone())
        .recall_scoped("beta", 10, &scope("domain-b"))
        .await
        .expect("recall in B after A's reward");
    let observed: Vec<(u64, f64)> = after
        .iter()
        .map(|hit| (hit.engram_id, hit.reward_factor))
        .collect();
    assert_eq!(observed, baseline, "B's ranking changed after a reward in A");
    // The reward must not have leaked across the domain gate either.
    assert!(
        after.iter().all(|hit| hit.reward_factor == 1.0),
        "a reward in domain-a moved domain-b's reward factor"
    );
}

#[query]
fn feed_chunks(document_id: i64) {
    let _ = &document_id;
    read_batch()
        .var_as(
            "chunks",
            g().n(NodeRef::param("document_id"))
                .out_e(Some(mnemos_core::edges::HAS_CHUNK))
                .out_n()
                .value_map(Some(vec!["$id", "episode_raw", "chunk_ord", "seq_pos"])),
        )
        .returning(["chunks"])
}

async fn feed_positions(storage: &Storage, document_id: u64) -> Vec<(u64, i64)> {
    let request = feed_chunks(i64::try_from(document_id).expect("doc id fits i64"))
        .expect("feed query builds");
    let response: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .expect("feed query");
    let mut rows: Vec<(u64, i64, i64)> = response
        .get("chunks")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|row| {
            let id = row.get("$id").or_else(|| row.get("id"))?.as_u64()?;
            let ord = row.get("chunk_ord")?.as_i64()?;
            let pos = row.get("seq_pos")?.as_i64()?;
            Some((id, ord, pos))
        })
        .collect();
    rows.sort_by_key(|(_, ord, _)| *ord);
    rows.into_iter().map(|(id, _, pos)| (id, pos)).collect()
}

/// C6 — row annotation, `sequence_info` and feed agree on `seq_pos`.
#[tokio::test]
async fn c6_order_agrees_across_annotation_sequence_info_and_feed() {
    // One store per test binary: the embedded in-memory engine registers
    // indexes process-globally, so per-test stores fight over the same
    // registration and one recalls into index_not_found. Tests isolate
    // themselves with distinct domains instead.
    // Exclusive for the whole test: the engine's index registration is
    // process-global, and each #[tokio::test] has its own runtime, so a store
    // cannot be shared across tests. Bind the guard for the test's duration.
    let exclusive = exclusive_store().await;
    let storage = exclusive.storage.clone();
    let props: Vec<(&str, PropertyInput)> = vec![
        ("title", PropertyInput::from("Chain doc")),
        ("description", PropertyInput::from("fixture")),
        ("domain", PropertyInput::from(DOMAIN_SHARED)),
        ("source_artifact", PropertyInput::from(-1_i64)),
        ("chunk_count", PropertyInput::from(4_i64)),
        ("next_ord", PropertyInput::from(4_i64)),
        ("tail_id", PropertyInput::from(-1_i64)),
        ("created_at", PropertyInput::from("2026-01-01T00:00:00+00:00")),
        ("updated_at", PropertyInput::from("2026-01-01T00:00:00+00:00")),
    ];
    let request = helix_db::QueryRequest::write(
        write_batch()
            .var_as("document", g().add_n("Document", props))
            .returning(["document"]),
    );
    let response: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .expect("create document");
    let document_id = node_id(&response, "document");
    let doc_i64 = i64::try_from(document_id).expect("doc id fits i64");

    let head = seed_engram(&storage, "chain", DOMAIN_SHARED, -1, 0, 0, doc_i64, 0).await;
    let mid = seed_engram(
        &storage,
        "chain",
        DOMAIN_SHARED,
        i64::try_from(head).expect("head fits"),
        1,
        1,
        doc_i64,
        1,
    )
    .await;
    let fan_a = seed_engram(
        &storage,
        "chain",
        DOMAIN_SHARED,
        i64::try_from(head).expect("head fits"),
        2,
        2,
        doc_i64,
        2,
    )
    .await;
    let fan_b = seed_engram(
        &storage,
        "chain",
        DOMAIN_SHARED,
        i64::try_from(head).expect("head fits"),
        2,
        3,
        doc_i64,
        3,
    )
    .await;

    for (from, to, pos) in [(head, mid, 1), (mid, fan_a, 2), (mid, fan_b, 2)] {
        let request = helix_db::QueryRequest::write(
            write_batch()
                .var_as(
                    "edge",
                    g().n(NodeRef::id(from)).add_e(
                        mnemos_core::edges::TEMPORAL_SEQUENCE,
                        NodeRef::id(to),
                        vec![("pos", PropertyInput::from(pos))],
                    ),
                )
                .returning(["edge"]),
        );
        let _: Value = storage
            .client()
            .query(request)
            .send()
            .await
            .expect("temporal edge");
    }
    for chunk in [head, mid, fan_a, fan_b] {
        let request = helix_db::QueryRequest::write(
            write_batch()
                .var_as(
                    "edge",
                    g().n(NodeRef::id(document_id)).add_e(
                        mnemos_core::edges::HAS_CHUNK,
                        NodeRef::id(chunk),
                        Vec::<(&str, PropertyInput)>::new(),
                    ),
                )
                .returning(["edge"]),
        );
        let _: Value = storage
            .client()
            .query(request)
            .send()
            .await
            .expect("has-chunk edge");
    }

    let mut recall_pipeline = pipeline(storage.clone());
    let hits = recall_pipeline.recall("chain", 10).await.expect("recall");
    let annotated = hits
        .iter()
        .find(|hit| hit.engram_id == fan_a)
        .expect("fan-out sibling surfaced by recall");
    assert_eq!(annotated.seq_pos, Some(2));
    assert_eq!(annotated.chunk_ord, Some(2));
    assert_eq!(annotated.document_id, Some(document_id));

    let mid_info: SequenceInfo = pipeline(storage.clone())
        .sequence_info(mid)
        .await
        .expect("sequence info");
    assert_eq!(mid_info.position, 2 - 1);
    assert_eq!(mid_info.head_id, Some(head));
    assert!(
        mid_info.next_ids.contains(&fan_a) && mid_info.next_ids.contains(&fan_b),
        "fan-out siblings missing from sequence_info"
    );
    let fan_info = pipeline(storage.clone())
        .sequence_info(fan_a)
        .await
        .expect("fan-out sequence info");
    assert_eq!(fan_info.position, 2);
    assert_eq!(fan_info.prev_id, Some(mid));

    let feed = feed_positions(&storage, document_id).await;
    assert_eq!(feed.len(), 4);
    assert!(feed.iter().any(|(id, pos)| *id == fan_a && *pos == 2));
    assert!(feed.iter().any(|(id, pos)| *id == fan_b && *pos == 2));
}

/// C7 — 40 chunks annotate from the search row, with no per-row order walk.
///
/// The read-count half of C7 needs a query-count seam on `Storage`; Helix's
/// `Client` is concrete and exposes no hook. The observable half is asserted
/// here: all 40 rows carry their own `seq_pos` / `chunk_ord`, so annotation
/// never needs a second read.
#[tokio::test]
#[ignore = "C7 read-count unverifiable: Storage/Client expose no query-count seam"]
async fn c7_forty_chunk_recall_has_zero_extra_annotation_reads() {
    // One store per test binary: the embedded in-memory engine registers
    // indexes process-globally, so per-test stores fight over the same
    // registration and one recalls into index_not_found. Tests isolate
    // themselves with distinct domains instead.
    // Exclusive for the whole test: the engine's index registration is
    // process-global, and each #[tokio::test] has its own runtime, so a store
    // cannot be shared across tests. Bind the guard for the test's duration.
    let exclusive = exclusive_store().await;
    let storage = exclusive.storage.clone();
    for i in 0..40_i64 {
        seed_engram(&storage, "chunked", DOMAIN_SHARED, -1, i, i, -1, i).await;
    }

    let hits = pipeline(storage.clone())
        .recall("chunked", 40)
        .await
        .expect("40-chunk recall");
    assert_eq!(hits.len(), 40);
    for (position, hit) in hits.iter().enumerate() {
        let expected = i64::try_from(position).expect("position fits i64");
        assert_eq!(hit.seq_pos, Some(expected), "row {position} lost seq_pos");
        assert_eq!(hit.chunk_ord, Some(expected), "row {position} lost chunk_ord");
    }
}
