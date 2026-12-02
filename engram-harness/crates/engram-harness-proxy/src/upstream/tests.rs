//! `resolve`: the two upstream shapes, and the joining bug each one prevents.

use super::Upstream;

#[test]
fn prefix_base_joins_with_exactly_one_slash() {
    let chat = Upstream::prefix("chat", "https://api.openai.com/v1", "");
    assert_eq!(
        chat.resolve("/chat/completions").as_deref(),
        Some("https://api.openai.com/v1/chat/completions")
    );
    // A trailing slash on the base must not double it.
    let trailing = Upstream::prefix("chat", "https://api.openai.com/v1/", "");
    assert_eq!(
        trailing.resolve("/chat/completions").as_deref(),
        Some("https://api.openai.com/v1/chat/completions")
    );
}

#[test]
fn caller_keeping_the_base_prefix_resolves_to_the_same_url() {
    let chat = Upstream::prefix("chat", "https://api.x.ai/v1", "");
    assert_eq!(
        chat.resolve("/chat/completions").as_deref(),
        chat.resolve("/v1/chat/completions").as_deref()
    );
}

#[test]
fn endpoint_base_is_returned_unchanged() {
    let decisions = Upstream::endpoint("decisions", "https://api.inceptionlabs.ai/v1/decisions", "");
    // The bug: appending would give `/v1/decisions/v1/systemone`, which 404s and
    // looks exactly like a provider outage.
    assert_eq!(
        decisions.resolve("/v1/systemone").as_deref(),
        Some("https://api.inceptionlabs.ai/v1/decisions")
    );
    assert_eq!(
        decisions.resolve("/v1/models").as_deref(),
        Some("https://api.inceptionlabs.ai/v1/decisions")
    );
}

#[test]
fn path_prefix_is_derived_not_hardcoded() {
    assert_eq!(
        Upstream::prefix("chat", "https://api.openai.com/v1", "").path_prefix(),
        "/v1"
    );
    assert_eq!(
        Upstream::prefix("chat", "https://host/v1beta/openai/", "").path_prefix(),
        "/v1beta/openai"
    );
    assert_eq!(
        Upstream::prefix("chat", "https://api.typesafe.ai", "").path_prefix(),
        ""
    );
}

#[test]
fn a_prefix_does_not_eat_a_longer_segment() {
    let chat = Upstream::prefix("chat", "https://host/v1", "");
    // `/v1` must not match the `/v1beta` segment.
    assert_eq!(
        chat.resolve("/v1beta/openai/chat/completions").as_deref(),
        Some("https://host/v1/v1beta/openai/chat/completions")
    );
}

#[test]
fn query_and_trailing_slash_are_stripped() {
    let embeddings = Upstream::prefix("embeddings", "https://api.openai.com/v1", "");
    assert_eq!(
        embeddings.resolve("/embeddings?x=1").as_deref(),
        Some("https://api.openai.com/v1/embeddings")
    );
}

#[test]
fn an_empty_base_resolves_to_nothing() {
    let unset = Upstream::prefix("chat", "", "");
    assert_eq!(unset.resolve("/chat/completions"), None);
}

#[test]
fn debug_does_not_print_the_key() {
    let upstream = Upstream::prefix("chat", "https://api.openai.com/v1", "sk-must-not-leak");
    let rendered = format!("{upstream:?}");
    assert!(!rendered.contains("sk-must-not-leak"));
    assert!(rendered.contains("<redacted>"));
}
