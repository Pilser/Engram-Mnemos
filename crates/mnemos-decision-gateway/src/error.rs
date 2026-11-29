use mnemos_core::MnemosError;
use thiserror::Error;

use crate::types::DecisionKind;

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, GatewayError>;

/// Typed failures. Never return a fabricated answer in place of one of these.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum GatewayError {
    #[error("invalid decision request: {0}")]
    Invalid(String),
    #[error("provider configuration: {0}")]
    Config(String),
    #[error("provider {provider}: HTTP {status}: {body}")]
    Http { provider: String, status: u16, body: String },
    #[error("provider {provider}: transport failure: {message}")]
    Transport { provider: String, message: String },
    #[error("provider {provider}: wire failure: {message}")]
    Wire { provider: String, message: String },
    #[error("circuit open for {provider}; retry after {retry_after_ms}ms")]
    CircuitOpen { provider: String, retry_after_ms: u64 },
    #[error("decision cache: {0}")]
    Cache(String),
    #[error("degraded: no provider answered {kinds:?}")]
    Degraded { kinds: Vec<DecisionKind> },
    #[error("internal: {0}")]
    Internal(String),
}

impl GatewayError {
    /// Only 429, 5xx and transport failures are worth retrying. In particular a
    /// 401 is a config/key problem: retrying it burns budget and hides the bug.
    pub(crate) fn is_retryable(&self) -> bool {
        match self {
            Self::Transport { .. } => true,
            Self::Http { status, .. } => *status == 429 || (500..600).contains(status),
            _ => false,
        }
    }

    pub(crate) fn with_provider(self, provider: &str) -> Self {
        match self {
            Self::Transport { message, .. } => Self::Transport {
                provider: provider.to_string(),
                message,
            },
            Self::Wire { message, .. } => Self::Wire {
                provider: provider.to_string(),
                message,
            },
            Self::Http { status, body, .. } => Self::Http {
                provider: provider.to_string(),
                status,
                body,
            },
            other => other,
        }
    }
}

impl From<serde_json::Error> for GatewayError {
    fn from(err: serde_json::Error) -> Self {
        Self::Wire {
            provider: String::new(),
            message: err.to_string(),
        }
    }
}

impl From<reqwest::Error> for GatewayError {
    fn from(err: reqwest::Error) -> Self {
        Self::Transport {
            provider: String::new(),
            message: err.to_string(),
        }
    }
}

impl From<std::io::Error> for GatewayError {
    fn from(err: std::io::Error) -> Self {
        Self::Cache(err.to_string())
    }
}

impl From<GatewayError> for MnemosError {
    fn from(err: GatewayError) -> Self {
        let text = err.to_string();
        match err {
            GatewayError::Invalid(msg) | GatewayError::Config(msg) => Self::Config(msg),
            GatewayError::Http { .. } | GatewayError::Transport { .. } => Self::Http(text),
            GatewayError::Wire { .. }
            | GatewayError::CircuitOpen { .. }
            | GatewayError::Cache(_)
            | GatewayError::Degraded { .. }
            | GatewayError::Internal(_) => Self::Internal(text),
        }
    }
}
