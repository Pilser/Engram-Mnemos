//! Upstream URLs: one endpoint plus the credential the proxy injects.
//!
//! Two shapes, and the difference is the bug this module exists to prevent. A
//! *prefix* base (`https://api.openai.com/v1`) continues under the request path.
//! An *endpoint* base (`https://api.inceptionlabs.ai/v1/decisions`) **is** the
//! URL. Joining a path onto the second produced `/v1/decisions/v1/systemone`,
//! which 404s and looks exactly like a provider outage. That bug was fixed twice
//! in Engram; this is the server-side copy of the fix.

/// One provider endpoint plus the credential injected outbound.
///
/// `Debug` is written by hand: deriving it would print the key into any log line
/// that formats a config, and the key must not leave the harness process.
#[derive(Clone, PartialEq, Eq)]
pub struct Upstream {
    /// `chat`, `embeddings` or `decisions` — the name [`crate::owner`] returns.
    pub name: &'static str,
    /// Provider base URL, with or without a path.
    pub base_url: String,
    /// Bearer injected outbound. Empty is allowed — local unauthenticated
    /// servers exist — and then no `Authorization` header is produced.
    pub api_key: String,
    /// `true` when `base_url` names the endpoint itself rather than an API root
    /// that request paths continue under.
    pub is_endpoint: bool,
}

impl std::fmt::Debug for Upstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upstream")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field("is_endpoint", &self.is_endpoint)
            .finish()
    }
}

impl Upstream {
    /// A prefix-shaped upstream: request paths continue under `base_url`.
    #[must_use]
    pub fn prefix(name: &'static str, base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            name,
            base_url: base_url.into(),
            api_key: api_key.into(),
            is_endpoint: false,
        }
    }

    /// An endpoint-shaped upstream: `base_url` **is** the URL, paths are ignored.
    #[must_use]
    pub fn endpoint(
        name: &'static str,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            name,
            base_url: base_url.into(),
            api_key: api_key.into(),
            is_endpoint: true,
        }
    }

    /// Path component of `base_url`, e.g. `/v1` or `/v1beta/openai`.
    ///
    /// Derived, never hardcoded: a base of `https://api.x.ai/v1` must yield
    /// `/v1/...` for the same code that serves `https://api.openai.com/v1`.
    #[must_use]
    pub fn path_prefix(&self) -> String {
        let after_scheme = self
            .base_url
            .split_once("://")
            .map_or(self.base_url.as_str(), |(_scheme, rest)| rest);
        // A query or fragment in a base URL is not a path; drop both before
        // splitting on the authority's first slash.
        let after_scheme = after_scheme.split('?').next().unwrap_or(after_scheme);
        let after_scheme = after_scheme.split('#').next().unwrap_or(after_scheme);
        let path = after_scheme
            .split_once('/')
            .map_or("", |(_authority, path)| path);
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() {
            String::new()
        } else {
            format!("/{trimmed}")
        }
    }

    /// Upstream URL for a request path, or `None` when this upstream cannot take
    /// it (no base configured, or nothing left after the base prefix).
    ///
    /// Endpoint-shaped upstreams ignore the path entirely: there is one URL and
    /// every decision goes to it. Prefix-shaped ones join base and path, dropping
    /// the base's own prefix first if the caller kept it — Engram posts bare
    /// suffixes, but a caller that kept `/v1/...` must resolve to the same place.
    #[must_use]
    pub fn resolve(&self, path: &str) -> Option<String> {
        let base = self.base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return None;
        }
        if self.is_endpoint {
            return Some(base.to_owned());
        }
        let path = path.split('?').next().unwrap_or(path);
        let path = path.split('#').next().unwrap_or(path);
        let path = path.trim_end_matches('/');
        let prefix = self.path_prefix();
        let suffix = if prefix.is_empty() {
            path
        } else {
            match path.strip_prefix(prefix.as_str()) {
                // Only strip a whole segment: `/v1` must not eat `/v1beta`.
                Some(rest) if rest.is_empty() || rest.starts_with('/') => rest,
                _ => path,
            }
        };
        if suffix.is_empty() {
            // A bare `/` POST is answered with a `307` by providers, and no
            // client here follows redirects: refuse instead of sending it.
            return None;
        }
        if suffix.starts_with('/') {
            Some(format!("{base}{suffix}"))
        } else {
            Some(format!("{base}/{suffix}"))
        }
    }
}

#[cfg(test)]
mod tests;
