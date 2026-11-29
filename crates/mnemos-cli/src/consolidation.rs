use mnemos_core::{ConsolidationReport, MnemosError, Result};

use crate::parse::{parse_node_id, response_rows_concept, ConceptCandidate};
use crate::queries::{connect_defines_edge, create_identity, get_mitosis_candidates_cli};
use crate::Cli;

impl Cli {
    /// Run one consolidation ("sleep") cycle.
    ///
    /// Runs the aggressive path (mitosis splits + contradiction resolution +
    /// identity crystallization) so capabilities stay utilized. Use
    /// `consolidation.consolidate()` directly for decay-only.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when any `HelixDB` query fails.
    pub async fn consolidate(&self) -> Result<ConsolidationReport> {
        self.consolidate_aggressive(true).await
    }

    /// Protocol `consolidate` with an `aggressive` flag.
    ///
    /// When `aggressive` is false, identical to [`Cli::consolidate`].
    /// When true, also runs mitosis splitting (via [`MitosisSplitter`]
    /// if attached) and identity crystallization for overloaded concepts.
    /// Contradiction resolution is best-effort when a detector is attached.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when any `HelixDB` query fails.
    pub async fn consolidate_aggressive(
        &self,
        aggressive: bool,
    ) -> Result<ConsolidationReport> {
        let start = std::time::Instant::now();
        let out = self.consolidate_aggressive_inner(aggressive).await;
        let ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        match &out {
            Ok(_) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "consolidate_aggressive",
                true,
                "",
                ms,
            ),
            Err(e) => mnemos_telemetry::global().record_with_latency(
                "mnemos-cli",
                "consolidate_aggressive",
                false,
                &e.to_string(),
                ms,
            ),
        }
        out
    }

    async fn consolidate_aggressive_inner(&self, aggressive: bool) -> Result<ConsolidationReport> {
        let mut report = self.consolidation.consolidate().await?;
        if !aggressive {
            return Ok(report);
        }
        // Aggressive extras: mitosis + identity + contradiction scan (all best-effort).
        // Cost guard: concepts whose source_count hasn't grown since the last
        // cycle are skipped — no new engrams means no new clusters, identities,
        // or contradictions, so steady-state 24/7 cycles spend ~zero LLM calls.
        let candidates = self.fetch_mitosis_candidates(10).await.unwrap_or_default();
        let mut mitosis_children = 0u64;
        let mut identities_created = 0u64;
        let mut skipped_unchanged = 0u64;
        for cand in &candidates {
            {
                let seen = self.seen_source_counts.lock().await;
                if seen.get(&cand.id).copied().unwrap_or(-1) >= cand.source_count {
                    skipped_unchanged += 1;
                    continue;
                }
            }
            // Mitosis splitting if splitter attached.
            if let Some(splitter) = &self.mitosis {
                match splitter
                    .split_concept(&self.storage, cand.id, &cand.name, 3, 5)
                    .await
                {
                    Ok(r) => mitosis_children += r.children_created,
                    Err(e) => {
                        mnemos_telemetry::global().record(
                            "mnemos-cli",
                            "consolidate_aggressive.mitosis",
                            false,
                            &e.to_string(),
                        );
                    }
                }
            }
            // Identity crystallization: once per concept per daemon lifetime
            // (no duplicate traits when a concept stays overloaded).
            if self.crystallized.lock().await.insert(cand.id) {
                if let Ok(identity_id) = self.crystallize_identity(cand).await {
                    // Link concept -> identity if we created one.
                    let _ = self.link_defines(cand.id, identity_id).await;
                    identities_created += 1;
                }
            }
            // Contradiction scan if detector attached.
            if let Some(detector) = &self.detector {
                if let Err(e) = detector.scan_concept(&self.storage, cand.id).await {
                    mnemos_telemetry::global().record(
                        "mnemos-cli",
                        "consolidate_aggressive.contradiction",
                        false,
                        &e.to_string(),
                    );
                } else {
                    // Re-count contradictions after scan for report.
                    if let Ok(stats) = self.stats().await {
                        report.contradictions_linked = stats.contradictions;
                    }
                }
            }
            // Remember this count so unchanged concepts skip LLM work next cycle.
            self.seen_source_counts
                .lock()
                .await
                .insert(cand.id, cand.source_count);
        }
        mnemos_telemetry::global().record(
            "mnemos-cli",
            "consolidate_aggressive",
            true,
            &format!(
                "candidates={} mitosis_children={} identities={} skipped_unchanged={}",
                candidates.len(),
                mitosis_children,
                identities_created,
                skipped_unchanged,
            ),
        );
        Ok(report)
    }

    async fn fetch_mitosis_candidates(
        &self,
        min_source_count: i64,
    ) -> Result<Vec<ConceptCandidate>> {
        let request = get_mitosis_candidates_cli(min_source_count)
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        Ok(response_rows_concept(&response, "concepts"))
    }

    async fn crystallize_identity(&self, cand: &ConceptCandidate) -> Result<u64> {
        let trait_name = cand.name.clone();
        let value = (0.5 + cand.confidence * 0.5).clamp(0.0, 1.0);
        let stability: f64 = 0.6;
        let last_updated = chrono::Utc::now().to_rfc3339();
        let request = create_identity(trait_name, value, stability, last_updated)
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        parse_node_id(&response)
    }

    async fn link_defines(&self, concept_id: u64, identity_id: u64) -> Result<()> {
        let cid = i64::try_from(concept_id)
            .map_err(|_| MnemosError::Storage(format!("concept id overflow: {concept_id}")))?;
        let iid = i64::try_from(identity_id)
            .map_err(|_| MnemosError::Storage(format!("identity id overflow: {identity_id}")))?;
        let request = connect_defines_edge(cid, iid).map_err(|e| MnemosError::Storage(e.to_string()))?;
        let _: serde_json::Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        Ok(())
    }
}
