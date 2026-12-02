//! WP-H04 test 1: the allow-list is exactly four suffixes.

use super::{allowed_paths, clean, owner, ROUTES};

#[test]
fn all_four_suffixes_are_owned() {
    assert_eq!(owner("/chat/completions"), Some("chat"));
    assert_eq!(owner("/embeddings"), Some("embeddings"));
    assert_eq!(owner("/v1/systemone"), Some("decisions"));
    assert_eq!(owner("/v1/models"), Some("decisions"));
}

#[test]
fn the_base_path_engram_keeps_still_routes() {
    // Engram strips its own base, but a caller that kept it must resolve to the
    // same upstream, or the two deployment styles behave differently.
    assert_eq!(owner("/v1/chat/completions"), Some("chat"));
    assert_eq!(owner("/v1/embeddings"), Some("embeddings"));
}

#[test]
fn everything_else_is_refused() {
    for path in [
        "/v1/decisions",
        "/admin",
        "/",
        "/v1",
        "/chat",
        "/v1/completions",
        "/v1/files",
        "/xchat/completions",
    ] {
        assert_eq!(owner(path), None, "{path} must not be allowed");
    }
}

#[test]
fn query_and_fragment_do_not_change_the_owner() {
    assert_eq!(owner("/v1/models?limit=1"), Some("decisions"));
    assert_eq!(owner("/chat/completions#frag"), Some("chat"));
}

#[test]
fn a_trailing_slash_is_cleaned() {
    assert_eq!(owner("/chat/completions/"), Some("chat"));
    assert_eq!(clean("/chat/completions/"), "/chat/completions");
    assert_eq!(clean("/"), "/");
}

#[test]
fn the_refusal_list_matches_the_routes() {
    assert_eq!(allowed_paths(), ROUTES.iter().map(|(suffix, _)| *suffix).collect::<Vec<_>>());
    assert_eq!(allowed_paths().len(), 4);
}
