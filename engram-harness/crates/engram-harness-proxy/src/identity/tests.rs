//! One shared socket, so the header is the only identity.

use std::path::Path;

use super::{identity, PeerIdentity, INSTANCE_HEADER};
use crate::ProxyError;

/// The one shared provider socket every container mounts.
fn peer() -> PeerIdentity {
    PeerIdentity::from_socket(Path::new("/run/wrap/provider.sock"))
}

#[test]
fn the_header_identifies_the_caller() {
    let id = identity(&peer(), Some("acme-1")).expect("identity");
    assert_eq!(id.as_str(), "acme-1");
}

#[test]
fn a_dashless_uuid_header_is_accepted_verbatim() {
    let raw = "550e8400e29b41d4a716446655440000";
    let id = identity(&peer(), Some(raw)).expect("identity");
    assert_eq!(id.as_str(), raw);
}

#[test]
fn a_missing_header_is_refused_and_says_why() {
    // The socket is shared, so with no header there is nothing to attribute the
    // request to. This must be an error, never a silent default.
    let error = identity(&peer(), None).expect_err("must refuse");
    assert_eq!(error.status(), 403);
    match error {
        ProxyError::Identity { reason } => {
            assert!(reason.contains(INSTANCE_HEADER), "names the header: {reason}");
            assert!(reason.contains("provider.sock"), "names the socket: {reason}");
        }
        other => panic!("expected Identity, got {other:?}"),
    }
}

#[test]
fn an_invalid_header_is_refused_with_the_id_error() {
    let error = identity(&peer(), Some("ACME-1")).expect_err("must refuse");
    assert_eq!(error.status(), 403);
    match error {
        ProxyError::Identity { reason } => {
            assert!(reason.contains(INSTANCE_HEADER), "{reason}");
            assert!(reason.contains("ACME-1"), "{reason}");
        }
        other => panic!("expected Identity, got {other:?}"),
    }
}

#[test]
fn an_empty_header_is_treated_as_absent() {
    let error = identity(&peer(), Some("   ")).expect_err("must refuse");
    assert_eq!(error.status(), 403);
}
