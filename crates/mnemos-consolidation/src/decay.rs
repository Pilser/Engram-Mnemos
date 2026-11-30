//! Ebbinghaus decay sweep, optionally scoped to one domain.

use crate::keep::{self, KeepCandidate};
use crate::queries::{
    compress_engram, get_engrams_for_decay_check, get_engrams_for_decay_check_in_domain,
    promote_to_semantic, prune_engram,
};
use crate::report::{DecayAction, RecordDecay};
use crate::{node_param, response_rows, ConsolidationPipeline};
use mnemos_core::{
    parse_timestamp_rfc3339, ConsolidationReport, EngramCandidate, MnemosError, Result,
};
use serde_json::Value;

/// Ebbinghaus retention: `exp(-decay_rate * days / sqrt(activations + 1))`.
///
/// Fresh, frequently activated engrams score near `1.0`; ancient,
/// never-activated ones decay toward `0.0`. Frequent activation slows decay
/// via the `sqrt(activation_count + 1)` divisor.
#[must_use]
pub fn retention(decay_rate: f64, days_elapsed: f64, activation_count: i64) -> f64 {
    ((-decay_rate * days_elapsed) / ((activation_count.max(0) as f64) + 1.0).sqrt()).exp()
}

/// Pure in-scope check for a decay candidate.
///
/// `None` means every domain (the operator default). A scoped sweep accepts
/// only rows carrying that exact domain; rows with no domain at all are
/// legacy and are not claimed by a named scope (the query applies the same
/// equality predicate server-side).
#[must_use]
pub fn domain_in_scope(engram_domain: Option<&str>, scope: Option<&str>) -> bool {
    match scope {
        None => true,
        Some(scope) => engram_domain == Some(scope),
    }
}

impl ConsolidationPipeline {
    /// Decay pass over raw engrams: prune, flag for compaction review, or
    /// promote each one by its Ebbinghaus retention and the configured
    /// thresholds. Every domain is swept; see [`Self::run_decay_scoped`] for
    /// the single-domain form.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when any `HelixDB` query fails.
    pub async fn run_decay(&self) -> Result<ConsolidationReport> {
        self.run_decay_scoped(None).await
    }

    /// Decay pass for one domain. `None` = every domain (operator default).
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when any `HelixDB` query fails.
    pub async fn run_decay_scoped(&self, domain: Option<&str>) -> Result<ConsolidationReport> {
        self.run_decay_scoped_report(domain).await
    }

    /// Same sweep as [`Self::run_decay_scoped`]; the returned report carries
    /// the per-domain breakdown in `by_domain`.
    ///
    /// Clear-cut rows use the deterministic thresholds. Only engrams whose
    /// retention lands in the ambiguous middle are batched into one
    /// `memory_keep` decision; on a gateway failure they too take the
    /// deterministic path, so degraded consolidation is unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when any `HelixDB` query fails.
    pub async fn run_decay_scoped_report(&self, domain: Option<&str>) -> Result<ConsolidationReport> {
        let request = match domain {
            Some(domain) => get_engrams_for_decay_check_in_domain(domain.to_string()),
            None => get_engrams_for_decay_check(),
        }
        .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let engrams: Vec<EngramCandidate> =
            response_rows::<EngramCandidate>(&response, "engrams")
                .into_iter()
                .filter(|engram| domain_in_scope(engram.domain.as_deref(), domain))
                .collect();
        let now = chrono::Utc::now().timestamp() as f64;

        let mut report = ConsolidationReport::default();
        // (index into `engrams`, decision input) for the ambiguous middle only.
        let mut ambiguous: Vec<(usize, KeepCandidate<'_>)> = Vec::new();
        for (index, engram) in engrams.iter().enumerate() {
            let days = (now - parse_timestamp_rfc3339(&engram.timestamp)) / 86400.0;
            let kept = retention(engram.decay_rate, days, engram.activation_count);
            if self.gateway.is_some() && keep::in_ambiguous_band(&self.config, kept) {
                ambiguous.push((
                    index,
                    KeepCandidate {
                        id: engram.id,
                        retention: kept,
                        importance: engram.importance_score,
                        episode_raw: &engram.episode_raw,
                    },
                ));
                continue;
            }
            self.apply_deterministic(engram, kept, &mut report).await?;
        }

        if let Some(gateway) = &self.gateway {
            if !ambiguous.is_empty() {
                let candidates: Vec<KeepCandidate<'_>> =
                    ambiguous.iter().map(|(_, candidate)| candidate.clone()).collect();
                match keep::decide(gateway, &candidates).await {
                    Some(prune_indices) => {
                        for index in prune_indices {
                            let engram_index = ambiguous[index].0;
                            let engram = &engrams[engram_index];
                            let request = prune_engram(node_param(engram.id)?)
                                .map_err(|e| MnemosError::Storage(e.to_string()))?;
                            let _: Value = self
                                .storage
                                .client()
                                .query(request)
                                .send()
                                .await
                                .map_err(|e| MnemosError::Storage(e.to_string()))?;
                            report.record(engram.domain.as_deref(), DecayAction::Prune);
                        }
                    }
                    None => {
                        mnemos_telemetry::global().record(
                            "mnemos-consolidation",
                            "memory_keep.degraded",
                            false,
                            "gateway unavailable; applying deterministic policy to ambiguous rows",
                        );
                        // Degraded == today's behaviour: replay the fixed
                        // thresholds for the rows the decision could not see.
                        for (engram_index, _) in &ambiguous {
                            let engram = &engrams[*engram_index];
                            let days =
                                (now - parse_timestamp_rfc3339(&engram.timestamp)) / 86400.0;
                            let kept =
                                retention(engram.decay_rate, days, engram.activation_count);
                            self.apply_deterministic(engram, kept, &mut report).await?;
                        }
                    }
                }
            }
        }
        Ok(report)
    }

    /// Today's fixed-threshold policy for one engram. Extracted verbatim so
    /// the clear cases and the degraded path share one implementation.
    async fn apply_deterministic(
        &self,
        engram: &EngramCandidate,
        kept: f64,
        report: &mut ConsolidationReport,
    ) -> Result<()> {
        if kept < self.config.prune_retention
            && engram.importance_score < self.config.prune_importance
        {
            let request = prune_engram(node_param(engram.id)?)
                .map_err(|e| MnemosError::Storage(e.to_string()))?;
            let _: Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(|e| MnemosError::Storage(e.to_string()))?;
            report.record(engram.domain.as_deref(), DecayAction::Prune);
        } else if kept < self.config.compress_retention
            && engram.importance_score < self.config.compress_importance
        {
            let request = compress_engram(node_param(engram.id)?)
                .map_err(|e| MnemosError::Storage(e.to_string()))?;
            let _: Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(|e| MnemosError::Storage(e.to_string()))?;
            report.record(engram.domain.as_deref(), DecayAction::Flag);
        } else if kept > self.config.promote_retention
            && engram.activation_count > self.config.promote_min_activations
        {
            let request = promote_to_semantic(node_param(engram.id)?)
                .map_err(|e| MnemosError::Storage(e.to_string()))?;
            let _: Value = self
                .storage
                .client()
                .query(request)
                .send()
                .await
                .map_err(|e| MnemosError::Storage(e.to_string()))?;
            report.record(engram.domain.as_deref(), DecayAction::Promote);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_core::ConsolidationConfig;
    use mnemos_storage::Storage;

    #[test]
    fn fresh_active_retention_near_one() {
        let kept = retention(0.05, 0.0, 10);
        assert!((kept - 1.0).abs() < 1e-9, "fresh engram kept={kept}");
    }

    #[test]
    fn ancient_inactive_retention_near_zero() {
        let kept = retention(0.1, 3650.0, 0);
        assert!(kept < 1e-6, "ancient engram kept={kept}");
    }

    #[test]
    fn activation_slows_decay() {
        let idle = retention(0.1, 30.0, 0);
        let active = retention(0.1, 30.0, 100);
        assert!(
            active > idle,
            "active kept={active} should exceed idle kept={idle}"
        );
    }

    #[test]
    fn unscoped_sweep_accepts_every_domain() {
        assert!(domain_in_scope(Some("medicine"), None));
        assert!(domain_in_scope(Some("cooking"), None));
        assert!(domain_in_scope(None, None));
    }

    #[test]
    fn scoped_sweep_accepts_only_its_domain() {
        assert!(domain_in_scope(Some("medicine"), Some("medicine")));
        assert!(!domain_in_scope(Some("cooking"), Some("medicine")));
        assert!(!domain_in_scope(None, Some("medicine")));
    }

    #[tokio::test]
    #[ignore = "requires live HelixDB at http://localhost:6969"]
    async fn live_run_decay_reports_counts() {
        let storage =
            Storage::new("http://localhost:6969", "mnemos").expect("storage builds without I/O");
        let pipeline = ConsolidationPipeline::new(storage, ConsolidationConfig::default());
        let report = pipeline.run_decay().await.expect("decay against live DB");
        let _ = report;
    }

    #[tokio::test]
    #[ignore = "requires live HelixDB at http://localhost:6969"]
    async fn live_run_decay_scoped_reports_counts() {
        let storage =
            Storage::new("http://localhost:6969", "mnemos").expect("storage builds without I/O");
        let pipeline = ConsolidationPipeline::new(storage, ConsolidationConfig::default());
        let report = pipeline
            .run_decay_scoped(Some("medicine"))
            .await
            .expect("scoped decay against live DB");
        let _ = report;
    }
}
