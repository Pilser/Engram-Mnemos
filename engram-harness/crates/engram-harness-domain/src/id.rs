//! The external id contract: validate, never rewrite.
//!
//! See `docs/contracts/external-id.md`. The slug is byte-identical to the id an
//! external service sent; no normalising branch exists in this workspace.

use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

/// A validated external id. Construct only through [`validate_external_id`].
///
/// The field is private on purpose: an unvalidated id must be unrepresentable.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct ExternalId(String);

impl ExternalId {
    /// The validated id, unchanged. `slug == external_id` under this contract.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Named refusals from [`validate_external_id`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdError {
    /// Empty input.
    #[error("empty instance id")]
    Empty,
    /// More than 32 bytes. Carries the byte length for the 422 response.
    #[error("instance id is {len} bytes; expected at most 32")]
    TooLong {
        /// Byte length of the rejected id.
        len: usize,
    },
    /// A character outside `[a-z0-9-]`. Carries the offending character.
    #[error("invalid character {ch:?} in instance id; expected [a-z0-9-]")]
    Charset {
        /// The offending character.
        ch: char,
    },
    /// Leading or trailing dash.
    #[error("instance id must not begin or end with a dash")]
    DashEdge,
}

/// Validate an external id: `[a-z0-9-]{1,32}`, no leading or trailing dash.
///
/// This mirrors `mnemos_core::config::is_valid_instance_id` clause for clause. A
/// dashed UUID is 36 bytes and is refused as [`IdError::TooLong`]; it is never
/// stripped of dashes or otherwise rewritten.
///
/// # Errors
/// [`IdError::Empty`], [`IdError::TooLong`], [`IdError::Charset`], [`IdError::DashEdge`].
pub fn validate_external_id(raw: &str) -> Result<ExternalId, IdError> {
    if raw.is_empty() {
        return Err(IdError::Empty);
    }
    if raw.len() > 32 {
        return Err(IdError::TooLong { len: raw.len() });
    }
    for ch in raw.chars() {
        if !(ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-') {
            return Err(IdError::Charset { ch });
        }
    }
    if raw.starts_with('-') || raw.ends_with('-') {
        return Err(IdError::DashEdge);
    }
    Ok(ExternalId(raw.to_owned()))
}

impl<'de> Deserialize<'de> for ExternalId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        validate_external_id(&raw).map_err(serde::de::Error::custom)
    }
}
