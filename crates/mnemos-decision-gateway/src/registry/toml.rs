//! TOML for the decision registry.
//!
//! Backed by the `toml` crate rather than a hand-written reader. The registry
//! is the one place a deployment writes provider URLs, models and auth, so a
//! parser that quietly mishandles a value there is a configuration bug that
//! only surfaces as a provider failure much later. `toml` 0.8 is already in
//! the dependency graph, so this costs no new download.
//!
//! `toml::Value` implements `Serialize`, so going through `serde_json` gives
//! the shape `from_value` expects: arrays of tables stay arrays, inline tables
//! stay objects, and no bespoke converter has to be maintained.

use serde_json::Value;

use crate::{GatewayError, Result};

/// Parse TOML into the JSON value shape `from_value` expects.
pub(super) fn parse(text: &str) -> Result<Value> {
    let parsed: toml::Value = toml::from_str(text)
        .map_err(|err| GatewayError::Config(format!("decision config: {err}")))?;
    serde_json::to_value(parsed)
        .map_err(|err| GatewayError::Config(format!("decision config shape: {err}")))
}
