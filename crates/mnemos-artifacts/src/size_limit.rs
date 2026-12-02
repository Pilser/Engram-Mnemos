//! The single-artifact ceiling (`MNEMOS_ARTIFACTS_MAX_BYTES`).
//!
//! This is NOT the HTTP JSON body limit (`MNEMOS_MAX_BODY_BYTES`, 8 MiB):
//! a streamed upload or a server-side path may carry a much larger file.
//! The check runs before any CAS write so an oversized payload never lands
//! on disk.

use mnemos_core::{MnemosError, Result};

/// Refuse a payload larger than `max_bytes`, naming both sizes in the error.
pub(crate) fn check_artifact_size(size_bytes: i64, max_bytes: i64) -> Result<()> {
    if size_bytes > max_bytes {
        return Err(MnemosError::ArtifactTooLarge {
            size_bytes,
            max_bytes,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The byte check is pure, so it is testable without a database or an
    /// embedder.
    #[test]
    fn oversized_bytes_are_rejected_and_the_exact_limit_is_allowed() {
        let limit = 1024_i64;
        check_artifact_size(limit, limit).expect("exactly at the limit is allowed");
        let error = match check_artifact_size(limit + 1, limit) {
            Ok(()) => panic!("oversized artifact must be refused"),
            Err(error) => error,
        };
        match error {
            MnemosError::ArtifactTooLarge {
                size_bytes,
                max_bytes,
            } => {
                assert_eq!(size_bytes, limit + 1);
                assert_eq!(max_bytes, limit);
            }
            other => panic!("expected ArtifactTooLarge, got {other:?}"),
        }
        let message = error.to_string();
        assert!(message.contains("MNEMOS_ARTIFACTS_MAX_BYTES"));
        assert!(message.contains("1025"));
    }
}
