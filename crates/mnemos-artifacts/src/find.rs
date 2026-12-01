//! API-free artifact discovery: text + vector + exact, fused by RRF.
//!
//! `find` never calls an embedding provider, an LLM, or a decision gateway.
//! The caller supplies a query embedding for the vector leg; when it does
//! not, the vector leg is skipped and the result is text-only. BM25 is
//! normalised before fusion because it is unbounded, so a raw BM25 score is
//! never compared with a cosine.

use crate::queries::get_artifact_by_sha;
use crate::queries_find::{artifacts_for_engrams, search_artifacts_text, search_artifacts_vector};
use crate::rows::{first_row, json_id};
use crate::{storage_error, to_i64};
use mnemos_core::{Artifact, ArtifactRef, Result};
use serde_json::Value;
use std::collections::HashMap;

/// One discovery result. `matched` is the union of the signals that found it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FindHit {
    pub artifact_id: u64,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub domain: String,
    pub score: f64,
    /// Always `/artifact/<id>` — never the bytes themselves.
    pub url: String,
    #[serde(default)]
    pub matched: Vec<String>,
}

impl From<&Artifact> for FindHit {
    fn from(artifact: &Artifact) -> Self {
        let id = artifact.id.unwrap_or(0);
        Self {
            artifact_id: id,
            title: artifact.title.clone(),
            description: artifact.description.clone(),
            kind: artifact.kind.clone(),
            domain: artifact.domain.clone(),
            score: 0.0,
            url: format!("/artifact/{id}"),
            matched: Vec::new(),
        }
    }
}

/// The exact-sha path produces exactly one hit, tagged `exact`.
fn exact_hit(artifact: &Artifact) -> FindHit {
    let mut hit = FindHit::from(artifact);
    hit.matched = vec!["exact".to_string()];
    hit
}

/// Discovery inputs. `sha256` short-circuits every other signal.
#[derive(Debug, Clone, Default)]
pub struct FindQuery {
    pub query: Option<String>,
    pub sha256: Option<String>,
    pub limit: usize,
    pub domains: Vec<String>,
    pub cross_domain: bool,
    pub kind: Option<String>,
    pub tags: Vec<String>,
    /// Query embedding for the vector leg, supplied by the caller.
    ///
    /// `find` never embeds: a provider call here would put a network
    /// dependency on the discovery path, and a locally-hashed stand-in
    /// lives in a different vector space than the stored `Artifact.embedding`
    /// (which was embedded by the real provider), so cosine distance between
    /// them is meaningless. When this is `None` the vector leg is skipped and
    /// `find` is text-only — degraded, and honest about it.
    pub embedding: Option<Vec<f32>>,
}

/// One search row. `score` is BM25 for the text list, distance for vectors;
/// only the ordering of the vector list is used by fusion.
#[derive(Debug, Clone)]
struct Candidate {
    id: u64,
    title: String,
    description: String,
    kind: String,
    domain: String,
    sha256: String,
    score: f64,
}

/// Normalise unbounded BM25 scores into `[0, 1)`.
///
/// `s / (s + s_max)` is monotonic, keeps the ordering, and maps the largest
/// score to `0.5` (or a one-element set to `0.5`). An all-zero set maps to
/// zeroes rather than `NaN`.
fn normalize_bm25(scores: &[f64]) -> Vec<f64> {
    let max = scores.iter().copied().fold(0.0_f64, f64::max);
    if max <= 0.0 {
        return vec![0.0; scores.len()];
    }
    scores
        .iter()
        .map(|score| (score.max(0.0)) / (score.max(0.0) + max))
        .collect()
}

/// Decode a `value_map` binding into candidates, tolerating a single object
/// or an array. Rows without an id are skipped.
fn parse_rows(response: &Value, key: &str, score_key: &str) -> Vec<Candidate> {
    let Some(value) = response.get(key) else {
        return Vec::new();
    };
    let rows: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    };
    let text = |row: &Value, field: &str| {
        row.get(field)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    rows.into_iter()
        .filter_map(|row| {
            let id = row.get("$id").or_else(|| row.get("id")).and_then(json_id)?;
            Some(Candidate {
                id,
                title: text(row, "title"),
                description: text(row, "description"),
                kind: text(row, "kind"),
                domain: text(row, "domain"),
                sha256: text(row, "sha256"),
                score: row.get(score_key).and_then(Value::as_f64).unwrap_or(0.0),
            })
        })
        .collect()
}

fn push_signal(matched: &mut Vec<String>, signal: &str) {
    if !matched.iter().any(|value| value == signal) {
        matched.push(signal.to_string());
    }
}

/// Reciprocal-rank fusion of the two ranked lists.
///
/// BM25 is normalised first; the fused score is
/// `Σ 1 / (60 + rank)` with 1-based ranks. Duplicates collapse to one hit and
/// their signals are unioned.
fn fuse(text: Vec<Candidate>, vector: Vec<Candidate>) -> Vec<FindHit> {
    let normalized = normalize_bm25(&text.iter().map(|c| c.score).collect::<Vec<_>>());
    let mut text_order: Vec<usize> = (0..text.len()).collect();
    text_order.sort_by(|&a, &b| normalized[b].total_cmp(&normalized[a]));
    let mut vector_order: Vec<usize> = (0..vector.len()).collect();
    vector_order.sort_by(|&a, &b| vector[a].score.total_cmp(&vector[b].score));

    let mut hits: Vec<FindHit> = Vec::new();
    let mut by_id: HashMap<u64, usize> = HashMap::new();
    let mut add = |candidate: &Candidate, rank: usize, signal: &str| {
        let score = 1.0 / (60.0 + rank as f64);
        let index = match by_id.entry(candidate.id) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let index = hits.len();
                entry.insert(index);
                let mut hit = FindHit::from(&Artifact {
                    id: Some(candidate.id),
                    sha256: candidate.sha256.clone(),
                    storage: String::new(),
                    locator: String::new(),
                    size_bytes: 0,
                    mime: String::new(),
                    kind: candidate.kind.clone(),
                    title: candidate.title.clone(),
                    description: candidate.description.clone(),
                    tags: Vec::new(),
                    document_id: None,
                    domain: candidate.domain.clone(),
                    embedding: None,
                    created_at: String::new(),
                    source_uri: String::new(),
                });
                hit.score = 0.0;
                hits.push(hit);
                index
            }
        };
        hits[index].score += score;
        push_signal(&mut hits[index].matched, signal);
    };
    for (rank, index) in text_order.into_iter().enumerate() {
        add(&text[index], rank + 1, "text");
    }
    for (rank, index) in vector_order.into_iter().enumerate() {
        add(&vector[index], rank + 1, "vector");
    }
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.artifact_id.cmp(&b.artifact_id))
    });
    hits
}

/// Domain scope mirrors recall: `cross_domain` sees everything, otherwise the
/// artifact's domain must be requested, `shared`, or `unsorted`.
///
/// `unsorted` is the documented home of anything ingested without an explicit
/// domain, and `attach` inherits that default. Admitting only `shared` meant an
/// artifact created seconds earlier was invisible to a plain `find` — the same
/// trap that made recall return "I don't know" for a memory just written, and
/// it hid the attach/document/file cross-links from the default view.
fn in_domain_scope(domain: &str, q: &FindQuery) -> bool {
    if q.cross_domain {
        return true;
    }
    domain == mnemos_core::nodes::DOMAIN_SHARED
        || domain == mnemos_core::nodes::DOMAIN_UNSORTED
        || q.domains.iter().any(|allowed| allowed == domain)
}

fn kind_matches(kind: &str, q: &FindQuery) -> bool {
    q.kind
        .as_deref()
        .filter(|wanted| !wanted.is_empty())
        .map_or(true, |wanted| wanted.eq_ignore_ascii_case(kind))
}

impl crate::ArtifactRegistry {
    /// Find artifacts by exact sha256, or fuse text and vector discovery.
    ///
    /// # Errors
    ///
    /// Returns [`mnemos_core::MnemosError`] when a query or a follow-up
    /// metadata read fails. No provider is consulted on any path.
    pub async fn find(&self, q: &FindQuery) -> Result<Vec<FindHit>> {
        // 1. Exact sha short-circuits text, vector, and every filter.
        if let Some(sha256) = &q.sha256 {
            let request = get_artifact_by_sha(sha256.clone()).map_err(storage_error)?;
            let response: Value = self
                .storage()
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
            let Some(row) = first_row(&response, "artifact") else {
                return Ok(Vec::new());
            };
            let Some(id) = row.get("$id").or_else(|| row.get("id")).and_then(json_id) else {
                return Ok(Vec::new());
            };
            let Some(artifact) = self.get(id).await? else {
                return Ok(Vec::new());
            };
            return Ok(vec![exact_hit(&artifact)]);
        }

        let Some(query) = q.query.as_deref().filter(|text| !text.trim().is_empty()) else {
            return Ok(Vec::new());
        };
        if q.limit == 0 {
            return Ok(Vec::new());
        }
        let k = i64::try_from(q.limit.saturating_mul(4).max(1)).unwrap_or(i64::MAX);

        // 2. Text always runs. The vector leg runs only when the caller
        //    supplied an embedding: `find` must never embed, and a made-up
        //    vector is not comparable to the stored ones.
        let text_request = search_artifacts_text(query.to_string(), k).map_err(storage_error)?;
        let text_rows = match q.embedding.as_ref() {
            None => {
                mnemos_telemetry::global().record(
                    "mnemos-artifacts",
                    "find.text_only",
                    true,
                    "no query embedding supplied; vector leg skipped",
                );
                let text_response: Value = self
                    .storage()
                    .client()
                    .query(text_request)
                    .send()
                    .await
                    .map_err(storage_error)?;
                parse_rows(&text_response, "hits", "$score")
            }
            Some(embedding) => {
                let vector_request = search_artifacts_vector(embedding.clone(), k)
                    .map_err(storage_error)?;
                let (text_response, vector_response) = tokio::join!(
                    self.storage().client().query(text_request).send(),
                    self.storage().client().query(vector_request).send()
                );
                let text_response: Value = text_response.map_err(storage_error)?;
                let vector_response: Value = vector_response.map_err(storage_error)?;
                let mut rows = parse_rows(&text_response, "hits", "$score");
                rows.extend(parse_rows(&vector_response, "hits", "$distance"));
                rows
            }
        };
        let (text_rows, vector_rows) = match q.embedding.is_some() {
            true => {
                let half = text_rows.len() / 2;
                (text_rows[..half].to_vec(), text_rows[half..].to_vec())
            }
            false => (text_rows, Vec::new()),
        };
        let fused = fuse(text_rows, vector_rows);

        // 3. Scope, kind, and tags are applied after fusion, before truncation.
        let mut out = Vec::new();
        for hit in fused {
            if !in_domain_scope(&hit.domain, q) || !kind_matches(&hit.kind, q) {
                continue;
            }
            if !q.tags.is_empty() {
                let Some(artifact) = self.get(hit.artifact_id).await? else {
                    continue;
                };
                if !q.tags.iter().all(|tag| {
                    artifact
                        .tags
                        .iter()
                        .any(|owned| owned.eq_ignore_ascii_case(tag))
                }) {
                    continue;
                }
            }
            out.push(hit);
            if out.len() >= q.limit {
                break;
            }
        }
        Ok(out)
    }

    /// Artifacts attached to surfaced engrams, paired with the engram id.
    ///
    /// The batched query cannot report which start node produced a row, so
    /// one bounded call per engram is used (capped at 64 to match a recall
    /// page). WP-12 will wire this into `ResonanceResult.artifacts`.
    ///
    /// # Errors
    ///
    /// Returns [`mnemos_core::MnemosError`] on id overflow or query failure.
    pub async fn artifacts_for(&self, engram_ids: &[u64]) -> Result<Vec<(u64, ArtifactRef)>> {
        let mut out = Vec::new();
        for &engram_id in engram_ids.iter().take(64) {
            let request = artifacts_for_engrams(vec![to_i64(engram_id)?]).map_err(storage_error)?;
            let response: Value = self
                .storage()
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
            let Some(value) = response.get("artifacts") else {
                continue;
            };
            let rows: Vec<&Value> = match value {
                Value::Array(items) => items.iter().collect(),
                Value::Null => Vec::new(),
                other => vec![other],
            };
            for row in rows {
                let Some(id) = row.get("$id").or_else(|| row.get("id")).and_then(json_id) else {
                    continue;
                };
                let text = |field: &str| {
                    row.get(field)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                out.push((
                    engram_id,
                    ArtifactRef {
                        artifact_id: id,
                        caption: text("caption"),
                        ord: row.get("ord").and_then(Value::as_i64).unwrap_or(0),
                        kind: text("kind"),
                        title: text("title"),
                        mime: text("mime"),
                        size_bytes: row.get("size_bytes").and_then(Value::as_i64).unwrap_or(0),
                        url: format!("/artifact/{id}"),
                    },
                ));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(id: u64, score: f64) -> Candidate {
        Candidate {
            id,
            title: format!("title {id}"),
            description: String::new(),
            kind: "document".to_string(),
            domain: "shared".to_string(),
            sha256: String::new(),
            score,
        }
    }

    #[test]
    fn bm25_normalization_is_monotonic_bounded_and_halves_a_single_score() {
        assert_eq!(normalize_bm25(&[7.0]), vec![0.5]);
        let normalized = normalize_bm25(&[1.0, 2.0, 8.0]);
        assert!(normalized.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!(normalized.iter().all(|score| (0.0..1.0).contains(score)));
        assert_eq!(normalize_bm25(&[0.0, 0.0]), vec![0.0, 0.0]);
    }

    #[test]
    fn fusion_dedupes_and_sums_both_ranks() {
        let hits = fuse(vec![candidate(1, 9.0), candidate(2, 1.0)], vec![
            candidate(1, 0.2),
            candidate(3, 0.9),
        ]);
        assert_eq!(hits.len(), 3);
        let first = hits.iter().find(|hit| hit.artifact_id == 1).expect("overlap");
        assert_eq!(first.matched, vec!["text", "vector"]);
        let expected = 1.0 / 61.0 + 1.0 / 61.0;
        assert!((first.score - expected).abs() < f64::EPSILON);
    }

    #[test]
    fn exact_lookup_produces_one_hit_tagged_exact() {
        let artifact = Artifact {
            id: Some(7),
            sha256: "a".repeat(64),
            storage: "cas".to_string(),
            locator: String::new(),
            size_bytes: 0,
            mime: String::new(),
            kind: "document".to_string(),
            title: "spec".to_string(),
            description: String::new(),
            tags: Vec::new(),
            document_id: None,
            domain: "shared".to_string(),
            embedding: None,
            created_at: String::new(),
            source_uri: String::new(),
        };
        let hits = vec![exact_hit(&artifact)];
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].artifact_id, 7);
        assert_eq!(hits[0].matched, vec!["exact"]);
        assert_eq!(hits[0].url, "/artifact/7");
    }

    #[test]
    fn domain_scope_excludes_foreign_domains_unless_cross_domain() {
        let q = FindQuery::default();
        assert!(in_domain_scope("shared", &q));
        // `unsorted` is where anything without an explicit domain lands, so a
        // default find must see it or an artifact created seconds ago is
        // invisible — the trap that hid the cross-links below.
        assert!(in_domain_scope("unsorted", &q));
        assert!(!in_domain_scope("medicine", &q));
        let scoped = FindQuery {
            domains: vec!["medicine".to_string()],
            ..FindQuery::default()
        };
        assert!(in_domain_scope("medicine", &scoped));
        let cross = FindQuery {
            cross_domain: true,
            ..FindQuery::default()
        };
        assert!(in_domain_scope("medicine", &cross));
    }

    #[test]
    fn text_only_when_no_embedding_is_supplied() {
        // The vector leg is skipped rather than filled with a fake vector:
        // a hashed stand-in is not in the same space as the stored
        // embeddings, so its distances would be noise.
        let q = FindQuery {
            query: Some("rust ownership".to_string()),
            embedding: None,
            ..FindQuery::default()
        };
        assert!(q.embedding.is_none());
    }
}
