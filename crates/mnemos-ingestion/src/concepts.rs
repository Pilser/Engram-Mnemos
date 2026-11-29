use crate::{
    parse::{parse_concept_lookup, parse_node_id, parse_source_count, storage_error, to_i64},
    queries::{
        create_concept, get_concept_by_domain_and_name, get_concept_source_count,
        set_concept_source_count,
    },
    IngestionPipeline,
};
use chrono::Utc;
use mnemos_core::{EngramId, ExtractedConcept};

impl IngestionPipeline {
    /// Reuse the `Concept` node with this `(domain, name)` when it exists,
    /// else create it (`source_count` starts at `0`; the increment happens in
    /// [`Self::bump_source_count`] after both edges link). There is no global
    /// name namespace: two domains may each own a concept called `Python`.
    ///
    /// Returns the concept id plus the `source_count` already observed in
    /// the get/create response when available (`None` → fetch in the bump).
    pub(crate) async fn get_or_create_concept(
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
    pub(crate) async fn bump_source_count(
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
    pub(crate) async fn run_contradiction_hook(&self, concept_id: EngramId) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_contradiction::ContradictionDetector;
    use mnemos_storage::Storage;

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
}
