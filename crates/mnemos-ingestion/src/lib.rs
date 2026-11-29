#![recursion_limit = "256"]
//! mnemos-ingestion: full ingestion pipeline.
//!
//! `IngestionPipeline` runs emotional tagging → importance scoring →
//! embedding → [`Storage`] writes: one `Engram` node (embedding stored
//! directly on the node) plus one `Concept` node per extracted concept,
//! linked by `Recalls` and `AbstractsTo` edges.
//!
//! All `HelixDB` queries are built with the `#[query]` macro from
//! `helix_db::dsl::prelude::*` and executed via
//! `storage.client().query(request).send().await`. Responses are parsed
//! as `serde_json::Value` with the node `$id` extracted by pointer;
//! failures map to [`mnemos_core::MnemosError::Storage`].
//!
//! Grounded in `helix-db 3.0.0` / `helix-ast 0.1.0` SDK surface
//! (`g().add_n`, `g().n(...).add_e`, `NodeRef::param`, `write_batch`):
//! edge labels are static AST strings, so each label gets its own
//! `#[query]` fn and the private `connect_edge` helper dispatches on the
//! label. `#[query]` params support `i64` but not `u64`, hence the
//! `u64` → `i64` conversion at the helper boundary.

use chrono::Utc;
use helix_db::dsl::prelude::*;
use mnemos_contradiction::ContradictionDetector;
use mnemos_core::{
    Document, DocumentsConfig, Domain, DomainPolicy, EngramId, EngramType, ExtractedConcept,
    MnemosError, DOMAIN_SHARED, DOMAIN_UNSORTED,
};
use mnemos_embedding_trait::EmbeddingProvider;
use mnemos_ml_trait::{ConceptExtractor, EmotionalTagger, ImportanceScorer};
use mnemos_storage::Storage;
use std::collections::BTreeMap;

/// Default Ebbinghaus decay rate for freshly ingested engrams.
pub const DEFAULT_DECAY_RATE: f64 = 0.05;

/// Compression level stored for raw (uncompressed) engrams.
pub const COMPRESSION_LEVEL_RAW: i64 = 0;

/// Initial activation count for a new engram.
pub const INITIAL_ACTIVATION_COUNT: i64 = 0;

/// Sentinel for an absent order/membership property (`-1`, never `0`: node id
/// `0` and `chunk_ord 0` are both real values).
pub const SEQ_ABSENT: i64 = -1;

/// Routing thresholds used when no `DomainPolicy` is stored yet.
pub const DEFAULT_TAU_ROUTE_IN: f64 = 0.7;
pub const DEFAULT_TAU_ROUTE_OUT: f64 = 0.3;

/// Wire-agnostic shape of the `domain_route` choice question. It mirrors
/// `mnemos_decision_gateway::Question::Choice` without depending on that crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainRouteQuestion {
    pub name: String,
    pub instructions: String,
    /// slug → description, handed to the router as choice criteria.
    pub options: BTreeMap<String, String>,
}

/// Build the `domain_route` question from registered non-quarantined domains
/// plus the reserved `shared` domain. `unsorted` is never a router option: it
/// is the quarantine bucket for everything uncertain.
///
/// `None` means there is nothing to route to (no registered domains), which
/// the caller must degrade to `unsorted` without calling a gateway.
#[must_use]
pub fn domain_route_question(domains: &[Domain]) -> Option<DomainRouteQuestion> {
    let mut options = BTreeMap::new();
    for domain in domains {
        if domain.quarantine || domain.name == DOMAIN_UNSORTED || domain.name == DOMAIN_SHARED {
            continue;
        }
        options.insert(domain.name.clone(), domain.description.clone());
    }
    if options.is_empty() {
        return None;
    }
    options.insert(
        DOMAIN_SHARED.to_string(),
        "genuinely cross-domain content".to_string(),
    );
    Some(DomainRouteQuestion {
        name: "domain_route".to_string(),
        instructions: "Which domain does `text` belong to?".to_string(),
        options,
    })
}

/// Resolved routing destination. `degraded` means no usable answer reached the
/// caller; `review` means the answer sat in the threshold band and should be
/// surfaced to a human. `confidence` is kept for telemetry/review output — the
/// current `Engram` schema has no field for it.
#[derive(Debug, Clone, PartialEq)]
pub struct DomainRoute {
    pub domain: String,
    pub confidence: f64,
    pub review: bool,
    pub degraded: bool,
}

impl DomainRoute {
    /// The documented degraded default: quarantine, never a guessed domain.
    #[must_use]
    pub fn degraded() -> Self {
        Self {
            domain: DOMAIN_UNSORTED.to_string(),
            confidence: 0.0,
            review: false,
            degraded: true,
        }
    }
}

/// Threshold banding for one router answer. Pure: no gateway, no env, no I/O.
///
/// `answer` is `(slug, confidence)` where confidence is in `[0, 1]`.
#[must_use]
pub fn classify_domain_route(
    answer: Option<(&str, f64)>,
    policy: Option<&DomainPolicy>,
) -> DomainRoute {
    let Some((slug, confidence)) = answer else {
        return DomainRoute::degraded();
    };
    let (tau_in, tau_out) = policy.map_or(
        (DEFAULT_TAU_ROUTE_IN, DEFAULT_TAU_ROUTE_OUT),
        |p| (p.tau_route_in, p.tau_route_out),
    );
    let weight = if confidence.is_finite() {
        confidence.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if confidence >= tau_in {
        DomainRoute {
            domain: slug.to_string(),
            confidence: weight,
            review: false,
            degraded: false,
        }
    } else if confidence >= tau_out {
        // Assign the best guess, but flag it for review.
        DomainRoute {
            domain: slug.to_string(),
            confidence: weight,
            review: true,
            degraded: false,
        }
    } else {
        DomainRoute::degraded()
    }
}

/// Alias for [`classify_domain_route`] used by callers with no policy yet.
#[must_use]
pub fn resolve_domain_route(answer: Option<(&str, f64)>) -> DomainRoute {
    classify_domain_route(answer, None)
}

/// Order/membership fields resolved before the node write.
#[derive(Debug, Clone, Default)]
pub struct SeqFields {
    /// First engram id of the chain. `None` for a standalone ingest.
    pub head: Option<EngramId>,
    /// Position derived from the predecessor (or `0` at the head).
    pub pos: i64,
    /// Caller's explicit `--seq-pos` (fan-out at one position).
    pub explicit_pos: Option<i64>,
    pub document_id: Option<u64>,
    pub chunk_ord: Option<i64>,
    pub domain: Option<String>,
}

/// On-node order values after sentinels are applied.
///
/// `head`, `seq_pos`, `document_id` and `chunk_ord` use [`SEQ_ABSENT`] (-1) for
/// "absent"; `domain` uses the empty string. This keeps the DSL's `add_n`
/// property vector homogeneous: every tuple value is `i64`, except `domain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSeqFields {
    pub head: i64,
    pub pos: i64,
    pub ord: i64,
    pub document_id: i64,
    pub chunk_ord: i64,
    pub domain: String,
}

impl SeqFields {
    /// Resolve the final on-node values for a freshly minted id.
    ///
    /// `seq_ord` is the new node id: ids are monotonic and unique, so this is
    /// free and needs no `get_max_seq_ord` scan (which would be a regression
    /// on a large store until a `seq_ord` index exists).
    fn resolve(&self, new_id: i64) -> ResolvedSeqFields {
        ResolvedSeqFields {
            head: self
                .head
                .and_then(|h| i64::try_from(h).ok())
                .unwrap_or(SEQ_ABSENT),
            pos: self.explicit_pos.unwrap_or(self.pos),
            ord: new_id,
            document_id: self
                .document_id
                .and_then(|id| i64::try_from(id).ok())
                .unwrap_or(SEQ_ABSENT),
            chunk_ord: self.chunk_ord.unwrap_or(SEQ_ABSENT),
            domain: self.domain.clone().unwrap_or_default(),
        }
    }
}

/// Read an optional id property written with the -1 sentinel.
fn optional_id(value: &serde_json::Value) -> Option<EngramId> {
    if value.as_i64() == Some(SEQ_ABSENT) {
        return None;
    }
    json_id(value)
}

/// Full ingestion pipeline: ML providers plus the storage backend.
///
/// `Storage` is held by value (it is not `Clone`). An optional
/// [`ContradictionDetector`] (see
/// [`Self::with_contradiction_detector`]) scans each linked concept
/// best-effort after ingest.
pub struct IngestionPipeline {
    tagger: Box<dyn EmotionalTagger>,
    scorer: Box<dyn ImportanceScorer>,
    extractor: Box<dyn ConceptExtractor>,
    embedder: Box<dyn EmbeddingProvider>,
    storage: Storage,
    detector: Option<ContradictionDetector>,
}

impl IngestionPipeline {
    /// Assemble the pipeline from its providers and storage backend.
    ///
    /// No contradiction detector is attached; use
    /// [`Self::with_contradiction_detector`] to add one.
    #[must_use]
    pub fn new(
        tagger: Box<dyn EmotionalTagger>,
        scorer: Box<dyn ImportanceScorer>,
        extractor: Box<dyn ConceptExtractor>,
        embedder: Box<dyn EmbeddingProvider>,
        storage: Storage,
    ) -> Self {
        Self {
            tagger,
            scorer,
            extractor,
            embedder,
            storage,
            detector: None,
        }
    }

    /// Attach a contradiction detector; its per-concept scan runs
    /// best-effort after linking (failures are recorded via telemetry and
    /// never fail ingest).
    #[must_use]
    pub fn with_contradiction_detector(mut self, detector: ContradictionDetector) -> Self {
        self.detector = Some(detector);
        self
    }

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

    /// Create an empty `Document` and return its node id.
    ///
    /// `source_artifact` is written with the [`SEQ_ABSENT`] sentinel when
    /// absent, and `updated_at` starts equal to `created_at`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] on id overflow, query build or
    /// transport failure, or a missing node `$id` in the response.
    pub async fn create_document(
        &self,
        title: &str,
        description: &str,
        domain: &str,
        source_artifact: Option<u64>,
    ) -> mnemos_core::Result<u64> {
        let now = Utc::now().to_rfc3339();
        let artifact = match source_artifact {
            Some(id) => to_i64(id)?,
            None => SEQ_ABSENT,
        };
        let request = create_document(
            title.to_string(),
            description.to_string(),
            domain.to_string(),
            artifact,
            now,
        )
        .map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        parse_node_id(&response)
    }

    /// Append one chunk to a document in reading order.
    ///
    /// Reads the document tail (one point read), refuses at the configured
    /// cap, writes the engram with the document's order fields, links both
    /// `HasChunk`/`ChunkOf` edges, then advances the tail. Returns
    /// `(engram_id, chunk_ord)`.
    ///
    /// The tail write is deliberately last: `document info` reconciles a lost
    /// tail (list length > `chunk_count`) so a crashed append resumes without
    /// duplicating an ord.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::NotFound`] when the document does not exist,
    /// [`MnemosError::Internal`] when the configured chunk cap is reached,
    /// and [`MnemosError::Storage`] on any ML, id, query or transport failure.
    pub async fn ingest_chunk(
        &self,
        text: &str,
        engram_type: EngramType,
        importance: Option<f64>,
        document_id: u64,
        at: Option<i64>,
        attach: &[(u64, String)],
    ) -> mnemos_core::Result<(EngramId, i64)> {
        let doc_id = to_i64(document_id)?;
        let request = get_document(doc_id).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let doc = parse_document(&response).ok_or_else(|| {
            MnemosError::NotFound(format!("document {document_id} not found"))
        })?;

        let max_chunks = DocumentsConfig::from_env().max_chunks;
        if doc.chunk_count >= max_chunks {
            return Err(MnemosError::Internal(format!(
                "document {document_id} is at its chunk cap: chunk_count={} >= MNEMOS_DOCUMENT_MAX_CHUNKS={max_chunks}; refusing to ingest (never truncate)",
                doc.chunk_count
            )));
        }

        let ord = at.unwrap_or(doc.next_ord);

        // The document is one chain: its head is the lowest existing chunk.
        // An empty document has no head, so append starts a fresh chain.
        let request = list_chunks(doc_id, max_chunks).map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let head = parse_chunk_rows(&response)
            .into_iter()
            .min_by_key(|(_, chunk_ord)| *chunk_ord)
            .map(|(id, _)| id);

        let engram_id = self
            .ingest_inner(
                text,
                engram_type,
                importance,
                SeqFields {
                    head,
                    pos: ord,
                    explicit_pos: None,
                    document_id: Some(document_id),
                    chunk_ord: Some(ord),
                    domain: Some(doc.domain.clone()),
                },
            )
            .await?;
        let engram_param = to_i64(engram_id)?;

        for request in [
            connect_has_chunk(doc_id, engram_param, ord).map_err(storage_error)?,
            connect_chunk_of(engram_param, doc_id, ord).map_err(storage_error)?,
        ] {
            let _: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
        }

        let request = set_document_tail(
            doc_id,
            engram_param,
            ord.saturating_add(1),
            doc.chunk_count.saturating_add(1),
            Utc::now().to_rfc3339(),
        )
        .map_err(storage_error)?;
        let _: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;

        for (artifact_id, caption) in attach {
            let request = connect_attached_to(
                to_i64(*artifact_id)?,
                engram_param,
                caption.clone(),
                ord,
            )
            .map_err(storage_error)?;
            let _: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
        }

        mnemos_telemetry::global().record(
            "mnemos-ingestion",
            "ingest_chunk",
            true,
            &format!("document={document_id} engram_id={engram_id} ord={ord}"),
        );
        Ok((engram_id, ord))
    }

    /// The ingest workhorse shared by [`Self::ingest`] and
    /// [`Self::ingest_with_importance`] (telemetry wraps at that layer).
    ///
    /// The four ML calls (tag, score, embed, extract) depend ONLY on `text` —
    /// none consumes another's output (the scorer takes raw `text`, not the
    /// tag) — so they run concurrently via [`tokio::join`]. Same prompts, same
    /// inputs, same parsing: identical values, ~1 slow call instead of ~4
    /// sequential ones. Error precedence stays tag → score → embed → extract.
    async fn ingest_inner(
        &self,
        text: &str,
        engram_type: EngramType,
        importance: Option<f64>,
        seq: SeqFields,
    ) -> mnemos_core::Result<EngramId> {
        let score_fut = async {
            match importance {
                Some(override_score) => Ok(clamp_importance(override_score)),
                None => self.scorer.score(text).await,
            }
        };
        let (emotional_charge, importance_score, embedding, concepts) = tokio::join!(
            self.tagger.tag(text),
            score_fut,
            self.embedder.embed(text),
            self.extractor.extract(text),
        );
        let emotional_charge = emotional_charge?;
        let importance_score = importance_score?;
        let embedding = embedding?;
        let concepts = concepts?;
        let timestamp = Utc::now().to_rfc3339();

        let order = seq.resolve(SEQ_ABSENT);
        // No explicit domain (legacy caller, inferless predecessor, or a
        // degraded route) never blocks the write: quarantine instead.
        let domain = if order.domain.is_empty() {
            DOMAIN_UNSORTED.to_string()
        } else {
            order.domain.clone()
        };
        let request = create_full_engram(
            text.to_string(),
            emotional_charge,
            importance_score,
            embedding,
            timestamp,
            engram_type.as_str().to_string(),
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

        for concept in &concepts {
            let (concept_id, known_source_count) =
                self.get_or_create_concept(concept, &domain).await?;
            connect_edge(&self.storage, engram_id, concept_id, "Recalls").await?;
            connect_edge(&self.storage, engram_id, concept_id, "AbstractsTo").await?;
            self.bump_source_count(concept_id, known_source_count).await?;
            self.run_contradiction_hook(concept_id).await;
        }

        Ok(engram_id)
    }

    /// Reuse the `Concept` node with this `(domain, name)` when it exists,
    /// else create it (`source_count` starts at `0`; the increment happens in
    /// [`Self::bump_source_count`] after both edges link). There is no global
    /// name namespace: two domains may each own a concept called `Python`.
    ///
    /// Returns the concept id plus the `source_count` already observed in
    /// the get/create response when available (`None` → fetch in the bump).
    async fn get_or_create_concept(
        &self,
        concept: &ExtractedConcept,
        domain: &str,
    ) -> mnemos_core::Result<(EngramId, Option<i64>)> {
        let request =
            get_concept_by_domain_and_name(domain.to_string(), concept.name.clone())
                .map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        if let Some(found) = parse_concept_lookup(&response) {
            return Ok(found);
        }

        let formation_date = Utc::now().to_rfc3339();
        let request = create_concept(
            concept.name.clone(),
            concept.confidence,
            formation_date,
            0,
            domain.to_string(),
        )
        .map_err(storage_error)?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        let concept_id = parse_node_id(&response)?;
        Ok((concept_id, parse_source_count(&response)))
    }

    /// Read-modify-write `source_count + 1` after both edges link.
    /// Prefers the count already seen in the get/create response; fetches
    /// it (defaulting a missing property to `0`) otherwise.
    async fn bump_source_count(
        &self,
        concept_id: EngramId,
        known_source_count: Option<i64>,
    ) -> mnemos_core::Result<()> {
        let current = if let Some(count) = known_source_count { count } else {
            let request =
                get_concept_source_count(to_i64(concept_id)?).map_err(storage_error)?;
            let response: serde_json::Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(storage_error)?;
            parse_source_count(&response).unwrap_or(0)
        };
        let request = set_concept_source_count(to_i64(concept_id)?, current.saturating_add(1))
            .map_err(storage_error)?;
        let _: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(storage_error)?;
        Ok(())
    }

    /// Scan one linked concept for contradictions. Best-effort by design:
    /// detector failures are recorded via telemetry (`"mnemos-ingestion"` /
    /// `"ingest.contradiction_hook"`) and never fail ingest; a missing
    /// detector is a silent no-op.
    async fn run_contradiction_hook(&self, concept_id: EngramId) {
        if let Some(detector) = &self.detector {
            if let Err(error) = detector.scan_concept(&self.storage, concept_id).await {
                mnemos_telemetry::global().record(
                    "mnemos-ingestion",
                    "ingest.contradiction_hook",
                    false,
                    &error.to_string(),
                );
            }
        }
    }
}

/// Create the full `Engram` node: all scalar properties plus the embedding
/// vector stored directly on the node.
///
/// Order/membership sentinels: `seq_head`, `seq_pos`, `seq_ord`, `document_id`
/// and `chunk_ord` use `-1` for "absent" (never `0`: node id 0 and chunk 0 are
/// real), and `domain` uses `""`. Readers map the sentinels back to `None`.
/// `seq_ord` is written with the sentinel here and set to the assigned node id
/// by `set_engram_seq_ord` in the same ingest (ids are monotonic, so no max
/// scan is needed).
#[query]
fn create_full_engram(
    episode_raw: String,
    emotional_charge: f64,
    importance_score: f64,
    embedding: Vec<f32>,
    timestamp: String,
    engram_type: String,
    activation_count: i64,
    contradiction_flag: bool,
    decay_rate: f64,
    compression_level: i64,
    seq_head: i64,
    seq_pos: i64,
    seq_ord: i64,
    document_id: i64,
    chunk_ord: i64,
    domain: String,
) {
    write_batch()
        .var_as(
            "engram",
            g().add_n(
                "Engram",
                vec![
                    ("episode_raw", episode_raw),
                    ("emotional_charge", emotional_charge),
                    ("importance_score", importance_score),
                    ("embedding", embedding),
                    ("timestamp", timestamp),
                    ("engram_type", engram_type),
                    ("activation_count", activation_count),
                    ("contradiction_flag", contradiction_flag),
                    ("decay_rate", decay_rate),
                    ("compression_level", compression_level),
                    ("seq_head", seq_head),
                    ("seq_pos", seq_pos),
                    ("seq_ord", seq_ord),
                    ("document_id", document_id),
                    ("chunk_ord", chunk_ord),
                    ("domain", domain),
                ],
            ),
        )
        .returning(["engram"])
}

/// Read the order state of a predecessor so a chained ingest can extend the
/// chain with one point read instead of a scan.
#[query]
fn get_seq_state(engram_id: i64) {
    let _ = &engram_id;
    read_batch()
        .var_as(
            "prev",
            g().n(NodeRef::param("engram_id")).value_map(Some(vec![
                "$id",
                "seq_head",
                "seq_pos",
                "seq_ord",
                "document_id",
                "domain",
            ])),
        )
        .returning(["prev"])
}

/// Set `seq_ord` to the assigned (monotonic) node id.
#[query]
fn set_engram_seq_ord(engram_id: i64, seq_ord: i64) {
    let _ = &engram_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("engram_id"))
                .set_property("seq_ord", seq_ord),
        )
        .returning(["updated"])
}

// ---------------------------------------------------------------------------
// Document queries (WP-09). Engram stores the chunks an agent already read;
// there is no parser, chunker or `--index` flag in this crate.
// ---------------------------------------------------------------------------

/// Create an empty `Document`. `source_artifact` and `tail_id` use the
/// [`SEQ_ABSENT`] sentinel for "absent"; `updated_at` starts at `created_at`.
#[query]
fn create_document(
    title: String,
    description: String,
    domain: String,
    source_artifact: i64,
    created_at: String,
) {
    let _ = (&title, &description, &domain, &source_artifact, &created_at);
    write_batch()
        .var_as(
            "document",
            g().add_n(
                "Document",
                vec![
                    ("title", title),
                    ("description", description),
                    ("domain", domain),
                    ("source_artifact", source_artifact),
                    ("chunk_count", Expr::val(0_i64)),
                    ("next_ord", Expr::val(0_i64)),
                    ("tail_id", Expr::val(SEQ_ABSENT)),
                    ("created_at", created_at.clone()),
                    ("updated_at", created_at),
                ],
            ),
        )
        .returning(["document"])
}

/// Read every `Document` property for `document info`.
#[query]
fn get_document(document_id: i64) {
    let _ = &document_id;
    read_batch()
        .var_as(
            "document",
            g().n(NodeRef::param("document_id")).value_map(Some(vec![
                "$id",
                "title",
                "description",
                "domain",
                "source_artifact",
                "chunk_count",
                "next_ord",
                "tail_id",
                "created_at",
                "updated_at",
            ])),
        )
        .returning(["document"])
}

/// Advance a document's tail after a successful append.
#[query]
fn set_document_tail(
    document_id: i64,
    tail_id: i64,
    next_ord: i64,
    chunk_count: i64,
    updated_at: String,
) {
    let _ = (&document_id, &tail_id, &next_ord, &chunk_count, &updated_at);
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("document_id"))
                .set_property("tail_id", tail_id)
                .set_property("next_ord", next_ord)
                .set_property("chunk_count", chunk_count)
                .set_property("updated_at", updated_at),
        )
        .returning(["updated"])
}

/// Document → Engram, with `chunk_ord` duplicated on the edge so a `HasChunk`
/// traversal is sortable without a second projection.
#[query]
fn connect_has_chunk(document_id: i64, engram_id: i64, chunk_ord: i64) {
    let _ = (&document_id, &engram_id, &chunk_ord);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("document_id")).add_e(
                "HasChunk",
                NodeRef::param("engram_id"),
                vec![("chunk_ord", chunk_ord)],
            ),
        )
        .returning(["edge"])
}

/// Engram → Document, the inverse of [`connect_has_chunk`].
#[query]
fn connect_chunk_of(engram_id: i64, document_id: i64, chunk_ord: i64) {
    let _ = (&engram_id, &document_id, &chunk_ord);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("engram_id")).add_e(
                "ChunkOf",
                NodeRef::param("document_id"),
                vec![("chunk_ord", chunk_ord)],
            ),
        )
        .returning(["edge"])
}

/// A document's chunks via `HasChunk`, bounded by `limit`.
#[query]
fn list_chunks(document_id: i64, limit: i64) {
    let _ = (&document_id, &limit);
    read_batch()
        .var_as(
            "chunks",
            g().n(NodeRef::param("document_id"))
                .out_e(Some(mnemos_core::edges::HAS_CHUNK))
                .out_n()
                .limit(limit)
                .value_map(Some(vec!["$id", "chunk_ord"])),
        )
        .returning(["chunks"])
}

/// Artifact → Engram with the caption and chunk ord on the edge (mirrors
/// `mnemos-artifacts::connect_attached_to`; ingestion cannot depend on that
/// crate, so the same static label gets its own query here).
#[query]
fn connect_attached_to(artifact_id: i64, engram_id: i64, caption: String, ord: i64) {
    let _ = (&artifact_id, &engram_id, &caption, &ord);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("artifact_id")).add_e(
                "AttachedTo",
                NodeRef::param("engram_id"),
                vec![("caption", caption), ("ord", ord)],
            ),
        )
        .returning(["edge"])
}

/// Create one `Concept` node for an extracted concept.
///
/// `source_count` starts at `0`; the caller bumps it to `1` after linking
/// both edges (see `IngestionPipeline::bump_source_count`), so fresh and
/// reused concepts share one increment path.
#[query]
fn create_concept(
    name: String,
    confidence: f64,
    formation_date: String,
    source_count: i64,
    domain: String,
) {
    let _ = (&name, &domain);
    write_batch()
        .var_as(
            "concept",
            g().add_n(
                "Concept",
                vec![
                    ("name", name),
                    ("confidence", confidence),
                    ("formation_date", formation_date),
                    ("source_count", source_count),
                    ("domain", domain),
                ],
            ),
        )
        .returning(["concept"])
}

/// Look up one `Concept` by `(domain, name)` — the ONLY concept identity.
///
/// DSL methods grep-verified in `helix-ast 0.1.0` (`traversal.rs`):
/// `n_with_label_where` (label + `SourcePredicate`, a `Predicate` alias),
/// `Predicate::and` / `Predicate::eq` (`expr.rs`), `limit`
/// (`i64: Into<StreamBound>`) and a `value_map` projection.
/// `#[query]` params are `i64`, never `u64`.
#[query]
fn get_concept_by_domain_and_name(domain: String, name: String) {
    let _ = (&domain, &name);
    read_batch()
        .var_as(
            "concept",
            g().n_with_label_where(
                "Concept",
                Predicate::and(vec![
                    Predicate::eq("domain", domain),
                    Predicate::eq("name", name),
                ]),
            )
            .limit(1_i64)
            .value_map(Some(vec!["$id", "name", "domain", "source_count"])),
        )
        .returning(["concept"])
}

/// Read back one concept's `source_count` (dedup-increment fallback when
/// the get/create response did not already carry it).
#[query]
fn get_concept_source_count(concept_id: i64) {
    // See `get_engram_activation` in mnemos-retrieval: the binding keeps
    // the macro-generated ident used; the value travels as `NodeRef::param`.
    let _ = &concept_id;
    read_batch()
        .var_as(
            "concept",
            g().n(NodeRef::param("concept_id"))
                .value_map(Some(vec!["$id", "source_count"])),
        )
        .returning(["concept"])
}

/// Write back one concept's `source_count` (dedup increment).
#[query]
fn set_concept_source_count(concept_id: i64, source_count: i64) {
    // See `get_concept_source_count` for the binding note.
    let _ = &concept_id;
    write_batch()
        .var_as(
            "updated",
            g().n(NodeRef::param("concept_id"))
                .set_property("source_count", source_count),
        )
        .returning(["updated"])
}

/// Create a `Recalls` edge from an engram to a concept.
///
/// Node refs bind by request-parameter name (`NodeRef::param`); the
/// generated `Expr` bindings are referenced by those names, hence the
/// explicit use below.
#[query]
fn connect_recalls_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "Recalls",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Create an `AbstractsTo` edge from an engram to a concept.
///
/// See [`connect_recalls_edge`] for the parameter-binding note.
#[query]
fn connect_abstracts_to_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "AbstractsTo",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Create a `TemporalSequence` edge between two engrams (earlier → later).
///
/// This is the sequential/story chain. Edges are property-less today;
/// `pos` grouping is tracked via caller-side `seq_pos` if needed (see
/// `connect_temporal_sequence_edge_with_pos`). The label is queried by
/// `StimulationEngine::neighbors` / `recall_stimulated` wave (`temporal_seq`
/// weight `0.30`).
#[query]
fn connect_temporal_sequence_edge(from_id: i64, to_id: i64) {
    let _ = (&from_id, &to_id);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "TemporalSequence",
                NodeRef::param("to_id"),
                Vec::<(String, PropertyInput)>::new(),
            ),
        )
        .returning(["edge"])
}

/// Create a `TemporalSequence` edge with an explicit position number.
///
/// `pos` allows many engrams to share the same logical position before the
/// next position goes down (fan-out at a level). Stored as edge property
/// `"pos"`.
#[query]
fn connect_temporal_sequence_edge_with_pos(from_id: i64, to_id: i64, pos: i64) {
    let _ = (&from_id, &to_id, &pos);
    write_batch()
        .var_as(
            "edge",
            g().n(NodeRef::param("from_id")).add_e(
                "TemporalSequence",
                NodeRef::param("to_id"),
                vec![("pos".to_string(), pos)],
            ),
        )
        .returning(["edge"])
}

/// Dispatch an engram → concept edge write by label.
///
/// `add_e` labels are static AST strings, so this plain (non-`#[query]`)
/// helper routes to the matching `#[query]` fn. Only `"Recalls"` and
/// `"AbstractsTo"` are supported.
///
/// # Errors
///
/// Returns [`mnemos_core::MnemosError`] on unknown labels, id overflow,
/// or `HelixDB` request failure.
async fn connect_edge(
    storage: &Storage,
    from_id: u64,
    to_id: u64,
    label: &str,
) -> mnemos_core::Result<()> {
    let request = match label {
        "Recalls" => connect_recalls_edge(to_i64(from_id)?, to_i64(to_id)?),
        "AbstractsTo" => connect_abstracts_to_edge(to_i64(from_id)?, to_i64(to_id)?),
        other => {
            return Err(MnemosError::Internal(format!(
                "unknown edge label: {other}"
            )));
        }
    }
    .map_err(storage_error)?;
    let _: serde_json::Value = storage
        .client()
        .query(request)
        .send()
        .await
        .map_err(storage_error)?;
    Ok(())
}

/// Map any displayable query/client failure into `MnemosError::Storage`.
fn storage_error<E: std::fmt::Display>(error: E) -> MnemosError {
    MnemosError::Storage(error.to_string())
}

/// Convert a node id to the `i64` query param the `#[query]` macro accepts
/// (the macro rejects `u64`; `HelixDB` ids always fit in `i64`).
fn to_i64(id: u64) -> mnemos_core::Result<i64> {
    i64::try_from(id)
        .map_err(|_| MnemosError::Internal(format!("node id overflow: {id}")))
}

/// Clamp an explicit importance override into `[0, 1]`; `NaN` maps to
/// `0.0` (`None` never reaches this helper — it takes the scorer path).
fn clamp_importance(override_score: f64) -> f64 {
    if override_score.is_nan() {
        0.0
    } else {
        override_score.clamp(0.0, 1.0)
    }
}

/// Coerce a JSON id (`u64`, `i64`, or numeric string) to `u64`.
fn json_id(value: &serde_json::Value) -> Option<u64> {
    if let Some(id) = value.as_u64() {
        return Some(id);
    }
    if let Some(id) = value.as_i64() {
        return u64::try_from(id).ok();
    }
    if let Some(text) = value.as_str() {
        return text.parse::<u64>().ok();
    }
    None
}

/// Extract a created node's id from a `HelixDB` JSON response.
///
/// Handles `{"$id": …}` directly as well as batched shapes like
/// `{"engram": [{"$id": …}]}`, falling back to `"id"` keys.
fn parse_node_id(response: &serde_json::Value) -> mnemos_core::Result<EngramId> {
    if let Some(id) = response.get("$id").and_then(json_id) {
        return Ok(id);
    }
    if let Some(id) = response.get("id").and_then(json_id) {
        return Ok(id);
    }
    if let Some(object) = response.as_object() {
        for value in object.values() {
            if let Some(id) = value.get("$id").and_then(json_id) {
                return Ok(id);
            }
            if let Some(id) = value.get("id").and_then(json_id) {
                return Ok(id);
            }
            if let Some(items) = value.as_array() {
                for item in items {
                    if let Some(id) = item.get("$id").and_then(json_id) {
                        return Ok(id);
                    }
                    if let Some(id) = item.get("id").and_then(json_id) {
                        return Ok(id);
                    }
                }
            }
        }
    }
    if let Some(items) = response.as_array() {
        for item in items {
            if let Some(id) = item.get("$id").and_then(json_id) {
                return Ok(id);
            }
        }
    }
    Err(MnemosError::Storage(format!(
        "response missing node $id: {response}"
    )))
}

/// Coerce an optional JSON integer property, mapping the -1 sentinel to
/// `None`. Real zeroes (`seq_pos = 0`, `chunk_ord = 0`) are preserved.
fn json_optional_i64(value: &serde_json::Value) -> Option<i64> {
    if value.as_i64() == Some(SEQ_ABSENT) {
        return None;
    }
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    value
        .as_u64()
        .and_then(|n| i64::try_from(n).ok())
        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
}

/// Parse one `get_document` row; `None` means the id has no `Document` node.
/// Absent-id properties use the [`SEQ_ABSENT`] sentinel, while real zeroes
/// (`chunk_count = 0`, `next_ord = 0`) are kept.
fn parse_document(response: &serde_json::Value) -> Option<Document> {
    let row = match response.get("document") {
        Some(serde_json::Value::Array(items)) => items.first()?,
        Some(row) if row.is_object() => row,
        _ => return None,
    };
    let text = |key: &str| {
        row.get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let number = |key: &str| row.get(key).and_then(json_optional_i64).unwrap_or(0);
    let opt_id = |key: &str| {
        row.get(key)
            .and_then(json_optional_i64)
            .and_then(|value| u64::try_from(value).ok())
    };
    let domain = text("domain");
    Some(Document {
        id: row.get("$id").and_then(json_id),
        title: text("title"),
        description: text("description"),
        domain: if domain.is_empty() {
            mnemos_core::shared_domain()
        } else {
            domain
        },
        source_artifact: opt_id("source_artifact"),
        chunk_count: number("chunk_count"),
        next_ord: number("next_ord"),
        tail_id: opt_id("tail_id"),
        created_at: text("created_at"),
        updated_at: text("updated_at"),
    })
}

/// Parse `list_chunks` rows into `(engram_id, chunk_ord)`, skipping absent
/// (`-1`) orders so a sentinel can never become a chain head.
fn parse_chunk_rows(response: &serde_json::Value) -> Vec<(EngramId, i64)> {
    let rows: &[serde_json::Value] = match response.get("chunks") {
        Some(serde_json::Value::Array(items)) => items,
        Some(item) if item.is_object() => std::slice::from_ref(item),
        _ => return Vec::new(),
    };
    rows.iter()
        .filter_map(|row| {
            let id = row.get("$id").and_then(json_id)?;
            let chunk_ord = row.get("chunk_ord").and_then(json_optional_i64)?;
            Some((id, chunk_ord))
        })
        .collect()
}

/// Coerce a JSON `source_count` (`i64`, `u64`, or finite `f64`) to `i64`.
fn json_source_count(value: &serde_json::Value) -> Option<i64> {
    if let Some(count) = value.as_i64() {
        return Some(count);
    }
    if let Some(count) = value.as_u64() {
        return i64::try_from(count).ok();
    }
    if let Some(count) = value.as_f64() {
        if count.is_finite() {
            return Some(count as i64);
        }
    }
    None
}

/// Extract the first `Concept` row (`$id` + optional `source_count`) from a
/// `get_concept_by_domain_and_name` response; `None` means "no such concept".
///
/// Handles `{"concept": [{...}]}`, a bare `{"concept": {...}}` object, and
/// empty/missing/null bindings (→ `None`).
fn parse_concept_lookup(response: &serde_json::Value) -> Option<(EngramId, Option<i64>)> {
    let row = match response.get("concept") {
        Some(serde_json::Value::Array(items)) => items.first()?,
        Some(row) if row.is_object() => row,
        _ => return None,
    };
    let id = row
        .get("$id")
        .and_then(json_id)
        .or_else(|| row.get("id").and_then(json_id))?;
    Some((id, row.get("source_count").and_then(json_source_count)))
}

/// Extract `source_count` from a `get_concept_source_count` (or fresh
/// `create_concept`) response; `None` when the property is absent.
fn parse_source_count(response: &serde_json::Value) -> Option<i64> {
    match response.get("concept") {
        Some(serde_json::Value::Array(items)) => items
            .first()
            .and_then(|row| row.get("source_count"))
            .and_then(json_source_count),
        Some(row) if row.is_object() => {
            row.get("source_count").and_then(json_source_count)
        }
        _ => response
            .get("source_count")
            .and_then(json_source_count),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use mnemos_core::ExtractedConcept;
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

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
    fn domain_route_bands_into_assign_review_and_quarantine() {
        let mut policy = DomainPolicy {
            id: None,
            domain: "code.rust".to_string(),
            tau_relevance: 0.7,
            tau_abstain: 0.3,
            tau_route_in: 0.8,
            tau_route_out: 0.4,
            sample_count: 0,
            rewarded: 0,
            unrewarded: 0,
            updated_at: String::new(),
        };
        let high = classify_domain_route(Some(("code.rust", 0.81)), Some(&policy));
        assert_eq!(high.domain, "code.rust");
        assert!(!high.review && !high.degraded);

        let band = classify_domain_route(Some(("cooking", 0.55)), Some(&policy));
        assert_eq!(band.domain, "cooking");
        assert!(band.review && !band.degraded);

        let low = classify_domain_route(Some(("medicine", 0.39)), Some(&policy));
        assert_eq!(low.domain, DOMAIN_UNSORTED);
        assert!(low.degraded);

        // Default thresholds (no policy) are 0.7 / 0.3.
        let defaults = classify_domain_route(Some(("code.rust", 0.7)), None);
        assert_eq!(defaults.domain, "code.rust");
        assert!(!defaults.review);
        policy.tau_route_in = 0.99;
        policy.tau_route_out = 0.98;
        let policy_band = classify_domain_route(Some(("cooking", 0.5)), Some(&policy));
        assert!(policy_band.review, "tau values must come from DomainPolicy");

        let unavailable = classify_domain_route(None, None);
        assert_eq!(unavailable, DomainRoute::degraded());
        assert!(unavailable.degraded);
    }

    #[test]
    fn domain_route_question_excludes_quarantine_and_unsorted() {
        let domain = |name: &str, quarantine: bool| Domain {
            id: None,
            name: name.to_string(),
            description: format!("{name} description"),
            parent: None,
            embedding: None,
            quarantine,
            created_at: String::new(),
        };
        assert!(domain_route_question(&[]).is_none());
        assert!(domain_route_question(&[domain(DOMAIN_UNSORTED, false)]).is_none());
        let question = domain_route_question(&[
            domain("code.rust", false),
            domain("quarantined", true),
            domain(DOMAIN_SHARED, false),
        ])
        .expect("question built");
        assert_eq!(question.name, "domain_route");
        assert_eq!(question.options.len(), 2);
        assert_eq!(
            question.options.get("code.rust").map(String::as_str),
            Some("code.rust description")
        );
        assert!(question.options.contains_key(DOMAIN_SHARED));
        assert!(!question.options.contains_key("quarantined"));
        assert!(!question.options.contains_key(DOMAIN_UNSORTED));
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

    /// Compile-time pin of the FROZEN `mnemos-contradiction` contract the
    /// hook codes against (parallel crate): `new(Box<dyn LlmProvider>)`
    /// plus `scan_concept(&Storage, u64)`. Never runs — merely type-checks
    /// the hook call site, so a contract drift fails here first.
    fn _hook_call<'a>(
        detector: &'a ContradictionDetector,
        storage: &'a Storage,
        concept_id: EngramId,
    ) -> impl std::future::Future<Output = mnemos_core::Result<Vec<(EngramId, EngramId)>>> + 'a
    {
        detector.scan_concept(storage, concept_id)
    }

    #[test]
    fn contradiction_detector_matches_frozen_contract() {
        let _ = _hook_call;
    }

    /// The detector builder takes a detector by value and returns the pipeline.
    #[test]
    fn detector_builder_signature() {
        fn _builder(
            pipeline: IngestionPipeline,
            detector: ContradictionDetector,
        ) -> IngestionPipeline {
            pipeline.with_contradiction_detector(detector)
        }
        let _ = _builder;
    }

    #[tokio::test]
    async fn connect_edge_rejects_unknown_label_without_io() {
        // `Storage::new` performs no network I/O; the label check fails first.
        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let err = connect_edge(&storage, 1, 2, "Bogus").await.unwrap_err();
        assert!(matches!(err, MnemosError::Internal(_)));
    }

    struct MockTagger;
    struct MockScorer;
    struct MockExtractor;
    struct MockEmbedder;

    #[async_trait]
    impl EmotionalTagger for MockTagger {
        async fn tag(&self, _text: &str) -> mnemos_core::Result<f64> {
            Ok(0.25)
        }
    }

    #[async_trait]
    impl ImportanceScorer for MockScorer {
        async fn score(&self, _text: &str) -> mnemos_core::Result<f64> {
            Ok(0.8)
        }
    }

    /// Panics if the scorer LLM is consulted: proves an explicit importance
    /// override skips the scorer call entirely.
    struct PanickingScorer;

    #[async_trait]
    impl ImportanceScorer for PanickingScorer {
        async fn score(&self, _text: &str) -> mnemos_core::Result<f64> {
            panic!("scorer must be skipped when importance is overridden");
        }
    }

    /// Counts scorer calls: proves the `None` (auto) path still consults
    /// the scorer before any storage I/O.
    struct CountingScorer {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ImportanceScorer for CountingScorer {
        async fn score(&self, _text: &str) -> mnemos_core::Result<f64> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(0.8)
        }
    }

    #[async_trait]
    impl ConceptExtractor for MockExtractor {
        async fn extract(&self, _text: &str) -> mnemos_core::Result<Vec<ExtractedConcept>> {
            Ok(vec![ExtractedConcept {
                name: "sky".to_string(),
                confidence: 0.9,
            }])
        }
    }

    #[async_trait]
    impl EmbeddingProvider for MockEmbedder {
        async fn embed(&self, _text: &str) -> mnemos_core::Result<Vec<f32>> {
            Ok(vec![0.1; 8])
        }
    }

    #[tokio::test]
    async fn ingest_with_importance_skips_scorer_when_overridden() {
        // No live DB: the panicking scorer would fire before any I/O, so
        // reaching the (failing) storage write proves `Some(0.9)` was used
        // without consulting the scorer.
        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let pipeline = IngestionPipeline::new(
            Box::new(MockTagger),
            Box::new(PanickingScorer),
            Box::new(MockExtractor),
            Box::new(MockEmbedder),
            storage,
        );
        let err = pipeline
            .ingest_with_importance("The sky is blue.", EngramType::Episodic, Some(0.9))
            .await
            .unwrap_err();
        assert!(matches!(err, MnemosError::Storage(_)));
    }

    #[tokio::test]
    async fn ingest_without_override_consults_scorer() {
        // No live DB: the scorer runs before the (failing) storage write,
        // so exactly one call plus a storage error proves the auto path.
        let calls = Arc::new(AtomicUsize::new(0));
        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let pipeline = IngestionPipeline::new(
            Box::new(MockTagger),
            Box::new(CountingScorer {
                calls: Arc::clone(&calls),
            }),
            Box::new(MockExtractor),
            Box::new(MockEmbedder),
            storage,
        );
        let err = pipeline
            .ingest("The sky is blue.", EngramType::Episodic)
            .await
            .unwrap_err();
        assert!(matches!(err, MnemosError::Storage(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn contradiction_hook_without_detector_is_noop() {
        // No detector attached and no live DB needed: the hook returns
        // without touching the network (a network attempt would fail).
        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let pipeline = IngestionPipeline::new(
            Box::new(MockTagger),
            Box::new(MockScorer),
            Box::new(MockExtractor),
            Box::new(MockEmbedder),
            storage,
        );
        pipeline.run_contradiction_hook(1).await;
    }

    #[tokio::test]
    #[ignore = "needs live HelixDB"]
    async fn pipeline_ingest_roundtrip() {
        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let pipeline = IngestionPipeline::new(
            Box::new(MockTagger),
            Box::new(MockScorer),
            Box::new(MockExtractor),
            Box::new(MockEmbedder),
            storage,
        );
        let _id = pipeline
            .ingest("The sky is blue.", EngramType::Episodic)
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "needs live HelixDB"]
    async fn pipeline_dedup_reuses_concept_and_bumps_source_count() {
        // `MockExtractor` always yields the single concept "sky": two
        // ingests must reuse one Concept node and bump it twice. The
        // before/after delta keeps the test robust to re-runs against a
        // non-empty DB.
        async fn lookup(storage: &Storage) -> Option<(EngramId, Option<i64>)> {
            let request = get_concept_by_domain_and_name(
                DOMAIN_UNSORTED.to_string(),
                "sky".to_string(),
            )
            .unwrap();
            let response: serde_json::Value =
                storage.client().query(request).send().await.unwrap();
            parse_concept_lookup(&response)
        }

        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let before = lookup(&storage).await.map_or(0, |(_, c)| c.unwrap_or(0));

        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let pipeline = IngestionPipeline::new(
            Box::new(MockTagger),
            Box::new(MockScorer),
            Box::new(MockExtractor),
            Box::new(MockEmbedder),
            storage,
        );
        let first = pipeline
            .ingest("The sky is blue.", EngramType::Episodic)
            .await
            .unwrap();
        let second = pipeline
            .ingest("The sky is blue.", EngramType::Episodic)
            .await
            .unwrap();
        assert_ne!(first, second);

        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let (concept_id, count) = lookup(&storage).await.expect("sky concept exists");
        assert_eq!(
            count.unwrap_or(0),
            before + 2,
            "two ingests must bump source_count twice on concept {concept_id}"
        );
    }

    #[tokio::test]
    #[ignore = "needs live HelixDB"]
    async fn pipeline_ingest_without_detector_skips_hook() {
        // No detector attached: the contradiction hook is skipped and
        // ingest succeeds. (Attaching a real detector needs an
        // `LlmProvider` mock from the parallel `mnemos-contradiction`
        // crate; the hook call site itself is pinned by
        // `contradiction_detector_matches_frozen_contract`.)
        let storage = Storage::new("http://localhost:6969", "mnemos").unwrap();
        let pipeline = IngestionPipeline::new(
            Box::new(MockTagger),
            Box::new(MockScorer),
            Box::new(MockExtractor),
            Box::new(MockEmbedder),
            storage,
        );
        let _id = pipeline
            .ingest_with_importance("The sky is blue.", EngramType::Episodic, Some(0.9))
            .await
            .unwrap();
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
}
