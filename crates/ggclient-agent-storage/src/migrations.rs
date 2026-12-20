pub const CURRENT_SCHEMA_VERSION: i64 = 1;

pub const V1_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS provisioning (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    pc_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    pc_name TEXT NOT NULL,
    api_base_url TEXT NOT NULL,
    token_ciphertext BLOB NOT NULL,
    token_fingerprint TEXT NOT NULL,
    provisioned_at TEXT NOT NULL,
    last_validated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS api_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    last_heartbeat_request_at TEXT,
    last_heartbeat_server_received_at TEXT,
    last_status TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    next_retry_at TEXT,
    credential_state TEXT NOT NULL DEFAULT 'unknown'
        CHECK (credential_state IN ('ok', 'invalid', 'unknown'))
);

CREATE TABLE IF NOT EXISTS pc_snapshot (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    raw_json TEXT NOT NULL,
    status TEXT,
    active_session_json TEXT,
    received_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS game_assignments (
    pc_id TEXT NOT NULL,
    game_id TEXT NOT NULL,
    installation_id TEXT NOT NULL,
    name TEXT NOT NULL,
    artwork_url TEXT,
    description TEXT,
    enabled INTEGER NOT NULL DEFAULT 0,
    exe_path TEXT,
    launch_args TEXT,
    working_dir TEXT,
    is_installed_server INTEGER NOT NULL DEFAULT 0,
    health_status TEXT NOT NULL DEFAULT 'unknown'
        CHECK (health_status IN ('unknown', 'valid', 'missing', 'invalid')),
    health_checked_at TEXT,
    PRIMARY KEY (pc_id, game_id)
);

CREATE TABLE IF NOT EXISTS pending_commands (
    command_id TEXT PRIMARY KEY,
    pc_id TEXT NOT NULL,
    command_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    received_at TEXT NOT NULL,
    executed_at TEXT,
    execution_result_json TEXT
);

CREATE TABLE IF NOT EXISTS command_outbox (
    command_id TEXT PRIMARY KEY REFERENCES pending_commands(command_id) ON DELETE CASCADE,
    success INTEGER NOT NULL,
    result_json TEXT,
    ack_attempts INTEGER NOT NULL DEFAULT 0,
    last_ack_at TEXT,
    acked_at TEXT
);

CREATE TABLE IF NOT EXISTS local_sessions (
    session_id TEXT PRIMARY KEY,
    customer_id TEXT NOT NULL,
    pc_id TEXT NOT NULL,
    reserved_seconds INTEGER NOT NULL,
    server_started_at TEXT NOT NULL,
    server_expires_at TEXT NOT NULL,
    state TEXT NOT NULL
        CHECK (state IN ('active', 'ending', 'ended', 'expired')),
    allowance_anchor_server_time TEXT NOT NULL,
    anchor_monotonic_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS offline_events (
    id TEXT PRIMARY KEY,
    event_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    idempotency_key TEXT NOT NULL UNIQUE,
    created_local_at TEXT NOT NULL,
    sent_at TEXT
);

CREATE TABLE IF NOT EXISTS journal (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type TEXT NOT NULL,
    entity_id TEXT,
    details_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS ix_pending_commands_received_at ON pending_commands (received_at);
CREATE INDEX IF NOT EXISTS ix_command_outbox_pending ON command_outbox (acked_at);
CREATE INDEX IF NOT EXISTS ix_journal_created_at ON journal (created_at);

INSERT OR IGNORE INTO api_state (singleton) VALUES (1);
"#;
