//! Portable agent core: config, provisioning orchestration, heartbeat/sync
//! loops, command execution/ack outbox, single-instance abstraction and IPC
//! status handler. No Windows-only types appear in this crate's public API.

pub mod agent;
pub mod command;
pub mod config;
pub mod error;
pub mod heartbeat;
pub mod instance;
pub mod launch;
pub mod lockdown;
pub mod setup;
pub mod status;
pub mod time;

#[cfg(test)]
mod lockdown_tests;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard};

use ggclient_agent_storage::StateStore;

pub use agent::{
    initial_update_delay, provision, run_agent, run_heartbeat_loop, run_sync_loop, run_update_loop,
    sync_once, try_load_api, AgentRuntime, SyncReport, UpdateTrigger,
};
pub use command::{
    ack_pending_outbox, decide_command, execute_pending_commands, AckReport, CommandDecision,
    ExecutionReport, PHASE1_COMMAND_ALLOWLIST, UNSUPPORTED_COMMAND_ERROR,
};
pub use config::{
    Config, DEFAULT_PIPE_NAME, DEFAULT_UPDATE_INTERVAL_S, ENV_API_BASE_URL, ENV_AUTO_UPDATE,
    ENV_CONFIG_PATH, ENV_GITHUB_TOKEN, ENV_STATE_DIR, ENV_UPDATE_INTERVAL_S, ENV_UPDATE_REPO,
    ENV_UPDATE_URL, INITIAL_UPDATE_DELAY_S, MIN_UPDATE_INTERVAL_S,
};
pub use error::CoreError;
pub use heartbeat::{AttemptOutcome, HeartbeatConfig, HeartbeatMachine, HeartbeatStep};
pub use instance::{DevFileInstanceGuard, InstanceGuard, InstanceLock};
pub use launch::{
    check_install, parse_launch_args, GameLauncher, InstallCheck, LaunchArgsError, LaunchError,
    LaunchReceipt, LaunchSpec, SystemLauncher,
};
pub use lockdown::{
    admin_lockdown_status, apply_lockdown, begin_end_maintenance, begin_staff_lock,
    begin_staff_unlock, lockdown_status_for_kiosk, maintenance_tick, reconcile_startup,
    remove_lockdown, run_maintenance_loop, ApplyLockdownOutcome, ApplyLockdownSpec,
    DetectionReport, LockdownController, LockdownError, MaintenanceRuntime, MaintenanceWorker,
    RelockReason, RemoveLockdownOutcome, StartupReport,
};
pub use setup::{
    default_template, default_templates, setup_game_from_effective, setup_game_from_template,
    workspace_info_from_cache, DefaultGameTemplate, FixedPathExistence, PathExistence,
    SystemPathExistence,
};
pub use status::{AdminIpcHandler, AgentIpcHandler, StoreJournalSink};
pub use time::{
    apply_jitter, iso, parse_iso, Clock, FixedJitter, Jitter, RandomJitter, RuntimeStatus,
    SystemClock,
};

/// State store shared between the runtime loops and the IPC handler.
pub type SharedStore = Arc<Mutex<StateStore>>;

/// Locks the store and recovers from mutex poisoning so one failed IPC request
/// cannot permanently wedge the agent.
pub fn lock_store(store: &SharedStore) -> MutexGuard<'_, StateStore> {
    store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
