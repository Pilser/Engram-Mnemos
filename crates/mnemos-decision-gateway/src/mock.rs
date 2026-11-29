use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;

use crate::{Answer, DecisionProvider, DecisionRequest, GatewayError, Result};

/// Offline provider for tests and downstream callers. Every `decide` consumes
/// one scripted answer batch; an empty script is an error, never a default.
pub struct MockProvider {
    id: String,
    scripted: Mutex<VecDeque<Vec<Answer>>>,
    calls: AtomicUsize,
}

impl MockProvider {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            scripted: Mutex::new(VecDeque::new()),
            calls: AtomicUsize::new(0),
        }
    }

    /// Queue the answers returned by the next `decide` call.
    pub fn script(&self, answers: Vec<Answer>) {
        if let Ok(mut queue) = self.scripted.lock() {
            queue.push_back(answers);
        }
    }

    #[must_use]
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DecisionProvider for MockProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn decide(&self, req: &DecisionRequest) -> Result<Vec<Answer>> {
        let _ = &req;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut queue = self
            .scripted
            .lock()
            .map_err(|err| GatewayError::Internal(err.to_string()))?;
        queue.pop_front().ok_or_else(|| GatewayError::Wire {
            provider: self.id.clone(),
            message: "no scripted response; refusing to invent answers".to_string(),
        })
    }
}
