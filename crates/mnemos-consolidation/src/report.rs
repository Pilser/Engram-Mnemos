//! Per-domain counter recording on the core [`ConsolidationReport`].
//!
//! `ConsolidationReport` lives in `mnemos-core` so every consumer sees the
//! same shape; this module only adds the recording helper and the local
//! [`DecayAction`] vocabulary. A `0` count means the sweep did not attempt
//! that action, not that none were found.

use mnemos_core::{ConsolidationReport, DOMAIN_SHARED};

/// One decision made by the decay sweep for a single engram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecayAction {
    Prune,
    /// Flagged for compaction review. Nothing is summarised: the sweeper has
    /// no LLM provider, so this is a marker, not completed compression.
    Flag,
    Promote,
}

/// Records a decay action into the report's totals **and** its domain bucket,
/// keeping the invariant that the totals equal the sum of the buckets.
pub(crate) trait RecordDecay {
    fn record(&mut self, domain: Option<&str>, action: DecayAction);
}

impl RecordDecay for ConsolidationReport {
    fn record(&mut self, domain: Option<&str>, action: DecayAction) {
        let key = domain.unwrap_or(DOMAIN_SHARED).to_string();
        let bucket = self.by_domain.entry(key).or_default();
        match action {
            DecayAction::Prune => {
                bucket.pruned += 1;
                self.pruned += 1;
            }
            DecayAction::Flag => {
                bucket.compressed += 1;
                self.compressed += 1;
            }
            DecayAction::Promote => {
                bucket.promoted += 1;
                self.promoted += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_counters_accumulate_and_totals_equal_sum() {
        let mut report = ConsolidationReport::default();
        for (domain, action) in [
            (Some("medicine"), DecayAction::Prune),
            (Some("medicine"), DecayAction::Flag),
            (Some("cooking"), DecayAction::Promote),
            (None, DecayAction::Prune),
        ] {
            report.record(domain, action);
        }

        assert_eq!(report.by_domain["medicine"].pruned, 1);
        assert_eq!(report.by_domain["medicine"].compressed, 1);
        assert_eq!(report.by_domain["cooking"].promoted, 1);
        assert_eq!(report.by_domain[DOMAIN_SHARED].pruned, 1);

        assert_eq!(report.pruned, report.by_domain.values().map(|c| c.pruned).sum());
        assert_eq!(
            report.compressed,
            report.by_domain.values().map(|c| c.compressed).sum()
        );
        assert_eq!(
            report.promoted,
            report.by_domain.values().map(|c| c.promoted).sum()
        );
    }

    #[test]
    fn report_omits_empty_by_domain() {
        let json = serde_json::to_value(ConsolidationReport::default()).expect("serialises");
        assert!(json.get("by_domain").is_none(), "empty breakdown is omitted");

        let mut report = ConsolidationReport::default();
        report.record(Some("medicine"), DecayAction::Flag);
        let json = serde_json::to_value(report).expect("serialises");
        assert_eq!(json["compressed"], 1, "legacy totals key preserved");
        assert_eq!(json["by_domain"]["medicine"]["compressed"], 1);
    }
}
