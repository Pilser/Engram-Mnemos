//! Lifecycle state. A typed enum, never a loose string.

use serde::{Deserialize, Serialize};

/// Lifecycle state of one instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    /// Create was requested but the container has not reported healthy yet.
    Creating,
    /// Container is up and serving.
    Running,
    /// Supervised stop in progress.
    Stopping,
    /// Restart in progress.
    Starting,
    /// Terminal failure; requires operator action.
    Failed,
}

impl InstanceState {
    /// Stable snake_case spelling, shared by serde and by discovery labels.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Starting => "starting",
            Self::Failed => "failed",
        }
    }
}
