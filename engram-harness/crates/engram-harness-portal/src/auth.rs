//! Portal auth.
//!
//! The control plane is more sensitive than the provider proxy: `/cli` can
//! write and `/artifact` can read files. So this is a **separate credential**
//! from any provider key.
//!
//! The portal never inspects, strips, or replaces the `Authorization` header on
//! a pass-through request. Engram keeps its own `MNEMOS_MCP_TOKEN`; the portal's
//! bearer is a second layer that can refuse first. Both see the same header.

use hyper::header::{HeaderMap, AUTHORIZATION};
use hyper::Request;

/// Whether a request may reach a route.
///
/// An absent token means loopback trust only: the check passes, because the
/// listener is bound to a loopback address by configuration (WP-H06). A present
/// token requires an exact `Bearer <token>` match.
///
/// Generic over the body so the same check serves a live connection and a
/// synthetic test request.
#[must_use]
pub fn is_authorized<B>(req: &Request<B>, token: Option<&str>) -> bool {
    is_authorized_headers(req.headers(), token)
}

/// The header-only form, so a test can exercise it without a live connection.
#[must_use]
pub fn is_authorized_headers(headers: &HeaderMap, token: Option<&str>) -> bool {
    let Some(expected) = token.filter(|value| !value.is_empty()) else {
        return true;
    };
    let Some(header) = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    let Some(presented) = header.strip_prefix("Bearer ") else {
        return false;
    };
    // No trimming: a token is compared exactly as presented. Trailing
    // whitespace is a different credential, and silently accepting it makes
    // "Bearer <token> " a second valid spelling of the secret.
    constant_time_eq(presented, expected)
}

/// Compare two byte strings without an early exit on the first mismatch.
///
/// The length difference is folded in rather than returned early, so a wrong
/// length and a wrong byte cost the same. This is not a defence against a
/// network-timed attacker; it is one less shape-dependent branch on a
/// credential path.
fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let mut difference = left.len() ^ right.len();
    let length = left.len().max(right.len());
    for index in 0..length {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        difference |= usize::from(a ^ b);
    }
    difference == 0
}

/// Strip the credential-bearing headers from a response bound for a client.
///
/// Defence in depth: no route is allowed to return a token, but an upstream
/// header copied verbatim could carry one. `set-cookie` is included because a
/// container has no business setting one on a portal response.
#[must_use]
pub fn scrubbable(name: &hyper::header::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "authorization" | "proxy-authorization" | "set-cookie" | "www-authenticate"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    fn headers_with(value: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert(AUTHORIZATION, HeaderValue::from_str(value).expect("header"));
        }
        headers
    }

    #[test]
    fn an_absent_token_means_loopback_trust() {
        assert!(is_authorized_headers(&headers_with(None), None));
        assert!(is_authorized_headers(&headers_with(None), Some("")));
        assert!(is_authorized_headers(&headers_with(Some("Bearer anything")), None));
    }

    #[test]
    fn a_present_token_requires_an_exact_bearer() {
        assert!(is_authorized_headers(
            &headers_with(Some("Bearer s3cret")),
            Some("s3cret")
        ));
        assert!(!is_authorized_headers(
            &headers_with(Some("Bearer s3cret ") ),
            Some("s3cret")
        ));
        assert!(!is_authorized_headers(
            &headers_with(Some("Bearer wrong")),
            Some("s3cret")
        ));
        assert!(!is_authorized_headers(&headers_with(None), Some("s3cret")));
        assert!(!is_authorized_headers(
            &headers_with(Some("Basic s3cret")),
            Some("s3cret")
        ));
        assert!(!is_authorized_headers(
            &headers_with(Some("s3cre")),
            Some("s3cret")
        ));
    }

    #[test]
    fn credential_headers_are_never_relayed_back() {
        for name in ["authorization", "proxy-authorization", "set-cookie", "www-authenticate"] {
            assert!(scrubbable(&hyper::header::HeaderName::from_static(name)));
        }
        assert!(!scrubbable(&hyper::header::CONTENT_TYPE));
    }
}
