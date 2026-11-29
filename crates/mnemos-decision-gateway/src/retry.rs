use std::time::{Duration, Instant};

use serde_json::Value;

use crate::systemone::{parse_response, truncate, WireUsage};
use crate::{Answer, DecisionRequest, GatewayError, Result, SystemOneProvider};

#[derive(Debug, Default)]
pub(crate) struct CircuitState {
    failures: u32,
    opened_at: Option<Instant>,
}

impl SystemOneProvider {
    fn circuit_reset(&self) -> Duration {
        Duration::from_millis(self.options.circuit_reset_ms)
    }

    pub(crate) fn check_circuit(&self) -> Result<()> {
        let reset = self.circuit_reset();
        let mut state = self
            .circuit
            .lock()
            .map_err(|err| GatewayError::Internal(err.to_string()))?;
        if let Some(opened_at) = state.opened_at {
            let elapsed = opened_at.elapsed();
            if elapsed >= reset {
                state.opened_at = None;
                state.failures = 0;
            } else {
                let remaining = reset.saturating_sub(elapsed).as_millis();
                return Err(GatewayError::CircuitOpen {
                    provider: self.id.clone(),
                    retry_after_ms: u64::try_from(remaining).unwrap_or(u64::MAX),
                });
            }
        }
        Ok(())
    }

    pub(crate) fn record_success(&self) {
        if let Ok(mut state) = self.circuit.lock() {
            state.failures = 0;
            state.opened_at = None;
        }
    }

    pub(crate) fn record_failure(&self) {
        if let Ok(mut state) = self.circuit.lock() {
            state.failures = state.failures.saturating_add(1);
            let threshold = self.options.circuit_failures.max(1);
            if state.failures >= threshold {
                state.opened_at = Some(Instant::now());
            }
        }
    }

    pub(crate) async fn send_with_retries(
        &self,
        url: &str,
        bearer: Option<&str>,
        body: &Value,
        req: &DecisionRequest,
    ) -> Result<(Vec<Answer>, WireUsage)> {
        let mut last_error: Option<GatewayError> = None;
        for attempt in 0..=self.options.max_retries {
            match self.transport.post_json(url, bearer, body).await {
                Ok(response) if (200..300).contains(&response.status) => {
                    let parsed: Value = serde_json::from_str(&response.text)
                        .map_err(|err| GatewayError::from(err).with_provider(&self.id))?;
                    return parse_response(&parsed, req)
                        .map_err(|err| err.with_provider(&self.id));
                }
                Ok(response) => {
                    let err = GatewayError::Http {
                        provider: self.id.clone(),
                        status: response.status,
                        body: truncate(&response.text, 200),
                    };
                    if !err.is_retryable() {
                        return Err(err);
                    }
                    last_error = Some(err);
                }
                Err(err) => {
                    let err = err.with_provider(&self.id);
                    if !err.is_retryable() {
                        return Err(err);
                    }
                    last_error = Some(err);
                }
            }
            if attempt < self.options.max_retries {
                let shift = 2_u32.saturating_pow(attempt);
                let delay = self.options.backoff_base.saturating_mul(shift);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| GatewayError::Internal("retries exhausted".to_string())))
    }
}
