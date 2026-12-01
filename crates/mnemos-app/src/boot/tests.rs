//! `boot.rs` tests, split out to keep `boot.rs` under the 500-line cap.
//!
//! These cover the index-stamp state machine, which decides whether a boot
//! runs setup, trusts the stamp, or refuses because the stored vector
//! dimension disagrees with the configured one — the check that stops a
//! daemon serving recall against an index it cannot use.

use super::*;

#[test]
fn stamp_state_covers_all_five_cases() {
    let dim = 384;
    assert_eq!(stamp_state(None, dim), StampState::Fresh);
    assert_eq!(stamp_state(Some("not json"), dim), StampState::Fresh);
    assert_eq!(
        stamp_state(Some(r#"{"version":2,"dim":384,"at":"2026-01-01T00:00:00Z"}"#), dim),
        StampState::Current
    );
    assert_eq!(
        stamp_state(Some(r#"{"version":1,"dim":384}"#), dim),
        StampState::Upgrade
    );
    assert_eq!(
        stamp_state(Some(r#"{"version":2,"dim":1536}"#), dim),
        StampState::DimMismatch {
            stored: 1536,
            configured: 384,
        }
    );
}

#[test]
fn stamp_state_refuses_dim_mismatch_before_upgrade() {
    assert_eq!(
        stamp_state(Some(r#"{"version":1,"dim":1536}"#), 384),
        StampState::DimMismatch {
            stored: 1536,
            configured: 384,
        }
    );
    // A stamp with no dim/version fields is treated as unparseable.
    assert_eq!(stamp_state(Some("{}"), 384), StampState::Fresh);
}
