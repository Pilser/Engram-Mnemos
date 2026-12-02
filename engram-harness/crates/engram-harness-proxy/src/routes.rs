//! Which paths the provider socket accepts.
//!
//! A provider socket is not a general proxy. Accepting an arbitrary path would
//! let anything reachable from a container use this socket as an open relay with
//! the deployment's provider key — the exact thing the split socket exists to
//! prevent. So the list is explicit and short, and anything else is a `404`
//! naming what is allowed.

/// Path suffix → owning upstream. Matched on the **tail** of the request path
/// because Engram sends the base path too (`/v1/chat/completions`).
pub const ROUTES: &[(&str, &str)] = &[
    ("/chat/completions", "chat"),
    ("/embeddings", "embeddings"),
    ("/v1/systemone", "decisions"),
    ("/v1/models", "decisions"),
];

/// Strip the query, the fragment and any trailing slash from a request path.
///
/// Separated out so [`owner`] and the forwarding path agree byte for byte about
/// what "the path" means; two normalisations would drift.
#[must_use]
pub fn clean(path: &str) -> &str {
    let path = path.split('?').next().unwrap_or(path);
    let path = path.split('#').next().unwrap_or(path);
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/"
    } else {
        trimmed
    }
}

/// The owning upstream name for an allowed path, else `None`.
///
/// Matching is on the tail, so `/v1/chat/completions` and `/chat/completions`
/// both resolve to `chat`. Every suffix begins with `/`, so a plain `ends_with`
/// cannot match inside a longer segment: `/xchat/completions` does not end with
/// `/chat/completions`, because the byte before `chat` is `x`, not `/`.
#[must_use]
pub fn owner(path: &str) -> Option<&'static str> {
    let clean = clean(path);
    ROUTES
        .iter()
        .find(|(suffix, _)| clean.ends_with(suffix))
        .map(|(_, upstream)| *upstream)
}

/// The allow-list, for the `404` body and `GET /health`. A refusal without the
/// list is not actionable.
#[must_use]
pub fn allowed_paths() -> Vec<&'static str> {
    ROUTES.iter().map(|(suffix, _)| *suffix).collect()
}

#[cfg(test)]
mod tests;
