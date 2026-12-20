use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use ggclient_agent_storage::{ApiState, StateStore};
use ggclient_api::{ApiError, DeviceApi, HeartbeatRequest};
use serde_json::json;

use crate::error::CoreError;
use crate::time::{apply_jitter, iso, Clock, Jitter};

/// Maximum server `Retry-After` we will honour, keeping scheduling arithmetic
/// comfortably inside timestamp ranges.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(86_400);

/// Heartbeat timing/backoff policy derived from non-secret configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct HeartbeatConfig {
    pub interval: Duration,
    pub min_backoff: Duration,
    pub max_backoff: Duration,
    pub credential_invalid_backoff: Duration,
    pub jitter_fraction: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptOutcome {
    Success,
    CredentialInvalid,
    Retry,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeartbeatStep {
    pub outcome: AttemptOutcome,
    pub delay: Duration,
    pub next_retry_at: DateTime<Utc>,
    pub status: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub retry_after: Option<Duration>,
    pub server_received_at: Option<String>,
}

fn add_delay(now: DateTime<Utc>, delay: Duration) -> DateTime<Utc> {
    let bounded = delay.min(Duration::from_secs(86_400 * 365));
    chrono::Duration::from_std(bounded)
        .ok()
        .and_then(|d| now.checked_add_signed(d))
        .unwrap_or_else(|| now + chrono::Duration::minutes(5))
}

/// Pure heartbeat/backoff state machine. Accepts any [`DeviceApi`] transport
/// and [`Clock`], so tests drive it with fake failures and a deterministic
/// clock without sleeping.
pub struct HeartbeatMachine {
    config: HeartbeatConfig,
    jitter: Arc<dyn Jitter>,
}

impl HeartbeatMachine {
    pub fn new(config: HeartbeatConfig, jitter: Arc<dyn Jitter>) -> Self {
        Self { config, jitter }
    }

    pub fn config(&self) -> &HeartbeatConfig {
        &self.config
    }

    /// Normal cadence between successful heartbeats: interval ± configured jitter.
    pub fn next_heartbeat_delay(&self) -> Duration {
        apply_jitter(
            self.config.interval,
            self.config.jitter_fraction,
            self.jitter.unit(),
        )
    }

    /// Exponential retry delay for `consecutive_failures >= 1`:
    /// `min(max_backoff, min_backoff * 2^(failures-1))` with symmetric jitter,
    /// never exceeding `max_backoff`.
    pub fn backoff_delay(&self, consecutive_failures: i64) -> Duration {
        let exponent = consecutive_failures.saturating_sub(1).clamp(0, 30) as i32;
        let raw_secs = (self.config.min_backoff.as_secs_f64() * 2_f64.powi(exponent))
            .min(self.config.max_backoff.as_secs_f64());
        let raw = Duration::from_secs_f64(raw_secs.max(0.0));
        apply_jitter(raw, self.config.jitter_fraction, self.jitter.unit())
            .min(self.config.max_backoff)
    }

    /// Retry delay for any non-401 error, honouring `Retry-After` when present.
    pub fn retry_delay(
        &self,
        consecutive_failures: i64,
        retry_after: Option<Duration>,
    ) -> Duration {
        let computed = self.backoff_delay(consecutive_failures);
        match retry_after {
            Some(server_delay) => {
                let bounded = server_delay.min(MAX_RETRY_AFTER);
                computed.max(bounded)
            }
            None => computed,
        }
    }

    pub fn credential_invalid_delay(&self) -> Duration {
        self.config.credential_invalid_backoff
    }

    /// Performs one heartbeat attempt, updates `state` in place, and returns
    /// the scheduling step. The caller persists the mutated state.
    pub async fn attempt(
        &self,
        api: &dyn DeviceApi,
        state: &mut ApiState,
        clock: &dyn Clock,
        request: &HeartbeatRequest,
    ) -> HeartbeatStep {
        let requested_at = clock.now();
        let result = api.heartbeat(request.clone()).await;
        let now = clock.now();
        state.last_heartbeat_request_at = Some(iso(requested_at));

        match result {
            Ok(resp) => {
                state.consecutive_failures = 0;
                state.credential_state = "ok".to_string();
                state.last_status = Some(resp.status.clone());
                state
                    .last_heartbeat_server_received_at
                    .clone_from(&Some(resp.received_at.clone()));
                let delay = self.next_heartbeat_delay();
                let next_retry_at = add_delay(now, delay);
                state.next_retry_at = Some(iso(next_retry_at));
                HeartbeatStep {
                    outcome: AttemptOutcome::Success,
                    delay,
                    next_retry_at,
                    status: Some(resp.status),
                    error_code: None,
                    error_message: None,
                    retry_after: None,
                    server_received_at: Some(resp.received_at),
                }
            }
            Err(err) => {
                state.consecutive_failures = state.consecutive_failures.saturating_add(1);
                let error_code = Some(err.code().to_string());
                let error_message = Some(err.to_string());
                if matches!(err, ApiError::Unauthorized { .. }) {
                    state.credential_state = "invalid".to_string();
                    let delay = self.credential_invalid_delay();
                    let next_retry_at = add_delay(now, delay);
                    state.next_retry_at = Some(iso(next_retry_at));
                    HeartbeatStep {
                        outcome: AttemptOutcome::CredentialInvalid,
                        delay,
                        next_retry_at,
                        status: None,
                        error_code,
                        error_message,
                        retry_after: None,
                        server_received_at: None,
                    }
                } else {
                    let retry_after = err.retry_after();
                    let delay = self.retry_delay(state.consecutive_failures, retry_after);
                    let next_retry_at = add_delay(now, delay);
                    state.next_retry_at = Some(iso(next_retry_at));
                    HeartbeatStep {
                        outcome: AttemptOutcome::Retry,
                        delay,
                        next_retry_at,
                        status: None,
                        error_code,
                        error_message,
                        retry_after,
                        server_received_at: None,
                    }
                }
            }
        }
    }
}

/// Marks credential state invalid with the long (default 5 min) retry delay.
/// Shared by heartbeat, sync and ack paths on HTTP 401.
pub fn mark_credential_invalid(
    store: &mut StateStore,
    config: &crate::config::Config,
    clock: &dyn Clock,
    source: &str,
) -> Result<(), CoreError> {
    let mut state = store.api_state()?;
    let already_invalid = state.credential_state == "invalid";
    if !already_invalid {
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
    }
    state.credential_state = "invalid".to_string();
    let delay = config.credential_invalid_backoff();
    state.next_retry_at = Some(iso(add_delay(clock.now(), delay)));
    store.save_api_state(&state)?;
    store.journal(
        "api.credential_invalid",
        None,
        &json!({
            "source": source,
            "consecutive_failures": state.consecutive_failures,
            "backoff_s": delay.as_secs(),
        }),
    )?;
    Ok(())
}

/// Records a successful non-heartbeat API call. If the agent had been marked
/// credential-invalid but a call now succeeds, credential state is restored.
pub fn mark_api_success(store: &mut StateStore, source: &str) -> Result<(), CoreError> {
    let mut state = store.api_state()?;
    if state.credential_state != "ok" {
        state.credential_state = "ok".to_string();
        state.consecutive_failures = 0;
        state.next_retry_at = None;
        store.save_api_state(&state)?;
        store.journal("api.credential_restored", None, &json!({"source": source}))?;
    }
    Ok(())
}
