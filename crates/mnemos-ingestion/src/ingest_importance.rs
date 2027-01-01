//! Importance-override ingest entry point.
//!
//! Split out of `ingest.rs` by concern (500-line cap): this one public
//! entry point delegates to the shared workhorse in `ingest.rs`.

use crate::{seq::SeqFields, IngestionPipeline};
use mnemos_core::{EngramId, EngramType};

impl IngestionPipeline {
    /// Ingest one memory with an optional importance override.
    ///
    /// `Some(v)` clamps `v` into `[0, 1]` and skips the scorer LLM call;
    /// `None` scores via the importance scorer (the Tool-Call-Protocol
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
}
