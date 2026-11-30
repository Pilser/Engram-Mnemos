//! Contradiction scan: embedding prefilter, batched decision, prose last.
//!
//! The emotional-sign gate is gone — opposite emotional tone is not evidence
//! of a contradiction. Only the cosine similarity cutoff remains as a free,
//! arithmetic prefilter. The gateway decides which pairs contradict; the LLM
//! writes an explanation only for accepted pairs.

use crate::decision::{self, EXPLAIN_THRESHOLD};
use crate::queries::{connect_contradicts_edge, engrams_recalling_concept, set_contradiction_flag};
use crate::{extract_json, node_param, response_rows, ContradictionDetector, ContradictionVerdict};
use mnemos_core::{cosine_similarity, EngramId, MnemosError, Result};
use mnemos_llm_trait::LlmProvider;
use mnemos_storage::Storage;
use serde::Deserialize;

/// Cost guard: pairs grow ~N² with engrams per concept, so verify at most this
/// many per scan. The remainder are deferred (and reported), not dropped.
pub(crate) const MAX_VERIFY_PAIRS_PER_SCAN: usize = 10;

/// How many candidate pairs a scan leaves for the next cycle.
pub(crate) fn deferred_count(candidates: usize, max: usize) -> usize {
    candidates.saturating_sub(max)
}

/// One engram row from `engrams_recalling_concept` (tolerant: missing
/// properties default so partially projected rows still decode).
#[derive(Debug, Clone, Deserialize)]
struct EngramRow {
    #[serde(rename = "$id")]
    id: EngramId,
    #[serde(default)]
    episode_raw: String,
    #[serde(default)]
    emotional_charge: f64,
    #[serde(default)]
    embedding: Vec<f32>,
}

impl ContradictionDetector {
    /// Pure embedding pre-filter: `Some(cosine_sim)` iff the embeddings'
    /// cosine similarity exceeds [`crate::SIMILARITY_THRESHOLD`]; else `None`.
    ///
    /// The emotional-charge arguments are kept for API compatibility with
    /// `mnemos-mcp-protocol` but are deliberately ignored: two positive
    /// statements can contradict as readily as a positive/negative pair.
    #[must_use]
    pub fn embedding_candidate(
        _a_emo: f64,
        a_emb: &[f32],
        _b_emo: f64,
        b_emb: &[f32],
    ) -> Option<f64> {
        let sim = cosine_similarity(a_emb, b_emb);
        if sim <= crate::SIMILARITY_THRESHOLD {
            return None;
        }
        Some(sim)
    }

    /// Legacy per-pair LLM verification (today's behaviour). Kept as the
    /// degraded path: when the gateway is unavailable, a scan is no worse
    /// than it was before decisions existed.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when the LLM call fails or neither attempt
    /// yields parseable `{"contradicts", "explanation"}` JSON.
    pub async fn verify_pair(&self, text_a: &str, text_b: &str) -> Result<ContradictionVerdict> {
        let base = format!(
            "Compare these two statements. Do they contradict each other \
             about the same specific topic, or are they about different aspects? \
             Return JSON: {{\"contradicts\": true/false, \"explanation\": \"why or why not\"}}\n\n\
             Statement A: {text_a}\n\
             Statement B: {text_b}",
        );
        let mut prompt = base.clone();
        let mut last_err = String::new();
        for attempt in 1..=2 {
            let raw = self.llm.chat(&prompt).await?;
            match serde_json::from_str::<ContradictionVerdict>(extract_json(&raw)) {
                Ok(verdict) => return Ok(verdict),
                Err(e) => {
                    last_err = e.to_string();
                    mnemos_telemetry::global().record(
                        "mnemos-contradiction",
                        "verify_pair",
                        false,
                        &format!("attempt {attempt} parse failed: {last_err}"),
                    );
                    prompt = format!(
                        "{base}\n\nYour previous response was not valid JSON ({last_err}). \
                         Reply with ONLY a JSON object like \
                         {{\"contradicts\": true, \"explanation\": \"...\"}} and no other text.\n\
                         Previous response:\n{raw}"
                    );
                }
            }
        }
        Err(MnemosError::Llm(format!(
            "verify_pair: no parseable verdict after 2 attempts: {last_err}"
        )))
    }

    /// Prose only: the decision has already accepted the pair. A parse failure
    /// is not fatal — the edge is still written, with an empty explanation.
    async fn explain_pair(&self, text_a: &str, text_b: &str) -> String {
        let prompt = format!(
            "These two statements contradict each other. Write one short sentence \
             explaining why.\nStatement A: {text_a}\nStatement B: {text_b}\n\
             Return JSON: {{\"explanation\": \"why\"}}"
        );
        let raw = match self.llm.chat(&prompt).await {
            Ok(raw) => raw,
            Err(e) => {
                mnemos_telemetry::global().record(
                    "mnemos-contradiction",
                    "explain_pair",
                    false,
                    &e.to_string(),
                );
                return String::new();
            }
        };
        match serde_json::from_str::<serde_json::Value>(extract_json(&raw)) {
            Ok(value) => value
                .get("explanation")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            Err(_) => {
                mnemos_telemetry::global().record(
                    "mnemos-contradiction",
                    "explain_pair.parse",
                    false,
                    "no parseable explanation in LLM reply",
                );
                String::new()
            }
        }
    }

    /// Scan one concept for contradictions (hybrid pipeline).
    ///
    /// Fetches engrams recalling `concept_id`, applies the embedding
    /// prefilter pairwise, decides with one batched gateway call (falling back
    /// to [`Self::verify_pair`] when unavailable), then writes a `Contradicts`
    /// edge plus `contradiction_flag = true` for every confirmed pair. The
    /// number of pairs deferred by the cost guard is reported via telemetry
    /// (`mnemos-contradiction` / `contradiction.deferred`).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when id conversion, query building,
    /// or any HelixDB request fails. Per-pair LLM failures are recorded and
    /// skipped, never aborted.
    pub async fn scan_concept(
        &self,
        storage: &Storage,
        concept_id: u64,
    ) -> Result<Vec<(EngramId, EngramId)>> {
        let request = engrams_recalling_concept(node_param(concept_id)?)
            .map_err(|e| MnemosError::Storage(format!("build engrams_recalling_concept: {e}")))?;
        let response: serde_json::Value = storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(format!("engrams_recalling_concept: {e}")))?;
        let rows: Vec<EngramRow> = response_rows(&response, "engrams");

        // Step 1: embedding prefilter (fast, free) — similarity only.
        let mut candidate_pairs: Vec<(usize, usize)> = Vec::new();
        for i in 0..rows.len() {
            for j in (i + 1)..rows.len() {
                if Self::embedding_candidate(
                    rows[i].emotional_charge,
                    &rows[i].embedding,
                    rows[j].emotional_charge,
                    &rows[j].embedding,
                )
                .is_some()
                {
                    candidate_pairs.push((i, j));
                }
            }
        }
        let candidate_count = candidate_pairs.len();

        // Cost guard: verify at most the first MAX_VERIFY_PAIRS_PER_SCAN pairs.
        let deferred = deferred_count(candidate_count, MAX_VERIFY_PAIRS_PER_SCAN);
        candidate_pairs.truncate(MAX_VERIFY_PAIRS_PER_SCAN);
        if deferred > 0 {
            mnemos_telemetry::global().record(
                "mnemos-contradiction",
                "contradiction.deferred",
                true,
                &format!(
                    "deferred={deferred} candidates={candidate_count} max={MAX_VERIFY_PAIRS_PER_SCAN}"
                ),
            );
        }

        // Step 2: decision first. One batched call for every pair; prose only
        // for pairs whose verified probability clears EXPLAIN_THRESHOLD.
        let mut accepted: Vec<(usize, Option<String>)> = Vec::new();
        let mut used_decision = false;
        if let Some(gateway) = &self.gateway {
            let pair_texts: Vec<(&str, &str)> = candidate_pairs
                .iter()
                .map(|(i, j)| (rows[*i].episode_raw.as_str(), rows[*j].episode_raw.as_str()))
                .collect();
            let decisions = decision::decide(gateway, &pair_texts).await;
            if decisions.degraded {
                mnemos_telemetry::global().record(
                    "mnemos-contradiction",
                    "contradiction.degraded",
                    false,
                    "gateway unavailable; falling back to verify_pair",
                );
            } else {
                used_decision = true;
                for pair in decisions.verified {
                    let (i, j) = candidate_pairs[pair.index];
                    debug_assert!(pair.probability > EXPLAIN_THRESHOLD);
                    let explanation = self.explain_pair(&rows[i].episode_raw, &rows[j].episode_raw).await;
                    accepted.push((pair.index, Some(explanation)));
                }
            }
        }
        if !used_decision {
            // Degraded: today's per-pair LLM verification, unchanged.
            for (index, &(i, j)) in candidate_pairs.iter().enumerate() {
                match self.verify_pair(&rows[i].episode_raw, &rows[j].episode_raw).await {
                    Ok(verdict) if verdict.contradicts => {
                        accepted.push((index, Some(verdict.explanation)));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        mnemos_telemetry::global().record(
                            "mnemos-contradiction",
                            "scan_concept.verify",
                            false,
                            &e.to_string(),
                        );
                    }
                }
            }
        }

        // Step 3: write-back for confirmed pairs.
        let mut confirmed: Vec<(EngramId, EngramId)> = Vec::new();
        for (index, explanation) in accepted {
            let (i, j) = candidate_pairs[index];
            let a = rows[i].id;
            let b = rows[j].id;
            let request = connect_contradicts_edge(node_param(a)?, node_param(b)?).map_err(|e| {
                MnemosError::Storage(format!("build connect_contradicts_edge: {e}"))
            })?;
            let _: serde_json::Value = storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(|e| MnemosError::Storage(format!("connect_contradicts_edge: {e}")))?;
            for id in [a, b] {
                let request = set_contradiction_flag(node_param(id)?).map_err(|e| {
                    MnemosError::Storage(format!("build set_contradiction_flag: {e}"))
                })?;
                let _: serde_json::Value = storage
                    .client()
                    .query(request)
                    .send()
                    .await
                    .map_err(|e| MnemosError::Storage(format!("set_contradiction_flag: {e}")))?;
            }
            if let Some(explanation) = explanation {
                let preview: String = explanation.chars().take(200).collect();
                mnemos_telemetry::global().record(
                    "mnemos-contradiction",
                    "contradiction.explanation",
                    true,
                    &preview,
                );
            }
            confirmed.push((a, b));
        }

        mnemos_telemetry::global().record(
            "mnemos-contradiction",
            "scan_concept",
            true,
            &format!(
                "concept={concept_id} engrams={} candidates={candidate_count} confirmed={} deferred={deferred}",
                rows.len(),
                confirmed.len()
            ),
        );
        Ok(confirmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;

    /// Fixed-reply LLM. Hand-written `chat` impls so unit tests need no
    /// extra async plumbing beyond `async-trait` (already a dependency).
    struct MockLlm {
        replies: std::sync::Mutex<Vec<String>>,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl MockLlm {
        fn new(replies: Vec<String>) -> Self {
            Self {
                replies: std::sync::Mutex::new(replies),
                calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }

        fn calls_handle(&self) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
            std::sync::Arc::clone(&self.calls)
        }
    }

    #[async_trait]
    impl LlmProvider for MockLlm {
        async fn chat(&self, _prompt: &str) -> Result<String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut replies = self.replies.lock().expect("mock replies lock");
            assert!(!replies.is_empty(), "mock LLM ran out of replies");
            Ok(replies.remove(0))
        }

        async fn chat_with_system(&self, _system: &str, user: &str) -> Result<String> {
            self.chat(user).await
        }
    }

    /// Remote-work example from doc 04: sim 0.89 → candidate.
    #[test]
    fn remote_work_pair_is_candidate() {
        let a = vec![1.0f32, 0.0];
        let b = vec![0.89f32, 0.4559];
        let sim = ContradictionDetector::embedding_candidate(0.7, &a, -0.65, &b);
        assert!(sim.is_some(), "expected Some, got None");
        assert!((sim.expect("some") - 0.89).abs() < 1e-3);
    }

    /// The sign gate is gone: two positive statements on the same topic are
    /// candidates as surely as a positive/negative pair would be.
    #[test]
    fn positive_positive_pair_can_be_flagged() {
        let a = vec![1.0f32, 0.0];
        let b = vec![0.89f32, 0.4559];
        assert!(
            ContradictionDetector::embedding_candidate(0.7, &a, 0.4, &b).is_some(),
            "same-sign charges must no longer suppress a candidate"
        );
    }

    /// Coffee example from doc 04: wide emotional gap but sim 0.42 < 0.70.
    #[test]
    fn coffee_pair_rejected_on_low_similarity() {
        let a = vec![1.0f32, 0.0];
        let b = vec![0.42f32, 0.9075];
        assert_eq!(
            ContradictionDetector::embedding_candidate(0.8, &a, 0.0, &b),
            None
        );
    }

    /// Cost guard defers, rather than silently dropping, surplus pairs.
    #[test]
    fn surplus_pairs_are_counted_as_deferred() {
        assert_eq!(deferred_count(23, MAX_VERIFY_PAIRS_PER_SCAN), 13);
        assert_eq!(deferred_count(4, MAX_VERIFY_PAIRS_PER_SCAN), 0);
    }

    #[tokio::test]
    async fn verify_pair_parses_llm_json() {
        let llm = MockLlm::new(vec![
            r#"{"contradicts": true, "explanation": "A praises remote work while B blames it for killing collaboration."}"#
                .to_string(),
        ]);
        let detector = ContradictionDetector::new(Box::new(llm));
        let verdict = detector
            .verify_pair(
                "The team delivered 40% more features after going remote.",
                "Remote work has made collaboration impossible.",
            )
            .await
            .expect("verify_pair parses mock JSON");
        assert!(verdict.contradicts);
        assert!(verdict.explanation.contains("collaboration"));
    }

    #[tokio::test]
    async fn verify_pair_retries_after_prose_wrapped_reply() {
        let llm = MockLlm::new(vec![
            "not json at all".to_string(),
            r#"{"contradicts": false, "explanation": "different aspects of the topic."}"#
                .to_string(),
        ]);
        let detector = ContradictionDetector::new(Box::new(llm));
        let verdict = detector
            .verify_pair("statement one", "statement two")
            .await
            .expect("verify_pair succeeds on retry");
        assert!(!verdict.contradicts);
    }

    /// One explanation per accepted pair: the decision removed prose from the
    /// common (rejected) case.
    #[tokio::test]
    async fn explanation_is_a_single_llm_call_for_an_accepted_pair() {
        let llm = MockLlm::new(vec![
            r#"{"explanation": "one says yes, the other says no"}"#.to_string(),
        ]);
        let calls = llm.calls_handle();
        let detector = ContradictionDetector::new(Box::new(llm));
        let text = detector.explain_pair("the build is green", "the build is red").await;
        assert!(text.contains("yes"));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Live end-to-end scan: embedding filter → decision → `Contradicts`
    /// edge + flags. Requires a running HelixDB with the MNEMOS schema.
    #[tokio::test]
    #[ignore = "needs live HelixDB at HELIX_URL (default http://localhost:6969)"]
    async fn scan_concept_against_live_db() {
        let llm = MockLlm::new(vec![
            r#"{"contradicts": true, "explanation": "live check"}"#.to_string(),
        ]);
        let detector = ContradictionDetector::new(Box::new(llm));
        let storage = Storage::from_config(&mnemos_core::StorageConfig::default())
            .await
            .expect("storage builds without network I/O");
        let pairs = detector
            .scan_concept(&storage, 1)
            .await
            .expect("scan against live DB");
        let _ = pairs;
    }
}
