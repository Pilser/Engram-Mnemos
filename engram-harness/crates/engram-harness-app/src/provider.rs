//! Provider upstreams for the egress proxy.
//!
//! WP-H04 deliberately takes its upstreams from the caller: the proxy crate owns
//! routing, the credential and the allow-list, not the deployment's env. This
//! module is that one caller. It reads the harness-side provider variables from
//! `docs/contracts/env-split.md` and turns them into a [`ProxyConfig`].
//!
//! Chat and embeddings are **prefix-shaped** (an API root that request paths
//! continue under); decisions is **endpoint-shaped** (the base is the URL). That
//! distinction is the bug WP-H04 documents: appending a path to an endpoint base
//! 404s and reads like a provider outage.
//!
//! A decisions endpoint is never guessed. No `MNEMOS_DECISION_BASE_URL` means no
//! decisions upstream, and the proxy answers `503 no decisions provider
//! configured` — honest, rather than inventing a vendor URL.

use std::path::PathBuf;

use engram_harness_proxy::{ProxyConfig, Upstream};

/// Default chat/embeddings API root. Only used when the variable is unset.
pub const DEFAULT_OPENAI_BASE: &str = "https://api.openai.com/v1";

/// A non-empty, trimmed environment value.
fn value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
}

/// A base URL with its contract default.
fn base(key: &str, default: &str) -> String {
    value(key).unwrap_or_else(|| default.to_owned())
}

/// A credential, or the empty string.
///
/// Empty is allowed downstream: a locally hosted provider needs no key, and
/// `Upstream` then emits no `Authorization` header. It is never `None`, so the
/// difference between "no key" and "no upstream" stays visible.
fn credential(key: &str) -> String {
    value(key).unwrap_or_default()
}

/// Build the proxy configuration for the harness's one provider socket.
#[must_use]
pub fn proxy_config(socket: PathBuf) -> ProxyConfig {
    let mut cfg = ProxyConfig::new(socket);

    let chat_base = base("OPENAI_BASE_URL", DEFAULT_OPENAI_BASE);
    let embeddings_base = base("EMBEDDING_BASE_URL", &chat_base);
    let key = credential("OPENAI_API_KEY");

    cfg.chat = Some(Upstream::prefix("chat", chat_base, key.clone()));
    cfg.embeddings = Some(Upstream::prefix("embeddings", embeddings_base, key));
    cfg.decisions = value("MNEMOS_DECISION_BASE_URL").map(|decisions| {
        Upstream::endpoint(
            "decisions",
            decisions,
            credential("MNEMOS_DECISION_API_KEY"),
        )
    });

    cfg
}
