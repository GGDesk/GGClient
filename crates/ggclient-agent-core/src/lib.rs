//! Portable agent core: config, provisioning orchestration, heartbeat/sync
//! loops, command execution/ack outbox, single-instance abstraction and IPC
//! status handler. No Windows-only types appear in this crate's public API.

pub mod agent;
pub mod command;
pub mod config;
pub mod error;
pub mod heartbeat;
pub mod instance;
pub mod status;
pub mod time;

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard};

use ggclient_agent_storage::StateStore;

pub use agent::{
    provision, run_agent, run_heartbeat_loop, run_sync_loop, sync_once, try_load_api, AgentRuntime,
    SyncReport,
};
pub use command::{
    ack_pending_outbox, decide_command, execute_pending_commands, AckReport, CommandDecision,
    ExecutionReport, PHASE1_COMMAND_ALLOWLIST, UNSUPPORTED_COMMAND_ERROR,
};
pub use config::{Config, DEFAULT_PIPE_NAME, ENV_API_BASE_URL, ENV_CONFIG_PATH, ENV_STATE_DIR};
pub use error::CoreError;
pub use heartbeat::{AttemptOutcome, HeartbeatConfig, HeartbeatMachine, HeartbeatStep};
pub use instance::{DevFileInstanceGuard, InstanceGuard, InstanceLock};
pub use status::{AgentIpcHandler, StoreJournalSink};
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
