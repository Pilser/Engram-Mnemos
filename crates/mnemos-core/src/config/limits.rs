//! HTTP request-body limits.
//!
//! Two independent limits exist and are deliberately not interchangeable:
//!
//! - [`DEFAULT_MAX_BODY_BYTES`] / `MNEMOS_MAX_BODY_BYTES` caps a *buffered JSON
//!   request body* on `/cli` and the HTTP mirror routes. It is enforced by
//!   `mnemos-mcp-http::body_limit` before and during the read.
//! - `MNEMOS_ARTIFACTS_MAX_BYTES` (see `ArtifactsConfig::max_bytes`) caps *one
//!   artifact*: inline bytes, server-side paths, and the streaming
//!   `POST /artifact` route. The streaming route is exempt from the JSON cap
//!   precisely because it never buffers the body.

use crate::config::parse_num_env;

/// Default ceiling for a buffered JSON request body (8 MiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// `MNEMOS_MAX_BODY_BYTES`: JSON request-body limit, in bytes.
///
/// Unset or malformed values fall back to [`DEFAULT_MAX_BODY_BYTES`]. This
/// does NOT apply to `POST /artifact`, which streams to the CAS.
#[must_use]
pub fn max_body_bytes_from_env() -> usize {
    parse_num_env("MNEMOS_MAX_BODY_BYTES", DEFAULT_MAX_BODY_BYTES)
}
