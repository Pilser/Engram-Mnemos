//! Runtime invariants C2 and C8. Each test owns a fresh in-memory store.

use crate::IngestionPipeline;
use async_trait::async_trait;
use helix_db::dsl::prelude::*;
use mnemos_core::{ExtractedConcept, Result, DOMAIN_UNSORTED};
use mnemos_ml_trait::{ConceptExtractor, EmotionalTagger, ImportanceScorer};
use mnemos_storage::Storage;
use mnemos_testkit::{exclusive_store, FixedEmbedder, TEST_EMBEDDING_DIM};
use serde_json::Value;

struct FixedTagger;
struct FixedScorer;
struct FixedExtractor;

#[async_trait]
impl EmotionalTagger for FixedTagger {
    async fn tag(&self, _text: &str) -> Result<f64> {
        Ok(0.0)
    }
}

#[async_trait]
impl ImportanceScorer for FixedScorer {
    async fn score(&self, _text: &str) -> Result<f64> {
        Ok(0.5)
    }
}

#[async_trait]
impl ConceptExtractor for FixedExtractor {
    async fn extract(&self, _text: &str) -> Result<Vec<ExtractedConcept>> {
        Ok(vec![ExtractedConcept {
            name: "Python".to_string(),
            confidence: 0.9,
        }])
    }
}

fn pipeline(storage: Storage) -> IngestionPipeline {
    IngestionPipeline::new(
        Box::new(FixedTagger),
        Box::new(FixedScorer),
        Box::new(FixedExtractor),
        Box::new(FixedEmbedder::new(TEST_EMBEDDING_DIM)),
        storage,
    )
}

fn rows<'a>(response: &'a Value, key: &str) -> &'a [Value] {
    match response.get(key) {
        Some(Value::Array(items)) => items.as_slice(),
        Some(row @ Value::Object(_)) => std::slice::from_ref(row),
        _ => &[],
    }
}

/// C2 — one `Concept` per `(domain, name)`, with independent source counts.
#[tokio::test]
async fn c2_same_concept_name_in_two_domains_creates_two_nodes() {
    // Exclusive for the whole test: the engine's index registration is
    // process-global, and each #[tokio::test] has its own runtime, so a store
    // cannot be shared across tests. Bind the guard for the test's duration.
    let exclusive = exclusive_store().await;
    let storage = exclusive.storage.clone();
    let ingestion = pipeline(storage.clone());
    let first = ingestion
        .ingest_with_domain("python is a language", mnemos_core::EngramType::Semantic, Some("a".into()))
        .await
        .expect("ingest in domain a");
    let second = ingestion
        .ingest_with_domain("python is a language", mnemos_core::EngramType::Semantic, Some("b".into()))
        .await
        .expect("ingest in domain b");
    assert_ne!(first, second);

    let request = helix_db::QueryRequest::read(
        read_batch()
            .var_as(
                "concepts",
                g().n_with_label_where("Concept", Predicate::eq("name", "Python"))
                    .value_map(Some(vec!["$id", "name", "domain", "source_count"])),
            )
            .returning(["concepts"]),
    );
    let response: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .expect("concept lookup");
    let found = rows(&response, "concepts");
    assert_eq!(found.len(), 2, "one Python concept per domain");

    let mut counts = std::collections::BTreeMap::new();
    for row in found {
        let domain = row.get("domain").and_then(Value::as_str).expect("domain");
        let count = row.get("source_count").and_then(Value::as_i64).expect("count");
        assert!(counts.insert(domain, count).is_none(), "duplicate domain {domain}");
    }
    assert_eq!(counts.get("a"), Some(&1));
    assert_eq!(counts.get("b"), Some(&1));
}

#[query]
fn get_engram_row(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "engram",
            g().n(NodeRef::param("engram_id"))
                .value_map(Some(vec!["$id", "episode_raw", "domain"])),
        )
        .returning(["engram"])
}

async fn episode_raw(storage: &Storage, id: u64) -> String {
    let request = get_engram_row(i64::try_from(id).expect("id fits i64")).expect("query builds");
    let response: Value = storage
        .client()
        .query(request)
        .send()
        .await
        .expect("read engram");
    rows(&response, "engram")
        .first()
        .and_then(|row| row.get("episode_raw"))
        .and_then(Value::as_str)
        .expect("stored episode_raw")
        .to_string()
}

/// C8 — a duplicate ingest never rewrites the first engram's raw episode.
///
/// Full dedupe (one Engram plus a `Reinforces` edge) is not implemented yet;
/// this pins the non-destructive half without asserting a stub.
#[tokio::test]
async fn c8_dedupe_is_non_destructive() {
    // Exclusive for the whole test: the engine's index registration is
    // process-global, and each #[tokio::test] has its own runtime, so a store
    // cannot be shared across tests. Bind the guard for the test's duration.
    let exclusive = exclusive_store().await;
    let storage = exclusive.storage.clone();
    let ingestion = pipeline(storage.clone());
    let text = "dedupe must not overwrite raw text";
    let first = ingestion
        .ingest_with_domain(text, mnemos_core::EngramType::Episodic, Some(DOMAIN_UNSORTED.into()))
        .await
        .expect("first ingest");
    let before = episode_raw(&storage, first).await;
    assert_eq!(before, text);

    let second = ingestion
        .ingest_with_domain(text, mnemos_core::EngramType::Episodic, Some(DOMAIN_UNSORTED.into()))
        .await
        .expect("duplicate ingest");

    assert_eq!(episode_raw(&storage, first).await, before, "episode_raw was rewritten");
    assert_eq!(episode_raw(&storage, second).await, text);
}
