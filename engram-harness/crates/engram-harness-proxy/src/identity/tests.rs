//! The socket path is the authority; the header only corroborates.

use std::path::Path;

use super::{identity, PeerIdentity, INSTANCE_HEADER};
use crate::ProxyError;

fn peer(stem: &str) -> PeerIdentity {
    PeerIdentity::from_socket(&Path::new("/run/wrap").join(format!("{stem}.sock")))
}

#[test]
fn the_socket_path_identifies_the_caller_with_no_header() {
    let id = identity(&peer("acme-1"), None).expect("identity");
    assert_eq!(id.as_str(), "acme-1");
}

#[test]
fn a_matching_header_is_accepted() {
    let id = identity(&peer("acme-1"), Some("acme-1")).expect("identity");
    assert_eq!(id.as_str(), "acme-1");
}

#[test]
fn a_mismatched_header_is_a_403_naming_both() {
    let error = identity(&peer("acme-1"), Some("other-9")).expect_err("must refuse");
    assert_eq!(error.status(), 403);
    match error {
        ProxyError::IdentityMismatch { socket, header } => {
            assert_eq!(socket, "acme-1");
            assert_eq!(header, "other-9");
        }
        other => panic!("expected IdentityMismatch, got {other:?}"),
    }
}

#[test]
fn an_invalid_header_does_not_override_a_valid_socket() {
    // The socket is the authority: an unusable header is corroboration that
    // cannot be checked, not a reason to refuse a correctly-dialled request.
    let id = identity(&peer("acme-1"), Some("NOT AN ID")).expect("identity");
    assert_eq!(id.as_str(), "acme-1");
}

#[test]
fn an_unusable_socket_stem_falls_back_to_the_header() {
    // A host-side deployment or a test may bind a socket whose stem is not an
    // id. There the header is the only signal left, so it is used.
    let malformed = PeerIdentity::from_socket(Path::new("/run/wrap/provider_.sock"));
    let id = identity(&malformed, Some("acme-1")).expect("identity");
    assert_eq!(id.as_str(), "acme-1");
}

#[test]
fn neither_source_is_a_named_refusal() {
    let error = identity(&peer("Bad_Id"), None).expect_err("must refuse");
    assert_eq!(error.status(), 403);
    assert_eq!(error.kind(), "identity_unresolved");
    assert!(error.to_string().contains(INSTANCE_HEADER));
}

#[test]
fn the_header_name_matches_what_engram_sends() {
    // `mnemos_core::INSTANCE_HEADER`; the harness must not depend on Engram, so
    // the literal is asserted here instead.
    assert_eq!(INSTANCE_HEADER, "X-Engram-Instance");
}
