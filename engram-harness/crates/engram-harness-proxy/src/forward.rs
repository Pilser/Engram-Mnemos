//! Forwarding upstream: inject the credential, relay what comes back.
//!
//! Deliberately dumb, per the WP's hard rules: no retry, no cache, no body
//! rewriting, no header pass-through. Engram already owns retry and circuit
//! breaking; a second retry layer multiplies traffic on an outage and turns one
//! provider incident into two.
//!
//! The inbound `Authorization` is **never** forwarded. The container's keys are
//! empty by contract, so forwarding one could only ever carry a stale value, and
//! passing it through would make the socket a credential launderer.

use bytes::Bytes;
use reqwest::header::{ACCEPT, CONTENT_TYPE};

use crate::error::{ProxyError, Result};
use crate::upstream::Upstream;

/// An upstream answer, already reduced to what the caller needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relay {
    /// The provider's status, verbatim. A `401` stays a `401`: rewriting it to
    /// `502` sends Engram's retry logic the wrong signal.
    pub status: u16,
    /// The provider's `Content-Type`, when it sent one.
    pub content_type: Option<String>,
    /// The provider's body, byte for byte.
    pub body: Bytes,
}

/// `POST` the inbound body to a resolved upstream with the injected bearer.
///
/// # Errors
/// [`ProxyError::Unreachable`] for a connect, timeout or body-read failure. A
/// provider `4xx`/`5xx` is **not** an error here — it is a [`Relay`], because
/// Engram decides whether to retry from the status it sees.
pub async fn forward(
    client: &reqwest::Client,
    upstream: &Upstream,
    url: &str,
    body: &[u8],
) -> Result<Relay> {
    let unreachable = |reason: String| ProxyError::Unreachable {
        name: upstream.name.to_owned(),
        reason,
    };

    let mut request = client
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .body(body.to_vec());
    // An empty key means a local, unauthenticated provider. Emitting
    // `Authorization: Bearer ` would be rejected by most of them.
    if !upstream.api_key.is_empty() {
        request = request.bearer_auth(&upstream.api_key);
    }

    let response = request.send().await.map_err(|error| unreachable(error.to_string()))?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = response
        .bytes()
        .await
        .map_err(|error| unreachable(error.to_string()))?;

    Ok(Relay {
        status,
        content_type,
        body,
    })
}

/// Build the one HTTP client the proxy uses. One client, connection reuse, a
/// single overall timeout per attempt.
///
/// # Errors
/// [`ProxyError::Request`] if the TLS backend or the client cannot be built.
pub fn client(timeout: std::time::Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        // No redirects: a provider that answers `307` has moved, and following
        // it on a POST body silently replays the request somewhere else.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| ProxyError::Request(format!("http client: {error}")))
}
