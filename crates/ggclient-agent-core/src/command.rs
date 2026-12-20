use ggclient_api::{AckRequest, DeviceApi};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::config::Config;
use crate::error::CoreError;
use crate::heartbeat::mark_credential_invalid;
use crate::time::{iso, Clock};
use crate::{lock_store, SharedStore};

pub const PHASE1_COMMAND_ALLOWLIST: &[&str] = &["sync_games"];
pub const UNSUPPORTED_COMMAND_ERROR: &str = "unsupported_in_phase_1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandDecision {
    /// Execute the Phase 1 allowlisted `sync_games` command.
    SyncGames,
    /// Everything else is acknowledged as failed without executing anything.
    Unsupported,
}

/// The Agent-side allowlist is the security boundary: server command types are
/// free-form strings.
pub fn decide_command(command_type: &str) -> CommandDecision {
    if PHASE1_COMMAND_ALLOWLIST.contains(&command_type) {
        CommandDecision::SyncGames
    } else {
        CommandDecision::Unsupported
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionReport {
    pub attempted: usize,
    pub executed: usize,
    pub already_executed: usize,
}

/// Executes not-yet-executed pending commands exactly once. Each first
/// execution atomically records `executed_at` and inserts the ack outbox row;
/// re-delivered commands are skipped.
pub fn execute_pending_commands(
    store: &SharedStore,
    clock: &dyn Clock,
) -> Result<ExecutionReport, CoreError> {
    let pending = {
        let guard = lock_store(store);
        guard.pending_commands()?
    };
    let mut report = ExecutionReport {
        attempted: 0,
        executed: 0,
        already_executed: 0,
    };
    for command in pending {
        if command.executed_at.is_some() {
            report.already_executed += 1;
            continue;
        }
        report.attempted += 1;
        let (success, result) = match decide_command(&command.command_type) {
            CommandDecision::SyncGames => {
                let count = {
                    let guard = lock_store(store);
                    guard.assignment_count(&command.pc_id)?
                };
                (
                    true,
                    json!({
                        "assignments": count,
                        "command_type": "sync_games",
                    }),
                )
            }
            CommandDecision::Unsupported => (
                false,
                json!({
                    "error": UNSUPPORTED_COMMAND_ERROR,
                    "command_type": command.command_type,
                    "message": "Command type is not supported in Phase 1",
                }),
            ),
        };
        let executed_at = iso(clock.now());
        let first = {
            let mut guard = lock_store(store);
            let first =
                guard.record_execution(&command.command_id, &executed_at, success, &result)?;
            if first {
                guard.journal(
                    "command.executed",
                    Some(&command.command_id),
                    &json!({
                        "command_type": command.command_type,
                        "success": success,
                    }),
                )?;
            }
            first
        };
        if first {
            report.executed += 1;
            if !success {
                tracing::warn!(
                    command_id = %command.command_id,
                    command_type = %command.command_type,
                    "command type is not supported in Phase 1; queued failed acknowledgement"
                );
            }
        } else {
            report.already_executed += 1;
        }
    }
    Ok(report)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AckReport {
    pub acked: usize,
    pub failed: usize,
    pub stale_removed: usize,
    pub credential_invalid: bool,
}

/// Reconciles the ack outbox. Executed-but-unacked commands are retried here
/// without re-executing them; runs before new command executions at startup
/// and after every sync cycle.
pub async fn ack_pending_outbox(
    api: &dyn DeviceApi,
    store: &SharedStore,
    config: &Config,
    clock: &dyn Clock,
) -> Result<AckReport, CoreError> {
    let rows = {
        let guard = lock_store(store);
        guard.outbox_rows()?
    };
    let mut report = AckReport::default();
    for row in rows {
        let command_id = Uuid::parse_str(&row.command_id)
            .map_err(|err| CoreError::Internal(format!("invalid command id in outbox: {err}")))?;
        let result: Option<Value> = match row.result_json.as_deref() {
            Some(text) => Some(serde_json::from_str(text)?),
            None => None,
        };
        let request = AckRequest {
            success: row.success,
            result,
        };
        let outcome = api.ack_command(command_id, request).await;
        let attempt_at = iso(clock.now());
        match outcome {
            Ok(_) => {
                let mut guard = lock_store(store);
                guard.mark_outbox_acked(&row.command_id, &attempt_at)?;
                guard.journal(
                    "command.acknowledged",
                    Some(&row.command_id),
                    &json!({"success": row.success}),
                )?;
                drop(guard);
                report.acked += 1;
            }
            Err(err) if err.is_unauthorized() => {
                let mut guard = lock_store(store);
                guard.record_ack_attempt(&row.command_id, &attempt_at)?;
                mark_credential_invalid(&mut guard, config, clock, "command_ack")?;
                drop(guard);
                report.credential_invalid = true;
                break;
            }
            Err(err) if err.is_not_found() => {
                let mut guard = lock_store(store);
                guard.delete_outbox_entry(&row.command_id)?;
                guard.journal(
                    "command.ack_stale",
                    Some(&row.command_id),
                    &json!({"error_code": err.code()}),
                )?;
                drop(guard);
                report.stale_removed += 1;
                tracing::warn!(
                    command_id = %row.command_id,
                    error_code = %err.code(),
                    "command ack returned 404; dropped stale outbox entry"
                );
            }
            Err(err) => {
                let mut guard = lock_store(store);
                guard.record_ack_attempt(&row.command_id, &attempt_at)?;
                guard.journal(
                    "command.ack_failed",
                    Some(&row.command_id),
                    &json!({
                        "error_code": err.code(),
                        "retry_after_s": err.retry_after().map(|d| d.as_secs()),
                    }),
                )?;
                drop(guard);
                report.failed += 1;
                tracing::warn!(
                    command_id = %row.command_id,
                    error_code = %err.code(),
                    "command ack failed; will retry from outbox"
                );
            }
        }
    }
    Ok(report)
}
