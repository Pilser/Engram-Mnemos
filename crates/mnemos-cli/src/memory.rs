use mnemos_core::{EngramId, EngramType, MemoryStats, MnemosError, Result, ResonanceResult};
use mnemos_ingestion::{classify_domain_route, domain_route_question, DomainRoute};
use mnemos_retrieval::{RecallScope, SequenceWalk};

use crate::parse::{
    count_binding, render_legacy_annotation, render_row_annotation, seq_flat_enabled,
};
use crate::queries::{get_engram_domain, get_memory_stats};
use crate::Cli;

impl Cli {
    /// Ingest with an explicit `--domain`, or degrade to `unsorted` when no
    /// route was supplied. A `domain_route` question is built from the
    /// registered domains; this crate has no decision-gateway dependency yet,
    /// so no answer can reach it and routing is degraded by default (never a
    /// guessed merge into an existing domain, never a failed ingest).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when a provider fails or a `HelixDB` write fails.
    pub async fn ingest_with_domain(
        &self,
        text: &str,
        domain: Option<&str>,
    ) -> Result<EngramId> {
        let resolved = match domain {
            Some(slug) => Some(slug.to_string()),
            None => {
                let registered = self.domain_list(false).await.unwrap_or_default();
                let _question_available = domain_route_question(&registered).is_some();
                // No gateway wired: `None` is the documented degraded answer.
                let answer: Option<(&str, f64)> = None;
                let policy = match answer {
                    Some((slug, _)) => self.domain_policy(slug).await.ok(),
                    None => None,
                };
                let route: DomainRoute = classify_domain_route(answer, policy.as_ref());
                if route.degraded {
                    mnemos_telemetry::global().record(
                        "mnemos-cli",
                        "domain.route_degraded",
                        false,
                        "no gateway answer; routing to unsorted",
                    );
                } else if route.review {
                    mnemos_telemetry::global().record(
                        "mnemos-cli",
                        "domain.route_review",
                        true,
                        &format!("domain={} confidence={}", route.domain, route.confidence),
                    );
                }
                Some(route.domain)
            }
        };
        self.ingestion
            .ingest_with_domain(text, EngramType::Episodic, resolved)
            .await
    }

    /// Ingest one episodic memory.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails or when a `HelixDB`
    /// write fails.
    pub async fn ingest(&self, text: &str) -> Result<EngramId> {
        self.ingestion.ingest(text, EngramType::Episodic).await
    }

    /// Ingest one memory as part of a sequential chain (`TemporalSequence`).
    ///
    /// `prev_id` links `prev → new` when `Some`; `seq_pos` (optional) is stored
    /// as edge property `"pos"` allowing fan-out at same logical position.
    /// Returns the new engram id for chaining.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails or HelixDB fails.
    pub async fn ingest_sequential(
        &self,
        text: &str,
        prev_id: Option<EngramId>,
        seq_pos: Option<i64>,
    ) -> Result<EngramId> {
        self.ingestion
            .ingest_sequential(text, EngramType::Episodic, None, prev_id, seq_pos)
            .await
    }

    /// Sequential ingest with an optional explicit domain override.
    ///
    /// `Some(slug)` is stored verbatim and wins over the predecessor's
    /// domain; `None` inherits the predecessor's domain (or `unsorted`).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails or HelixDB fails.
    pub async fn ingest_sequential_with_domain(
        &self,
        text: &str,
        prev_id: Option<EngramId>,
        seq_pos: Option<i64>,
        domain: Option<&str>,
    ) -> Result<EngramId> {
        self.ingestion
            .ingest_sequential_with_domain(
                text,
                EngramType::Episodic,
                None,
                prev_id,
                seq_pos,
                domain.map(str::to_string),
            )
            .await
    }

    /// The stored domain of one engram, if the node exists and carries one.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] on id overflow, query build or transport failure.
    pub async fn engram_domain(&self, engram_id: EngramId) -> Result<Option<String>> {
        let node_id = crate::cli::to_i64(engram_id, "engram id")?;
        let request = get_engram_domain(node_id).map_err(crate::cli::storage_error)?;
        let response = self.send(request).await?;
        let row = response
            .get("engram")
            .and_then(|v| match v {
                serde_json::Value::Array(items) => items.first(),
                other => Some(other),
            });
        Ok(row
            .and_then(|r| r.get("domain"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string))
    }

    /// Sequential info for one engram (best-effort, via retrieval pipeline).
    pub async fn sequence_info(
        &self,
        engram_id: EngramId,
    ) -> Option<mnemos_retrieval::SequenceInfo> {
        self.retrieval.lock().await.sequence_info(engram_id).await
    }

    /// Follow a sequential chain (`TemporalSequence`) from `start_id`.
    ///
    /// Keeps the flat `Vec<EngramId>` contract (five callers depend on it);
    /// fan-out siblings are now included in order instead of dropped.
    pub async fn follow_sequence(
        &self,
        start_id: EngramId,
        depth: usize,
        dir: &str,
    ) -> Result<Vec<EngramId>> {
        self.retrieval
            .lock()
            .await
            .follow_sequence(start_id, depth, dir)
            .await
    }

    /// Leveled sequential walk, preserving fan-out siblings per position.
    pub async fn follow_sequence_leveled(
        &self,
        start_id: EngramId,
        depth: usize,
        dir: &str,
    ) -> Result<SequenceWalk> {
        self.retrieval
            .lock()
            .await
            .follow_sequence_leveled(start_id, depth, dir)
            .await
    }

    /// Ingest one memory with an explicit type and optional importance
    /// override (protocol `store` path).
    ///
    /// Delegates to the frozen ingestion contract
    /// `IngestionPipeline::ingest_with_importance(&self, text, engram_type,
    /// importance: Option<f64>) -> Result<EngramId>`, which is landing in
    /// parallel: `Some(score)` skips the scorer, `None` lets the pipeline
    /// score it. If that method is absent on disk this crate fails to
    /// compile by design — no alternate ingestion path is attempted here.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when any ML provider fails or when a `HelixDB`
    /// write fails.
    pub async fn ingest_full(
        &self,
        text: &str,
        engram_type: EngramType,
        importance: Option<f64>,
    ) -> Result<EngramId> {
        let start = std::time::Instant::now();
        let out = self
            .ingestion
            .ingest_with_importance(text, engram_type, importance)
            .await;
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match &out {
            Ok(_) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "ingest_full",
                true,
                "",
                ms,
            ),
            Err(e) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "ingest_full",
                false,
                &e.to_string(),
                ms,
            ),
        }
        out
    }

    /// Recall the top-`limit` memories for `query`.
    ///
    /// Always routes through the spreading activation wave
    /// (`recall_stimulated`: seed CRR → spread across
    /// `Reinforces`/`TemporalSequence`/`Contradicts` via learned edge weights
    /// → merge real rows) so rewarded weights visibly shape ranking.
    /// Set `MNEMOS_RECALL_WAVE=0/false/no/off` to revert to single-pass CRR.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, query building, the vector
    /// search, or candidate decoding fails.
    pub async fn recall(&self, query: &str, limit: usize) -> Result<Vec<ResonanceResult>> {
        self.recall_scoped(query, limit, &RecallScope::default()).await
    }

    /// Domain-scoped recall, used by `--domain` / `--cross-domain`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, the vector search, or candidate
    /// decoding fails.
    pub async fn recall_scoped(
        &self,
        query: &str,
        limit: usize,
        scope: &RecallScope,
    ) -> Result<Vec<ResonanceResult>> {
        if Self::wave_enabled() {
            self.retrieval
                .lock()
                .await
                .recall_stimulated_scoped(query, limit, scope)
                .await
        } else {
            self.retrieval
                .lock()
                .await
                .recall_scoped(query, limit, scope)
                .await
        }
    }

    /// Recall and return the ledger id **from the same locked call**.
    ///
    /// Two separate calls (`recall`, then `last_recall_id`) race: another
    /// client's recall can land in between, and under concurrency two clients
    /// were handed the same `recall_id`, so one client's negative reward buried
    /// the other's memory. Holding the lock for both closes the window.
    ///
    /// The id is `None` when the ledger is disabled or the recall surfaced
    /// nothing to reward.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] on recall failure.
    pub async fn recall_with_domains_and_id(
        &self,
        query: &str,
        limit: usize,
        domains: Vec<String>,
        cross_domain: bool,
    ) -> Result<(Vec<ResonanceResult>, Option<u64>)> {
        let scope = RecallScope {
            domains,
            cross_domain,
            include_shared: true,
            include_unsorted: true,
            // Quarantine is read here, at the one place a recall scope is
            // built for the HTTP and mirror surfaces. A failure to list
            // domains must not fail the recall: it degrades to no exclusions,
            // which is today's behaviour rather than an outage.
            quarantined: self.quarantined_domains().await,
        };
        let mut retrieval = self.retrieval.lock().await;
        let results = if Self::wave_enabled() {
            retrieval.recall_stimulated_scoped(query, limit, &scope).await?
        } else {
            retrieval.recall_scoped(query, limit, &scope).await?
        };
        // Read the id while still holding the lock.
        let recall_id = retrieval.last_recall_id();
        Ok((results, recall_id))
    }

    /// Names of domains whose `Domain.quarantine` flag is set.
    ///
    /// Best-effort: a listing failure yields no exclusions rather than failing
    /// the recall, because degradation is preferred to an outage and this is
    /// today's behaviour.
    async fn quarantined_domains(&self) -> Vec<String> {
        match self.domain_list(true).await {
            Ok(domains) => domains.into_iter().map(|domain| domain.name).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Convenience for the CLI `--domain d1,d2 [--cross-domain]` flags.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] on recall failure.
    pub async fn recall_with_domains(
        &self,
        query: &str,
        limit: usize,
        domains: Vec<String>,
        cross_domain: bool,
    ) -> Result<Vec<ResonanceResult>> {
        self.recall_scoped(
            query,
            limit,
            &RecallScope {
                domains,
                cross_domain,
                include_shared: true,
                include_unsorted: true,
                quarantined: self.quarantined_domains().await,
            },
        )
        .await
    }

    /// Protocol `recall`: oversampled recall formatted as memory snippets.
    ///
    /// Fetches `limit * 2` candidates via [`Cli::recall`] (oversample for
    /// resonance scoring, per the Tool-Call Protocol doc), truncates to
    /// `limit`, and formats each as:
    /// `[Memory: {first 60 chars} (relevance: {resonance:.2})]\n{episode}
    /// [importance: {x:.2}]`.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] when embedding, the vector search, or
    /// candidate decoding fails.
    pub async fn recall_protocol(&self, query: &str, limit: usize) -> Result<String> {
        let start = std::time::Instant::now();
        let out = self.recall_protocol_inner(query, limit).await;
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match &out {
            Ok(_) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "recall_protocol",
                true,
                "",
                ms,
            ),
            Err(e) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "recall_protocol",
                false,
                &e.to_string(),
                ms,
            ),
        }
        out
    }

    /// Inner recall-protocol implementation (kept separate so telemetry
    /// wraps exactly one call site).
    async fn recall_protocol_inner(&self, query: &str, limit: usize) -> Result<String> {
        let oversampled = self.recall(query, limit.saturating_mul(2)).await?;
        let top: Vec<_> = oversampled.into_iter().take(limit).collect();
        // No memory clears the relevance floor: answer honestly instead of
        // returning an empty string.
        if top.is_empty() {
            return Ok("I don't know".to_string());
        }
        // Read the compat flag once per render, not per row, and branch only
        // here in the CLI renderer — never in the retrieval pipeline.
        let flat = seq_flat_enabled();
        let mut out = String::new();
        for r in top {
            let snippet: String = r.episode_raw.chars().take(60).collect();
            out.push_str(&format!(
                "[Memory: {} (relevance: {:.2})]\n{} [importance: {:.2}]\n",
                snippet, r.resonance_score, r.episode_raw, r.importance_score
            ));
            if let Some(annotation) = render_row_annotation(&r, flat) {
                // Order is on the row now: zero extra DB reads for this hit.
                out.push_str(&annotation);
            } else if let Some(seq) = self.sequence_info(r.engram_id).await {
                // Legacy rows have no stored order: the walk path still
                // annotates them (best-effort, no error).
                out.push_str(&render_legacy_annotation(&seq));
            }
        }
        Ok(out)
    }

    // NOTE: `Cli` intentionally exposes NO `contradiction_check` method.
    // Checking a claim needs a claim embedding (embedder) + an emotional
    // tone tag (tagger) + storage-backed vector search + a
    // `ContradictionDetector`, and `Cli` owns none of the three providers
    // directly (its embedder/tagger handles live inside the ingestion and
    // retrieval pipelines). The protocol `contradiction_check` tool is
    // therefore implemented in the `mnemos-mcp-protocol` crate, which owns
    // `detector + embedder + tagger + storage` and calls into [`Cli`]
    // only for recall/consolidation. See that crate's docs.

    /// Apply a scalar reward `score` to edge weights via Adam.
    ///
    /// An empty `attributions` slice falls back to the seed contributions
    /// recorded by the latest [`Cli::recall`].
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError`] for forward compatibility with fallible
    /// weight stores (currently infallible).
    pub async fn reward(&self, attributions: &[f64], score: f64) -> Result<()> {
        self.retrieval.lock().await.reward(attributions, score).await
    }

    /// Parallel-safe reward via ledger `recall_id` (always on).
    ///
    /// The `recall_id` must be from a prior `recall`/`recall_protocol` in this
    /// process. Falls back to `reward([], score)` when the id is unknown.
    pub async fn reward_with_id(&self, recall_id: u64, score: f64) -> Result<()> {
        self.retrieval.lock().await.reward_with_id(recall_id, score).await
    }

    /// Last ledger recall id, if at least one `recall` ran (always on now).
    pub async fn last_recall_id(&self) -> Option<u64> {
        self.retrieval.lock().await.last_recall_id()
    }

    /// Whether spreading-activation recall is enabled (always on unless
    /// `MNEMOS_RECALL_WAVE=0/false/no/off` explicitly disables it).
    fn wave_enabled() -> bool {
        match std::env::var("MNEMOS_RECALL_WAVE").ok().as_deref().map(str::trim) {
            None | Some("") => true,
            Some(v) => !matches!(
                v.to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            ),
        }
    }

    /// Aggregate node counts via the single [`get_memory_stats`] query
    /// against the facade's own [`Storage`] handle.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when the query fails to build or
    /// the `HelixDB` request fails.
    pub async fn stats(&self) -> Result<MemoryStats> {
        let start = std::time::Instant::now();
        let request = get_memory_stats().map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let stats = MemoryStats {
            total_engrams: count_binding(&response, "engrams"),
            contradictions: count_binding(&response, "contradicted"),
            concepts: count_binding(&response, "concepts"),
            identities: count_binding(&response, "identities"),
        };
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        mnemos_telemetry::global().record_with_latency("mnemos-cli", "stats", true, &format!("engrams={} concepts={}", stats.total_engrams, stats.concepts), ms);
        mnemos_telemetry::global().record_system_stats(serde_json::to_value(&stats).unwrap_or_default());
        Ok(stats)
    }
}
