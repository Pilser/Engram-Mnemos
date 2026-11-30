use crate::{
    decisions::{self, DecisionInput, IngestDecisions},
    dedupe,
    parse::{
        clamp_importance, json_id, json_optional_i64, parse_domain_rows, parse_node_id,
        storage_error, to_i64,
    },
    queries::{
        connect_edge, connect_temporal_sequence_edge, connect_temporal_sequence_edge_with_pos,
        create_full_engram, get_seq_state, list_domains, set_engram_seq_ord,
    },
    routing::{classify_dedupe, domain_route_question, DedupeVerdict},
    seq::{optional_id, SeqFields, SEQ_ABSENT},
    IngestionPipeline,
};
use chrono::Utc;
use mnemos_core::{DOMAIN_UNSORTED, EngramId, EngramType};

/// Default Ebbinghaus decay rate for freshly ingested engrams.
pub const DEFAULT_DECAY_RATE: f64 = 0.05;

/// Compression level stored for raw (uncompressed) engrams.
pub const COMPRESSION_LEVEL_RAW: i64 = 0;

/// Initial activation count for a new engram.
pub const INITIAL_ACTIVATION_COUNT: i64 = 0;

impl IngestionPipeline {
    /// Ingest one memory.
    ///
    /// Steps: tag → score → embed → `create_full_engram` (Engram node with
    /// the embedding vec directly on the node, RFC 3339 timestamp,
    /// `activation_count` 0, `contradiction_flag` false, `decay_rate`
    /// [`DEFAULT_DECAY_RATE`]) → parse `$id` → extract concepts → per
    /// concept: `get_concept_by_domain_and_name` (reuse only on a match in the
    /// SAME domain) else `create_concept` → `Recalls` edge + `AbstractsTo`
    /// edge → `source_count + 1` → best-effort contradiction scan.
    ///
    /// With no explicit domain the memory lands in `unsorted` (the documented
    /// degraded default); routing is assigned by the caller when a gateway is
    /// wired. Equivalent to `ingest_with_domain(text, engram_type, None)`.
    ///
    /// # Errors
    ///
    /// Returns [`mnemos_core::MnemosError`] when any ML provider fails or
    /// when a `HelixDB` request fails or its response lacks a node `$id`.
    pub async fn ingest(
        &self,
        text: &str,
        engram_type: EngramType,
    ) -> mnemos_core::Result<EngramId> {
        self.ingest_with_domain(text, engram_type, None).await
    }

    /// Ingest one memory into an explicitly resolved domain.
    ///
    /// `Some(slug)` is used verbatim (never merged into another domain).
    /// `None` degrades to `DOMAIN_UNSORTED` and records
    /// `domain.route_degraded`; ingest is never blocked by an uncertain route.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails, storage fails, or
    /// the response lacks a node `$id`.
    pub async fn ingest_with_domain(
        &self,
        text: &str,
        engram_type: EngramType,
        domain: Option<String>,
    ) -> mnemos_core::Result<EngramId> {
        if domain.is_none() {
            mnemos_telemetry::global().record(
                "mnemos-ingestion",
                "domain.route_degraded",
                false,
                "no explicit domain; routing to unsorted",
            );
            mnemos_telemetry::global().incr("ingest.degraded", 1);
        }
        let id = self
            .ingest_inner(
                text,
                engram_type,
                None,
                SeqFields {
                    domain,
                    ..SeqFields::default()
                },
            )
            .await;
        match &id {
            Ok(id) => mnemos_telemetry::global().record(
                "mnemos-ingestion",
                "ingest",
                true,
                &format!("engram_id={id}"),
            ),
            Err(error) => mnemos_telemetry::global().record(
                "mnemos-ingestion",
                "ingest",
                false,
                &error.to_string(),
            ),
        }
        id
    }

    /// Ingest one memory with an optional importance override.
    ///
    /// `Some(v)` clamps `v` into `[0, 1]` and skips the scorer LLM call;
    /// `None` scores via [`ImportanceScorer`] (the Tool-Call-Protocol
    /// `store` `auto` path; explicit `low`/`medium`/`high` map to
    /// `0.2`/`0.5`/`0.85` at the caller and arrive here as `Some`).
    /// The outcome (ok + engram id in detail, or err) is recorded via
    /// `mnemos_telemetry::global` (`"mnemos-ingestion"` / `"ingest"`).
    ///
    /// # Errors
    ///
    /// Returns [`mnemos_core::MnemosError`] when any ML provider fails or
    /// when a `HelixDB` request fails or its response lacks a node `$id`.
    pub async fn ingest_with_importance(
        &self,
        text: &str,
        engram_type: EngramType,
        importance: Option<f64>,
    ) -> mnemos_core::Result<EngramId> {
        let outcome = self
            .ingest_inner(text, engram_type, importance, SeqFields::default())
            .await;
        match &outcome {
            Ok(id) => mnemos_telemetry::global().record(
                "mnemos-ingestion",
                "ingest",
                true,
                &format!("engram_id={id}"),
            ),
            Err(error) => mnemos_telemetry::global().record(
                "mnemos-ingestion",
                "ingest",
                false,
                &error.to_string(),
            ),
        }
        outcome
    }

    /// Ingest one memory as part of a sequential/story chain.
    ///
    /// When `prev_id` is `Some`, a `TemporalSequence` edge `prev → new` is
    /// created after the engram node. `seq_pos` (optional) is stored as edge
    /// property `"pos"` so many engrams can share the same position number
    /// before the next position goes down (fan-out at a level). Returns the
    /// new engram id for chaining (`id1 = ingest_sequential(ch1, None)` →
    /// `id2 = ingest_sequential(ch2, Some(id1))` …).
    ///
    /// No-`prev` path is identical to `ingest_with_importance`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails, storage fails, or
    /// the `TemporalSequence` edge write fails.
    pub async fn ingest_sequential(
        &self,
        text: &str,
        engram_type: EngramType,
        importance: Option<f64>,
        prev_id: Option<EngramId>,
        seq_pos: Option<i64>,
    ) -> mnemos_core::Result<EngramId> {
        // Resolve the predecessor's state BEFORE writing, so the node and the
        // edge agree. A standalone ingest has no head: leaving `seq_head`
        // absent keeps it from looking like a one-element chain.
        let (head, pos, domain) = match prev_id {
            Some(prev) => self.seq_state(prev).await?,
            None => (None, 0_i64, None),
        };
        let new_id = self
            .ingest_inner(
                text,
                engram_type,
                importance,
                SeqFields {
                    head,
                    pos,
                    explicit_pos: seq_pos,
                    document_id: None,
                    chunk_ord: None,
                    domain,
                },
            )
            .await?;
        if let Some(prev) = prev_id {
            let req = match seq_pos {
                Some(pos) => connect_temporal_sequence_edge_with_pos(
                    to_i64(prev)?,
                    to_i64(new_id)?,
                    pos,
                )
                .map_err(storage_error)?,
                None => connect_temporal_sequence_edge(to_i64(prev)?, to_i64(new_id)?)
                    .map_err(storage_error)?,
            };
            let _: serde_json::Value = self
                .storage
                .client()
                .query(req)
                .send()
                .await
                .map_err(storage_error)?;
        }
        mnemos_telemetry::global().record(
            "mnemos-ingestion",
            "ingest_sequential",
            true,
            &format!("engram_id={new_id} prev={prev_id:?} pos={seq_pos:?}"),
        );
        Ok(new_id)
    }

    /// Point-read one predecessor's order state (one `get_seq_state` call).
    ///
    /// Returns `(head, next_pos, domain)` where `head` is the predecessor's own
    /// stored head or, for a legacy predecessor, the predecessor itself. The
    /// edge `pos` write stays in [`Self::ingest_sequential`] for graph-only
    /// consumers (the stimulation wave).
    async fn seq_state(
        &self,
        prev_id: EngramId,
    ) -> mnemos_core::Result<(Option<EngramId>, i64, Option<String>)> {
        let request = get_seq_state(to_i64(prev_id)?).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let row = response
            .get("prev")
            .and_then(|v| match v {
                serde_json::Value::Array(items) => items.first(),
                other => Some(other),
            });
        let prev = row
            .and_then(|r| r.get("$id").or_else(|| r.get("id")))
            .and_then(json_id)
            .unwrap_or(prev_id);
        let head = row
            .and_then(|r| r.get("seq_head"))
            .and_then(optional_id)
            .or(Some(prev));
        let pos = row
            .and_then(|r| r.get("seq_pos"))
            .and_then(json_optional_i64)
            .unwrap_or(0)
            .saturating_add(1);
        let domain = row
            .and_then(|r| r.get("domain"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok((head, pos, domain))
    }

    /// The ingest workhorse shared by every public `ingest*` entry point.
    ///
    /// With no gateway configured the legacy tag → score → extract trio runs
    /// unchanged (byte-identical write path). With a gateway the three
    /// decision-shaped calls become ONE batched call, embedding stays separate,
    /// and dedupe may replace the node write with a `Reinforces` edge + bump.
    /// Neither a decision failure nor a dedupe/storage side-effect failure is
    /// allowed to fail the write.
    pub(crate) async fn ingest_inner(
        &self,
        text: &str,
        engram_type: EngramType,
        importance: Option<f64>,
        seq: SeqFields,
    ) -> mnemos_core::Result<EngramId> {
        // Embed first: a vector is not a decision, and dedupe needs it.
        let embedding = self.embedder.embed(text).await?;
        let gateway_backed = self.gateway.is_some();

        let decisions = match self.gateway.as_ref() {
            None => {
                let score_fut = async {
                    match importance {
                        Some(override_score) => Ok(clamp_importance(override_score)),
                        None => self.scorer.score(text).await,
                    }
                };
                let (emotional_charge, importance_score, concepts) =
                    tokio::join!(self.tagger.tag(text), score_fut, self.extractor.extract(text));
                let mut out = IngestDecisions::degraded(
                    seq.domain.as_deref(),
                    engram_type,
                    importance,
                );
                out.emotional_charge = emotional_charge?;
                out.importance = importance_score?;
                out.link_concepts = concepts?;
                out
            }
            Some(gateway) => {
                let explicit_domain = seq.domain.as_deref();
                let search_domain = explicit_domain.unwrap_or(DOMAIN_UNSORTED);
                let candidates = match dedupe::candidates(&self.storage, &embedding, search_domain).await {
                    Ok(found) => found,
                    Err(error) => {
                        mnemos_telemetry::global().record(
                            "mnemos-ingestion",
                            "ingest.dedupe_search",
                            false,
                            &error.to_string(),
                        );
                        Vec::new()
                    }
                };
                // A concept NAME is generated by the LLM; only the link choice
                // is a decision. Its failure degrades to "skip linking".
                let concept_names = match self.extractor.extract(text).await {
                    Ok(found) => found,
                    Err(error) => {
                        mnemos_telemetry::global().record(
                            "mnemos-ingestion",
                            "ingest.concept_extract",
                            false,
                            &error.to_string(),
                        );
                        Vec::new()
                    }
                };
                let mut domain_options = None;
                if explicit_domain.is_none() {
                    match list_domains().map_err(storage_error) {
                        Ok(request) => {
                            let response: serde_json::Value = match self
                                .storage
                                .client()
                                .query(request)
                                .send()
                                .await
                            {
                                Ok(value) => value,
                                Err(error) => {
                                    mnemos_telemetry::global().record(
                                        "mnemos-ingestion",
                                        "ingest.domain_registry",
                                        false,
                                        &error.to_string(),
                                    );
                                    serde_json::Value::Null
                                }
                            };
                            domain_options = domain_route_question(&parse_domain_rows(&response));
                        }
                        Err(error) => mnemos_telemetry::global().record(
                            "mnemos-ingestion",
                            "ingest.domain_registry",
                            false,
                            &error.to_string(),
                        ),
                    }
                }
                let input = DecisionInput {
                    text,
                    explicit_domain,
                    domain_options,
                    default_type: engram_type,
                    importance_override: importance,
                    dedupe_candidates: &candidates,
                    concept_names: &concept_names,
                };
                decisions::decide(gateway, input).await
            }
        };

        let timestamp = Utc::now().to_rfc3339();
        let mut order = seq.resolve(SEQ_ABSENT);
        // An explicit caller domain is never merged, in either path.
        if gateway_backed {
            order.domain = decisions.domain.clone();
        }
        // No explicit domain (legacy caller, inferless predecessor, or a
        // degraded route) never blocks the write: quarantine instead.
        let domain = if order.domain.is_empty() {
            DOMAIN_UNSORTED.to_string()
        } else {
            order.domain.clone()
        };

        let (max_prob, nearest_id) = dedupe::strongest(&decisions.dedupe_probs);
        let verdict = classify_dedupe(max_prob);
        // A document chunk is a *position* in a chain, not a free-standing
        // memory: two identical paragraphs in different places must both exist.
        // Collapsing it onto an older engram wrote a `HasChunk` edge to an
        // engram the chunk does not own, and the new text was discarded while
        // the tail still advanced -- 3 of 9 chunks lost in a clean run, with
        // the same engram served to two documents.
        let chunk_position = seq.chunk_ord.is_some();
        if verdict == DedupeVerdict::Duplicate && !chunk_position {
            if let Some(older) = nearest_id {
                // A failed side-effect must not turn a decided duplicate into
                // a failed write: record it and fall through to a fresh node.
                match dedupe::reinforce_in_place(&self.storage, older).await {
                    Ok(()) => return Ok(older),
                    Err(error) => mnemos_telemetry::global().record(
                        "mnemos-ingestion",
                        "ingest.dedupe_reinforce",
                        false,
                        &error.to_string(),
                    ),
                }
            }
        }

        let request = create_full_engram(
            text.to_string(),
            decisions.emotional_charge,
            decisions.importance,
            embedding,
            timestamp,
            decisions.engram_type.as_str().to_string(),
            INITIAL_ACTIVATION_COUNT,
            false,
            DEFAULT_DECAY_RATE,
            COMPRESSION_LEVEL_RAW,
            order.head,
            order.pos,
            SEQ_ABSENT, // filled with the assigned id immediately after creation
            order.document_id,
            order.chunk_ord,
            order.domain,
        )
        .map_err(storage_error)?;
        let response: serde_json::Value =
            self.storage.client().query(request).send().await.map_err(storage_error)?;
        let engram_id = parse_node_id(&response)?;

        // `seq_ord = new node id`: ids are monotonic and unique, so this is a
        // free tie-break and needs no `get_max_seq_ord` scan. The id is known
        // only after the create, hence one small point write.
        let node_param = to_i64(engram_id)?;
        let request = set_engram_seq_ord(node_param, node_param).map_err(storage_error)?;
        let _: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;

        if verdict == DedupeVerdict::Review {
            if let Some(older) = nearest_id {
                // Best-effort: a review link must never undo a successful write.
                if let Err(error) = dedupe::reinforce_new(&self.storage, engram_id, older).await {
                    mnemos_telemetry::global().record(
                        "mnemos-ingestion",
                        "ingest.dedupe_review",
                        false,
                        &error.to_string(),
                    );
                }
            }
        }

        for concept in &decisions.link_concepts {
            let (concept_id, known_source_count) =
                self.get_or_create_concept(concept, &domain).await?;
            connect_edge(&self.storage, engram_id, concept_id, "Recalls").await?;
            connect_edge(&self.storage, engram_id, concept_id, "AbstractsTo").await?;
            self.bump_source_count(concept_id, known_source_count).await?;
            self.run_contradiction_hook(concept_id).await;
        }

        Ok(engram_id)
    }
}

#[cfg(test)]
mod tests;
