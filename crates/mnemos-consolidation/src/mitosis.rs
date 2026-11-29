//! Mitosis candidate detection (no splitting yet).

use crate::queries::get_mitosis_candidates;
use crate::{response_count, ConsolidationPipeline};
use mnemos_core::{MnemosError, Result};
use serde_json::Value;

impl ConsolidationPipeline {
    /// Detect mitosis candidates: concepts with `source_count >=
    /// config.mitosis_min_engrams`.
    ///
    /// Detection only; splitting a concept is a later enhancement. Returns
    /// the number of candidate concepts.
    ///
    /// # Errors
    ///
    /// Returns [`MnemosError::Storage`] when the `HelixDB` query fails.
    pub async fn run_mitosis(&self) -> Result<u64> {
        let request = get_mitosis_candidates(self.config.mitosis_min_engrams)
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        let response: Value = self
            .storage
            .client()
            .query(request)
            .send()
            .await
            .map_err(|e| MnemosError::Storage(e.to_string()))?;
        Ok(response_count(&response, "concepts"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mnemos_core::ConsolidationConfig;
    use mnemos_storage::Storage;

    #[tokio::test]
    #[ignore = "requires live HelixDB at http://localhost:6969"]
    async fn live_run_mitosis_returns_count() {
        let storage =
            Storage::new("http://localhost:6969", "mnemos").expect("storage builds without I/O");
        let pipeline = ConsolidationPipeline::new(storage, ConsolidationConfig::default());
        let count = pipeline.run_mitosis().await.expect("mitosis against live DB");
        let _ = count;
    }
}
