//! Provider transport seam (WP-08).
//!
//! The trait is deliberately dependency-light: it lives here so every provider
//! can talk to the same interface. Concrete TCP/Unix implementations live in
//! `mnemos-decision-gateway` (which already owns `reqwest`).

use serde_json::Value;
use thiserror::Error;

/// Stable id for the wrapper to attribute requests. Send on every call.
///
/// The socket path is the authority — this header only corroborates it.
pub const INSTANCE_HEADER: &str = "X-Engram-Instance";

/// A provider transport failure. Status codes stay typed so the provider retry
/// loops can distinguish 429/5xx from permanent 4xx failures.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportError {
    /// Socket missing/refused, connection reset, timeout, or client build error.
    #[error("provider unreachable: {0}")]
    Unreachable(String),
    /// Non-2xx response: status and body are preserved verbatim.
    #[error("provider HTTP {status}: {body}")]
    Http { status: u16, body: String },
    /// Response body was not valid JSON (or could not be serialized).
    #[error("provider decode: {0}")]
    Decode(String),
}

impl TransportError {
    /// Whether this failure is worth retrying: timeouts/connect failures,
    /// 408, 429 and 5xx. Other 4xx (401/403/404/...) are permanent.
    #[must_use]
    pub fn is_retriable(&self) -> bool {
        match self {
            Self::Unreachable(_) => true,
            Self::Http { status, .. } => *status == 408 || *status == 429 || (500..600).contains(status),
            Self::Decode(_) => false,
        }
    }
}

impl From<serde_json::Error> for TransportError {
    fn from(err: serde_json::Error) -> Self {
        Self::Decode(err.to_string())
    }
}

/// How a provider request physically travels.
#[async_trait::async_trait]
pub trait ProviderTransport: Send + Sync {
    /// POST a JSON body to `path` (e.g. `"/v1/embeddings"`).
    ///
    /// Non-2xx responses are returned as [`TransportError::Http`] with the
    /// original status, never collapsed into a generic string.
    async fn post_json(&self, path: &str, body: &Value) -> Result<Value, TransportError>;

    /// Telemetry id: `"tcp"` | `"unix:/run/wrap/llm.sock"`.
    fn describe(&self) -> String;
}

/// A transport that always fails with the configuration error captured at
/// construction. Keeps infallible provider constructors infallible: a bad base
/// URL surfaces on the first request instead of panicking at boot.
#[derive(Debug, Clone)]
pub struct ErrorTransport {
    message: String,
}

impl ErrorTransport {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

#[async_trait::async_trait]
impl ProviderTransport for ErrorTransport {
    async fn post_json(&self, _path: &str, _body: &Value) -> Result<Value, TransportError> {
        Err(TransportError::Unreachable(self.message.clone()))
    }

    fn describe(&self) -> String {
        format!("error:{}", self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_retry_policy() {
        for status in [408, 429, 500, 503] {
            let err = TransportError::Http { status, body: String::new() };
            assert!(err.is_retriable(), "{status}");
        }
        for status in [200, 400, 401, 403, 404] {
            let err = TransportError::Http { status, body: String::new() };
            assert!(!err.is_retriable(), "{status}");
        }
        assert!(TransportError::Unreachable("x".into()).is_retriable());
        assert!(!TransportError::Decode("x".into()).is_retriable());
    }

    #[test]
    fn error_transport_describes_the_stored_message() {
        let transport = ErrorTransport::new("bad scheme");
        assert_eq!(transport.describe(), "error:bad scheme");
    }
}
