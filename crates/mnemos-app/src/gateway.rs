//! Decision-gateway construction for the daemon.
//!
//! Kept out of `boot.rs` so that file stays under the 500-line limit. The
//! gateway is optional: when `DecisionsConfig::enabled` is false, or a provider
//! cannot be built, `None` is returned and every ingest path falls back to its
//! documented defaults — the engine keeps working, degraded.

use std::sync::Arc;

use mnemos_core::DecisionsConfig;
use mnemos_decision_gateway::{Gateway, SystemOneProvider};

/// Build the gateway, or `None` when decisions are disabled or misconfigured.
///
/// A misconfiguration is reported on stderr rather than failing startup: a
/// daemon that cannot reach a provider is degraded, not broken, and refusing to
/// boot would take memory unavailable because a model endpoint is.
#[must_use]
pub fn build_gateway(config: &DecisionsConfig) -> Option<Arc<Gateway>> {
    if !config.enabled {
        return None;
    }
    match SystemOneProvider::from_config(config) {
        Ok(provider) => match Gateway::new(config, Box::new(provider)) {
            Ok(gateway) => Some(Arc::new(gateway)),
            Err(error) => {
                warn(&error);
                None
            }
        },
        Err(error) => {
            warn(&error);
            None
        }
    }
}

fn warn(error: &dyn std::fmt::Display) {
    eprintln!(
        "engram: warning: decision gateway disabled ({error}); \
         ingest will use documented defaults"
    );
    mnemos_telemetry::global().record(
        "mnemos-app",
        "gateway.build",
        false,
        &error.to_string(),
    );
}
