//! The provider-socket configuration: one socket, at most three upstreams.
//!
//! Read once at start and never mutated. Upstream resolution lives in
//! [`crate::upstream`]; this module only decides which upstreams exist and what
//! the socket looks like.

use std::path::PathBuf;
use std::time::Duration;

use crate::error::{ProxyError, Result};
use crate::upstream::Upstream;

/// Mode for the provider socket: owner only. A group-writable provider socket
/// hands every process in the group the deployment's key.
pub const SOCKET_MODE: u32 = 0o600;

/// Default upstream budget, matching the reference proxy (`PROXY_TIMEOUT_S=120`).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// Everything the proxy needs. Immutable: read once, at start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyConfig {
    /// The provider socket. Its file stem is the instance id — the authority for
    /// [`crate::identity`].
    pub socket: PathBuf,
    /// Socket mode, applied after bind. [`SOCKET_MODE`] is the only sane value.
    pub mode: u32,
    /// Chat completions upstream.
    pub chat: Option<Upstream>,
    /// Embeddings upstream.
    pub embeddings: Option<Upstream>,
    /// Decision (TypeSafe System One) upstream.
    pub decisions: Option<Upstream>,
    /// Per-request upstream budget, applied by the client. The proxy never
    /// retries; a timeout is a single failed attempt.
    pub timeout: Duration,
}

impl ProxyConfig {
    /// A config with no upstreams and the owner-only mode.
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            mode: SOCKET_MODE,
            chat: None,
            embeddings: None,
            decisions: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// The upstream that owns a route name, if it is configured.
    #[must_use]
    pub fn upstream(&self, name: &str) -> Option<&Upstream> {
        match name {
            "chat" => self.chat.as_ref(),
            "embeddings" => self.embeddings.as_ref(),
            "decisions" => self.decisions.as_ref(),
            _ => None,
        }
    }

    /// Names of the configured upstreams, in contract order. A missing one is a
    /// deployment mistake the refusal names; it is not a reason to guess.
    #[must_use]
    pub fn configured(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.chat.is_some() {
            names.push("chat");
        }
        if self.embeddings.is_some() {
            names.push("embeddings");
        }
        if self.decisions.is_some() {
            names.push("decisions");
        }
        names
    }

    /// Reject a mode that is not owner-only. Called by the supervisor before
    /// [`crate::bind`], so a group- or world-writable socket cannot be requested
    /// by accident.
    ///
    /// # Errors
    /// [`ProxyError::Request`] naming the mode that was refused.
    pub fn validate(&self) -> Result<()> {
        if self.mode & 0o077 != 0 {
            return Err(ProxyError::Request(format!(
                "provider socket mode {:o} is not owner-only; expected {:o}",
                self.mode, SOCKET_MODE
            )));
        }
        Ok(())
    }
}
