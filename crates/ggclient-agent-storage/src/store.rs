use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::migrations::{CURRENT_SCHEMA_VERSION, V1_SCHEMA, V2_SCHEMA, V3_SCHEMA};
use crate::protector::SecretProtector;

pub const DB_FILENAME: &str = "agent.db";
pub const TOKEN_FILENAME: &str = "device-token.dpapi";

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("secret error: {0}")]
    Secret(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("database corrupt: {0}")]
    Corrupt(String),
    #[error("unsupported database schema version {found} (supported {supported})")]
    UnsupportedSchema { found: i64, supported: i64 },
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provisioning {
    pub pc_id: String,
    pub tenant_id: String,
    pub branch_id: String,
    pub pc_name: String,
    pub api_base_url: String,
    pub token_fingerprint: String,
    pub provisioned_at: String,
    pub last_validated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisioningInput {
    pub pc_id: String,
    pub tenant_id: String,
    pub branch_id: String,
    pub pc_name: String,
    pub api_base_url: String,
    pub provisioned_at: String,
    pub last_validated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiState {
    pub last_heartbeat_request_at: Option<String>,
    pub last_heartbeat_server_received_at: Option<String>,
    pub last_status: Option<String>,
    pub consecutive_failures: i64,
    pub next_retry_at: Option<String>,
    pub credential_state: String,
}

impl Default for ApiState {
    fn default() -> Self {
        Self {
            last_heartbeat_request_at: None,
            last_heartbeat_server_received_at: None,
            last_status: None,
            consecutive_failures: 0,
            next_retry_at: None,
            credential_state: "unknown".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcSnapshotRecord {
    pub raw_json: String,
    pub status: Option<String>,
    pub active_session_json: Option<String>,
    pub received_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameAssignmentRecord {
    pub pc_id: String,
    pub game_id: String,
    pub installation_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub exe_path: Option<String>,
    pub launch_args: Option<String>,
    pub working_dir: Option<String>,
    pub is_installed_server: bool,
    pub health_status: String,
    pub health_checked_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameAssignmentInput {
    pub pc_id: String,
    pub game_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub exe_path: Option<String>,
    pub launch_args: Option<String>,
    pub working_dir: Option<String>,
    pub is_installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCommandRecord {
    pub command_id: String,
    pub pc_id: String,
    pub command_type: String,
    pub payload_json: String,
    pub received_at: String,
    pub executed_at: Option<String>,
    pub execution_result_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandInput {
    pub command_id: String,
    pub pc_id: String,
    pub command_type: String,
    pub payload_json: String,
    pub received_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxRecord {
    pub command_id: String,
    pub success: bool,
    pub result_json: Option<String>,
    pub ack_attempts: i64,
    pub last_ack_at: Option<String>,
    pub acked_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRecord {
    pub id: i64,
    pub event_type: String,
    pub entity_id: Option<String>,
    pub details_json: String,
    pub created_at: String,
}

/// Cached tenant/branch/PC identity learned during provisioning, sync or a
/// successful workspace connection. Used for the café name and setup state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCacheRecord {
    pub tenant_slug: Option<String>,
    pub tenant_name: Option<String>,
    pub branch_name: Option<String>,
    pub pc_name: Option<String>,
    pub updated_at: String,
}

/// Locally remembered executable path for a game (panel-assigned or local).
/// Never exposed over IPC or written to logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamePathRecord {
    pub game_id: String,
    pub exe_path: String,
    pub working_dir: Option<String>,
    pub launch_args: Option<String>,
    pub path_source: String,
    pub updated_at: String,
}

/// Metadata for a locally configured/default game template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalGameRecord {
    pub game_id: String,
    pub installation_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalGameInput {
    pub game_id: String,
    pub installation_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub updated_at: String,
}

/// Cached game entry returned by `GET /device/workspace` (panel metadata).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceGameRecord {
    pub game_id: String,
    pub installation_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub exe_path: Option<String>,
    pub working_dir: Option<String>,
    pub launch_args: Option<String>,
    pub path_source: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceGameInput {
    pub game_id: String,
    pub installation_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub exe_path: Option<String>,
    pub working_dir: Option<String>,
    pub launch_args: Option<String>,
    pub path_source: Option<String>,
}

fn clean_optional(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// The unified, kiosk-safe view of a game after merging panel assignment
/// metadata, cached workspace data, local paths and local template entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveGameRecord {
    pub game_id: String,
    pub installation_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub exe_path: Option<String>,
    pub working_dir: Option<String>,
    pub launch_args: Option<String>,
    pub path_source: Option<String>,
    pub health_status: String,
}

impl EffectiveGameRecord {
    pub fn path_added(&self) -> bool {
        self.exe_path
            .as_deref()
            .map(str::trim)
            .is_some_and(|path| !path.is_empty())
    }
}

/// Persisted lockdown/maintenance state (schema v2). This record deliberately
/// has no password, email or token fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockdownRecord {
    pub installed: bool,
    pub lockdown_state: String,
    pub kiosk_user: Option<String>,
    pub kiosk_sid: Option<String>,
    pub kiosk_exe: Option<String>,
    pub maintenance_duration_s: Option<u32>,
    pub policy_snapshot_json: Option<String>,
    pub keyboard_filter_snapshot_json: Option<String>,
    pub reboot_required: bool,
    pub maintenance_state: String,
    pub maintenance_authorization_id: Option<String>,
    pub maintenance_staff_user_id: Option<String>,
    pub maintenance_staff_name: Option<String>,
    pub maintenance_expires_at: Option<String>,
    pub maintenance_started_at: Option<String>,
    pub maintenance_reason: Option<String>,
    pub keyboard_filter_pending: bool,
    pub last_applied_at: Option<String>,
    pub last_applied_actions_json: Option<String>,
    pub last_error: Option<String>,
    pub updated_at: String,
}

impl LockdownRecord {
    pub fn inactive(updated_at: &str) -> Self {
        Self {
            installed: false,
            lockdown_state: "inactive".into(),
            kiosk_user: None,
            kiosk_sid: None,
            kiosk_exe: None,
            maintenance_duration_s: None,
            policy_snapshot_json: None,
            keyboard_filter_snapshot_json: None,
            reboot_required: false,
            maintenance_state: "idle".into(),
            maintenance_authorization_id: None,
            maintenance_staff_user_id: None,
            maintenance_staff_name: None,
            maintenance_expires_at: None,
            maintenance_started_at: None,
            maintenance_reason: None,
            keyboard_filter_pending: false,
            last_applied_at: None,
            last_applied_actions_json: None,
            last_error: None,
            updated_at: updated_at.to_string(),
        }
    }

    pub fn clear_maintenance(&mut self) {
        self.maintenance_state = "idle".into();
        self.maintenance_authorization_id = None;
        self.maintenance_staff_user_id = None;
        self.maintenance_staff_name = None;
        self.maintenance_expires_at = None;
        self.maintenance_started_at = None;
        self.maintenance_reason = None;
    }
}

/// Splits a provisioning table row into plain fields plus token metadata.
fn token_fingerprint(token: &[u8]) -> String {
    let digest = Sha256::digest(token);
    hex::encode(digest)[..16].to_string()
}

fn is_corruption_error(err: &StorageError) -> bool {
    match err {
        StorageError::Corrupt(_) => true,
        StorageError::Sqlite(rusqlite::Error::SqliteFailure(code, msg)) => {
            let msg_lower = msg.as_deref().unwrap_or("").to_ascii_lowercase();
            code.code == rusqlite::ErrorCode::DatabaseCorrupt
                || code.code == rusqlite::ErrorCode::NotADatabase
                || msg_lower.contains("not a database")
                || msg_lower.contains("malformed")
                || msg_lower.contains("corrupt")
        }
        _ => false,
    }
}

fn move_aside_corrupt(path: &Path) -> Result<PathBuf, StorageError> {
    let stamp = Utc::now().format("%Y%m%dT%H%M%S%.6fZ");
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(DB_FILENAME);
    let broken_name = format!("{file_name}.broken-{stamp}");
    let broken_path = path.with_file_name(broken_name);
    if path.exists() {
        fs::rename(path, &broken_path)?;
    }
    for suffix in ["-wal", "-shm"] {
        let mut os = path.as_os_str().to_os_string();
        os.push(suffix);
        let side = PathBuf::from(os);
        if side.exists() {
            let mut broken_os = broken_path.as_os_str().to_os_string();
            broken_os.push(suffix);
            let _ = fs::rename(side, PathBuf::from(broken_os));
        }
    }
    Ok(broken_path)
}

/// SQLite state store (WAL) with versioned migrations and corruption recovery.
pub struct StateStore {
    conn: Connection,
    db_path: PathBuf,
    token_path: PathBuf,
    recovered_from: Option<PathBuf>,
    installation_id: String,
}

impl StateStore {
    /// Opens (or creates) `<state_dir>/agent.db`, recovers a corrupt database
    /// by moving it aside, applies migrations, and ensures `installation_id`.
    pub fn open_in_dir(state_dir: &Path) -> Result<Self, StorageError> {
        fs::create_dir_all(state_dir)?;
        let db_path = state_dir.join(DB_FILENAME);
        let token_path = state_dir.join(TOKEN_FILENAME);
        Self::open_paths(db_path, token_path)
    }

    pub fn open(db_path: &Path) -> Result<Self, StorageError> {
        let token_path = db_path.with_file_name(TOKEN_FILENAME);
        Self::open_paths(db_path.to_path_buf(), token_path)
    }

    fn open_paths(db_path: PathBuf, token_path: PathBuf) -> Result<Self, StorageError> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let existed = db_path.exists();
        let mut recovered_from = None;

        let mut conn = match Self::open_and_check(&db_path) {
            Ok(c) => c,
            Err(err) if existed && is_corruption_error(&err) => {
                recovered_from = Some(move_aside_corrupt(&db_path)?);
                Self::open_and_check(&db_path)?
            }
            Err(err) => return Err(err),
        };

        if let Err(err) = Self::configure_and_migrate(&mut conn) {
            if existed && recovered_from.is_none() && is_corruption_error(&err) {
                drop(conn);
                recovered_from = Some(move_aside_corrupt(&db_path)?);
                let mut fresh = Self::open_and_check(&db_path)?;
                Self::configure_and_migrate(&mut fresh)?;
                conn = fresh;
            } else {
                return Err(err);
            }
        }

        let installation_id = Self::ensure_installation_id(&conn)?;
        Ok(Self {
            conn,
            db_path,
            token_path,
            recovered_from,
            installation_id,
        })
    }

    fn open_and_check(path: &Path) -> Result<Connection, StorageError> {
        let conn = Connection::open(path).map_err(map_open_error)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        let check: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .map_err(map_open_error)?;
        if !check.eq_ignore_ascii_case("ok") {
            return Err(StorageError::Corrupt(check));
        }
        Ok(conn)
    }

    fn configure_and_migrate(conn: &mut Connection) -> Result<(), StorageError> {
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::migrate(conn)
    }

    fn migrate(conn: &mut Connection) -> Result<(), StorageError> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > CURRENT_SCHEMA_VERSION {
            return Err(StorageError::UnsupportedSchema {
                found: version,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }
        if version < 1 {
            let tx = conn.transaction()?;
            tx.execute_batch(V1_SCHEMA)?;
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
        }
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version < 2 {
            let tx = conn.transaction()?;
            tx.execute_batch(V2_SCHEMA)?;
            tx.pragma_update(None, "user_version", 2)?;
            tx.commit()?;
        }
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version < 3 {
            let tx = conn.transaction()?;
            tx.execute_batch(V3_SCHEMA)?;
            tx.pragma_update(None, "user_version", 3)?;
            tx.commit()?;
        }
        Ok(())
    }

    fn ensure_installation_id(conn: &Connection) -> Result<String, StorageError> {
        if let Some(value) = Self::get_meta_from(conn, "installation_id")? {
            return Ok(value);
        }
        let id = Uuid::new_v4().to_string();
        conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('installation_id', ?1)",
            params![id],
        )?;
        Self::get_meta_from(conn, "installation_id")?
            .ok_or_else(|| StorageError::Corrupt("installation_id insert failed".into()))
    }

    fn get_meta_from(conn: &Connection, key: &str) -> Result<Option<String>, StorageError> {
        Ok(conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn token_path(&self) -> &Path {
        &self.token_path
    }

    pub fn recovered_from(&self) -> Option<&Path> {
        self.recovered_from.as_deref()
    }

    pub fn installation_id(&self) -> &str {
        &self.installation_id
    }

    pub fn schema_version(&self) -> Result<i64, StorageError> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    pub fn table_names(&self) -> Result<Vec<String>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>, StorageError> {
        Self::get_meta_from(&self.conn, key)
    }

    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ---- Provisioning ----

    pub fn provisioning(&self) -> Result<Option<Provisioning>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT pc_id, tenant_id, branch_id, pc_name, api_base_url, token_fingerprint,
                        provisioned_at, last_validated_at
                 FROM provisioning WHERE singleton = 1",
                [],
                |r| {
                    Ok(Provisioning {
                        pc_id: r.get(0)?,
                        tenant_id: r.get(1)?,
                        branch_id: r.get(2)?,
                        pc_name: r.get(3)?,
                        api_base_url: r.get(4)?,
                        token_fingerprint: r.get(5)?,
                        provisioned_at: r.get(6)?,
                        last_validated_at: r.get(7)?,
                    })
                },
            )
            .optional()?)
    }

    /// Protects `token` and writes the ciphertext token file plus provisioning row.
    pub fn save_provisioning(
        &mut self,
        input: &ProvisioningInput,
        token: &[u8],
        protector: &dyn SecretProtector,
    ) -> Result<Provisioning, StorageError> {
        if token.is_empty() {
            return Err(StorageError::Secret("token must not be empty".into()));
        }
        let fingerprint = token_fingerprint(token);
        let ciphertext = protector.protect(token)?;
        write_secret_file(&self.token_path, &ciphertext)?;
        self.conn.execute(
            "INSERT INTO provisioning (singleton, pc_id, tenant_id, branch_id, pc_name, api_base_url,
                                       token_ciphertext, token_fingerprint, provisioned_at, last_validated_at)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(singleton) DO UPDATE SET
                pc_id = excluded.pc_id,
                tenant_id = excluded.tenant_id,
                branch_id = excluded.branch_id,
                pc_name = excluded.pc_name,
                api_base_url = excluded.api_base_url,
                token_ciphertext = excluded.token_ciphertext,
                token_fingerprint = excluded.token_fingerprint,
                provisioned_at = excluded.provisioned_at,
                last_validated_at = excluded.last_validated_at",
            params![
                input.pc_id,
                input.tenant_id,
                input.branch_id,
                input.pc_name,
                input.api_base_url,
                ciphertext,
                fingerprint,
                input.provisioned_at,
                input.last_validated_at,
            ],
        )?;
        Ok(Provisioning {
            pc_id: input.pc_id.clone(),
            tenant_id: input.tenant_id.clone(),
            branch_id: input.branch_id.clone(),
            pc_name: input.pc_name.clone(),
            api_base_url: input.api_base_url.clone(),
            token_fingerprint: fingerprint,
            provisioned_at: input.provisioned_at.clone(),
            last_validated_at: input.last_validated_at.clone(),
        })
    }

    /// Reads and unprotects the token file, validating it against the stored
    /// fingerprint. Missing/corrupt token file is reported as an error.
    pub fn load_token(&self, protector: &dyn SecretProtector) -> Result<Vec<u8>, StorageError> {
        if !self.token_path.exists() {
            return Err(StorageError::NotFound("token file missing".into()));
        }
        let mut file = fs::File::open(&self.token_path)?;
        let mut ciphertext = Vec::new();
        file.read_to_end(&mut ciphertext)?;
        let token = protector.unprotect(&ciphertext)?;
        let prov = self
            .provisioning()?
            .ok_or_else(|| StorageError::NotFound("provisioning missing".into()))?;
        if token_fingerprint(&token) != prov.token_fingerprint {
            return Err(StorageError::Secret(
                "token file does not match stored fingerprint".into(),
            ));
        }
        Ok(token)
    }

    pub fn touch_provisioning_validated(&mut self, at: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE provisioning SET last_validated_at = ?1 WHERE singleton = 1",
            params![at],
        )?;
        Ok(())
    }

    pub fn clear_provisioning(&mut self) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM provisioning WHERE singleton = 1", [])?;
        match fs::remove_file(&self.token_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    // ---- API runtime state ----

    pub fn api_state(&self) -> Result<ApiState, StorageError> {
        Ok(self.conn.query_row(
            "SELECT last_heartbeat_request_at, last_heartbeat_server_received_at, last_status,
                    consecutive_failures, next_retry_at, credential_state
             FROM api_state WHERE singleton = 1",
            [],
            |r| {
                Ok(ApiState {
                    last_heartbeat_request_at: r.get(0)?,
                    last_heartbeat_server_received_at: r.get(1)?,
                    last_status: r.get(2)?,
                    consecutive_failures: r.get(3)?,
                    next_retry_at: r.get(4)?,
                    credential_state: r.get(5)?,
                })
            },
        )?)
    }

    pub fn save_api_state(&mut self, state: &ApiState) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO api_state (singleton, last_heartbeat_request_at, last_heartbeat_server_received_at,
                                    last_status, consecutive_failures, next_retry_at, credential_state)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(singleton) DO UPDATE SET
                last_heartbeat_request_at = excluded.last_heartbeat_request_at,
                last_heartbeat_server_received_at = excluded.last_heartbeat_server_received_at,
                last_status = excluded.last_status,
                consecutive_failures = excluded.consecutive_failures,
                next_retry_at = excluded.next_retry_at,
                credential_state = excluded.credential_state",
            params![
                state.last_heartbeat_request_at,
                state.last_heartbeat_server_received_at,
                state.last_status,
                state.consecutive_failures,
                state.next_retry_at,
                state.credential_state,
            ],
        )?;
        Ok(())
    }

    // ---- Sync snapshot and assignments ----

    /// Stores the latest `/device/me` PC snapshot, replaces that PC's game
    /// assignments while preserving local installation IDs, and queues newly
    /// seen pending commands. Returns the number of current assignments.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_sync(
        &mut self,
        pc_id: &str,
        pc_raw_json: &str,
        status: Option<&str>,
        active_session_json: Option<&str>,
        received_at: &str,
        games: &[GameAssignmentInput],
        commands: &[CommandInput],
    ) -> Result<usize, StorageError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO pc_snapshot (singleton, raw_json, status, active_session_json, received_at)
             VALUES (1, ?1, ?2, ?3, ?4)
             ON CONFLICT(singleton) DO UPDATE SET
                raw_json = excluded.raw_json,
                status = excluded.status,
                active_session_json = excluded.active_session_json,
                received_at = excluded.received_at",
            params![pc_raw_json, status, active_session_json, received_at],
        )?;

        let existing: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT game_id, installation_id FROM game_assignments WHERE pc_id = ?1",
            )?;
            let rows = stmt.query_map(params![pc_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        let mut keep_ids: Vec<&str> = Vec::with_capacity(games.len());
        for game in games {
            keep_ids.push(game.game_id.as_str());
            let installation_id = existing
                .iter()
                .find(|(gid, _)| gid == &game.game_id)
                .map(|(_, iid)| iid.clone())
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            tx.execute(
                "INSERT INTO game_assignments (pc_id, game_id, installation_id, name, artwork_url,
                                                description, enabled, exe_path, launch_args, working_dir,
                                                is_installed_server, health_status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'unknown')
                 ON CONFLICT(pc_id, game_id) DO UPDATE SET
                    name = excluded.name,
                    artwork_url = excluded.artwork_url,
                    description = excluded.description,
                    enabled = excluded.enabled,
                    exe_path = COALESCE(
                        (SELECT exe_path FROM game_paths
                         WHERE game_id = excluded.game_id
                           AND path_source IN ('device', 'local')),
                        excluded.exe_path
                    ),
                    launch_args = COALESCE(
                        (SELECT launch_args FROM game_paths
                         WHERE game_id = excluded.game_id
                           AND path_source IN ('device', 'local')),
                        excluded.launch_args
                    ),
                    working_dir = COALESCE(
                        (SELECT working_dir FROM game_paths
                         WHERE game_id = excluded.game_id
                           AND path_source IN ('device', 'local')),
                        excluded.working_dir
                    ),
                    is_installed_server = excluded.is_installed_server",
                params![
                    game.pc_id,
                    game.game_id,
                    installation_id,
                    game.name,
                    game.artwork_url,
                    game.description,
                    game.enabled as i64,
                    game.exe_path,
                    game.launch_args,
                    game.working_dir,
                    game.is_installed as i64,
                ],
            )?;
        }
        // Local/device-saved paths always win over the sync snapshot so a
        // staff-entered path survives server refreshes that omit exe_path.
        tx.execute(
            "UPDATE game_assignments
             SET exe_path = COALESCE(
                     (SELECT exe_path FROM game_paths
                      WHERE game_paths.game_id = game_assignments.game_id
                        AND path_source IN ('device', 'local')),
                     exe_path),
                 launch_args = COALESCE(
                     (SELECT launch_args FROM game_paths
                      WHERE game_paths.game_id = game_assignments.game_id
                        AND path_source IN ('device', 'local')),
                     launch_args),
                 working_dir = COALESCE(
                     (SELECT working_dir FROM game_paths
                      WHERE game_paths.game_id = game_assignments.game_id
                        AND path_source IN ('device', 'local')),
                     working_dir)
             WHERE pc_id = ?1",
            params![pc_id],
        )?;
        // Remove assignments no longer present in the server snapshot.
        let all_existing: Vec<String> = existing.into_iter().map(|(gid, _)| gid).collect();
        for gid in all_existing {
            if !keep_ids.contains(&gid.as_str()) {
                tx.execute(
                    "DELETE FROM game_assignments WHERE pc_id = ?1 AND game_id = ?2",
                    params![pc_id, gid],
                )?;
            }
        }

        for cmd in commands {
            tx.execute(
                "INSERT OR IGNORE INTO pending_commands (command_id, pc_id, command_type, payload_json, received_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    cmd.command_id,
                    cmd.pc_id,
                    cmd.command_type,
                    cmd.payload_json,
                    cmd.received_at,
                ],
            )?;
        }
        tx.commit()?;
        Ok(games.len())
    }

    pub fn snapshot(&self) -> Result<Option<PcSnapshotRecord>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT raw_json, status, active_session_json, received_at FROM pc_snapshot WHERE singleton = 1",
                [],
                |r| {
                    Ok(PcSnapshotRecord {
                        raw_json: r.get(0)?,
                        status: r.get(1)?,
                        active_session_json: r.get(2)?,
                        received_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn game_assignments(&self, pc_id: &str) -> Result<Vec<GameAssignmentRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT pc_id, game_id, installation_id, name, artwork_url, description, enabled,
                    exe_path, launch_args, working_dir, is_installed_server,
                    COALESCE(CAST(health_status AS TEXT), '') AS health_status, health_checked_at
             FROM game_assignments WHERE pc_id = ?1 ORDER BY name COLLATE NOCASE, game_id",
        )?;
        let rows = stmt.query_map(params![pc_id], |r| {
            Ok(GameAssignmentRecord {
                pc_id: r.get(0)?,
                game_id: r.get(1)?,
                installation_id: r.get(2)?,
                name: r.get(3)?,
                artwork_url: r.get(4)?,
                description: r.get(5)?,
                enabled: r.get::<_, i64>(6)? != 0,
                exe_path: r.get(7)?,
                launch_args: r.get(8)?,
                working_dir: r.get(9)?,
                is_installed_server: r.get::<_, i64>(10)? != 0,
                health_status: r.get(11)?,
                health_checked_at: r.get(12)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Updates the locally observed install health for one cached assignment.
    /// Returns whether a matching row existed and was updated.
    pub fn set_game_health(
        &self,
        pc_id: &str,
        game_id: &str,
        health_status: &str,
        checked_at: &str,
    ) -> Result<bool, StorageError> {
        if !matches!(health_status, "unknown" | "valid" | "missing" | "invalid") {
            return Err(StorageError::InvalidInput(format!(
                "unsupported game health status '{health_status}'"
            )));
        }
        let changed = self.conn.execute(
            "UPDATE game_assignments
             SET health_status = ?1, health_checked_at = ?2
             WHERE pc_id = ?3 AND game_id = ?4",
            params![health_status, checked_at, pc_id, game_id],
        )?;
        Ok(changed > 0)
    }

    pub fn assignment_count(&self, pc_id: &str) -> Result<i64, StorageError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM game_assignments WHERE pc_id = ?1",
            params![pc_id],
            |r| r.get(0),
        )?)
    }

    // ---- Workspace cache, setup state and local game paths (schema v3) ----

    /// Returns the cached workspace/café identity, if anything was learned yet.
    pub fn workspace_cache(&self) -> Result<Option<WorkspaceCacheRecord>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT tenant_slug, tenant_name, branch_name, pc_name, updated_at
                 FROM workspace_cache WHERE singleton = 1",
                [],
                |r| {
                    Ok(WorkspaceCacheRecord {
                        tenant_slug: r.get(0)?,
                        tenant_name: r.get(1)?,
                        branch_name: r.get(2)?,
                        pc_name: r.get(3)?,
                        updated_at: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Updates the cached workspace/café identity. `None` values keep whatever
    /// was previously cached so a later partial sync cannot erase the name.
    #[allow(clippy::too_many_arguments)]
    pub fn update_workspace_cache(
        &mut self,
        tenant_slug: Option<&str>,
        tenant_name: Option<&str>,
        branch_name: Option<&str>,
        pc_name: Option<&str>,
        updated_at: &str,
    ) -> Result<WorkspaceCacheRecord, StorageError> {
        let slug = clean_optional(tenant_slug);
        let name = clean_optional(tenant_name);
        let branch = clean_optional(branch_name);
        let pc = clean_optional(pc_name);
        self.conn.execute(
            "INSERT INTO workspace_cache (singleton, tenant_slug, tenant_name, branch_name, pc_name, updated_at)
             VALUES (1, ?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(singleton) DO UPDATE SET
                tenant_slug = COALESCE(excluded.tenant_slug, workspace_cache.tenant_slug),
                tenant_name = COALESCE(excluded.tenant_name, workspace_cache.tenant_name),
                branch_name = COALESCE(excluded.branch_name, workspace_cache.branch_name),
                pc_name = COALESCE(excluded.pc_name, workspace_cache.pc_name),
                updated_at = excluded.updated_at",
            params![slug, name, branch, pc, updated_at],
        )?;
        self.workspace_cache()?
            .ok_or_else(|| StorageError::Corrupt("workspace cache update failed".into()))
    }

    /// Whether staff finished the first-run setup wizard at least once.
    pub fn setup_completed(&self) -> Result<bool, StorageError> {
        Ok(Self::get_meta_from(&self.conn, "setup_completed")?.as_deref() == Some("true"))
    }

    /// Persists the completed setup flag idempotently.
    pub fn mark_setup_completed(&mut self, at: &str) -> Result<(), StorageError> {
        self.set_meta("setup_completed", "true")?;
        self.set_meta("setup_completed_at", at)?;
        Ok(())
    }

    /// Saves (or replaces) the locally remembered executable path for a game.
    /// `path_source` is one of `panel`, `local` or `device`.
    pub fn save_game_path(
        &mut self,
        game_id: &str,
        exe_path: &str,
        working_dir: Option<&str>,
        launch_args: Option<&str>,
        path_source: &str,
        updated_at: &str,
    ) -> Result<GamePathRecord, StorageError> {
        if !matches!(path_source, "panel" | "local" | "device") {
            return Err(StorageError::InvalidInput(format!(
                "unsupported path source '{path_source}'"
            )));
        }
        if game_id.trim().is_empty() || exe_path.trim().is_empty() {
            return Err(StorageError::InvalidInput(
                "game_id and exe_path must not be empty".into(),
            ));
        }
        let working_dir = clean_optional(working_dir);
        let launch_args = clean_optional(launch_args);
        self.conn.execute(
            "INSERT INTO game_paths (game_id, exe_path, working_dir, launch_args, path_source, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(game_id) DO UPDATE SET
                exe_path = excluded.exe_path,
                working_dir = excluded.working_dir,
                launch_args = excluded.launch_args,
                path_source = excluded.path_source,
                updated_at = excluded.updated_at",
            params![game_id, exe_path, working_dir, launch_args, path_source, updated_at],
        )?;
        Ok(GamePathRecord {
            game_id: game_id.to_string(),
            exe_path: exe_path.to_string(),
            working_dir: working_dir.map(ToString::to_string),
            launch_args: launch_args.map(ToString::to_string),
            path_source: path_source.to_string(),
            updated_at: updated_at.to_string(),
        })
    }

    pub fn game_path(&self, game_id: &str) -> Result<Option<GamePathRecord>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT game_id, exe_path, working_dir, launch_args, path_source, updated_at
                 FROM game_paths WHERE game_id = ?1",
                params![game_id],
                |r| {
                    Ok(GamePathRecord {
                        game_id: r.get(0)?,
                        exe_path: r.get(1)?,
                        working_dir: r.get(2)?,
                        launch_args: r.get(3)?,
                        path_source: r.get(4)?,
                        updated_at: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn game_paths(&self) -> Result<Vec<GamePathRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT game_id, exe_path, working_dir, launch_args, path_source, updated_at
             FROM game_paths ORDER BY game_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(GamePathRecord {
                game_id: r.get(0)?,
                exe_path: r.get(1)?,
                working_dir: r.get(2)?,
                launch_args: r.get(3)?,
                path_source: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Saves metadata for a locally configured/default game entry.
    pub fn upsert_local_game(&mut self, input: &LocalGameInput) -> Result<(), StorageError> {
        if input.game_id.trim().is_empty() || input.installation_id.trim().is_empty() {
            return Err(StorageError::InvalidInput(
                "game_id and installation_id must not be empty".into(),
            ));
        }
        self.conn.execute(
            "INSERT INTO local_games (game_id, installation_id, name, artwork_url, description, enabled, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(game_id) DO UPDATE SET
                installation_id = excluded.installation_id,
                name = excluded.name,
                artwork_url = excluded.artwork_url,
                description = excluded.description,
                enabled = excluded.enabled,
                updated_at = excluded.updated_at",
            params![
                input.game_id,
                input.installation_id,
                input.name,
                input.artwork_url,
                input.description,
                input.enabled as i64,
                input.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn local_game(&self, game_id: &str) -> Result<Option<LocalGameRecord>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT game_id, installation_id, name, artwork_url, description, enabled, updated_at
                 FROM local_games WHERE game_id = ?1",
                params![game_id],
                |r| {
                    Ok(LocalGameRecord {
                        game_id: r.get(0)?,
                        installation_id: r.get(1)?,
                        name: r.get(2)?,
                        artwork_url: r.get(3)?,
                        description: r.get(4)?,
                        enabled: r.get::<_, i64>(5)? != 0,
                        updated_at: r.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn local_games(&self) -> Result<Vec<LocalGameRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT game_id, installation_id, name, artwork_url, description, enabled, updated_at
             FROM local_games ORDER BY name COLLATE NOCASE, game_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(LocalGameRecord {
                game_id: r.get(0)?,
                installation_id: r.get(1)?,
                name: r.get(2)?,
                artwork_url: r.get(3)?,
                description: r.get(4)?,
                enabled: r.get::<_, i64>(5)? != 0,
                updated_at: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Replaces the cached `/device/workspace` game list. Local `game_paths`
    /// entries are untouched.
    pub fn apply_workspace(
        &mut self,
        games: &[WorkspaceGameInput],
        updated_at: &str,
    ) -> Result<usize, StorageError> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM workspace_games", [])?;
        for game in games {
            let path_source = clean_optional(game.path_source.as_deref());
            if let Some(source) = path_source {
                if !matches!(source, "panel" | "device") {
                    return Err(StorageError::InvalidInput(format!(
                        "unsupported path source '{source}'"
                    )));
                }
            }
            tx.execute(
                "INSERT INTO workspace_games (game_id, installation_id, name, artwork_url, description,
                                              enabled, exe_path, working_dir, launch_args, path_source, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(game_id) DO UPDATE SET
                    installation_id = excluded.installation_id,
                    name = excluded.name,
                    artwork_url = excluded.artwork_url,
                    description = excluded.description,
                    enabled = excluded.enabled,
                    exe_path = excluded.exe_path,
                    working_dir = excluded.working_dir,
                    launch_args = excluded.launch_args,
                    path_source = excluded.path_source,
                    updated_at = excluded.updated_at",
                params![
                    game.game_id,
                    game.installation_id,
                    game.name,
                    game.artwork_url,
                    game.description,
                    game.enabled as i64,
                    clean_optional(game.exe_path.as_deref()),
                    clean_optional(game.working_dir.as_deref()),
                    clean_optional(game.launch_args.as_deref()),
                    path_source,
                    updated_at,
                ],
            )?;
        }
        tx.commit()?;
        Ok(games.len())
    }

    pub fn workspace_games(&self) -> Result<Vec<WorkspaceGameRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT game_id, installation_id, name, artwork_url, description, enabled,
                    exe_path, working_dir, launch_args, path_source, updated_at
             FROM workspace_games ORDER BY name COLLATE NOCASE, game_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WorkspaceGameRecord {
                game_id: r.get(0)?,
                installation_id: r.get(1)?,
                name: r.get(2)?,
                artwork_url: r.get(3)?,
                description: r.get(4)?,
                enabled: r.get::<_, i64>(5)? != 0,
                exe_path: r.get(6)?,
                working_dir: r.get(7)?,
                launch_args: r.get(8)?,
                path_source: r.get(9)?,
                updated_at: r.get(10)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Merges panel assignments, cached workspace games, local paths and local
    /// template entries into one effective view. Never exposed directly over
    /// IPC; handlers strip executable paths first.
    pub fn list_effective_games(
        &self,
        pc_id: &str,
    ) -> Result<Vec<EffectiveGameRecord>, StorageError> {
        use std::collections::HashMap;

        let assignments = self.game_assignments(pc_id)?;
        let workspace = self.workspace_games()?;
        let locals = self.local_games()?;
        let path_rows = self.game_paths()?;
        let paths: HashMap<String, GamePathRecord> = path_rows
            .into_iter()
            .map(|row| (row.game_id.clone(), row))
            .collect();

        let mut ordered: Vec<String> = Vec::new();
        let mut merged: HashMap<String, EffectiveGameRecord> = HashMap::new();
        let mut workspace_by_id: HashMap<String, WorkspaceGameRecord> = HashMap::new();
        for record in &workspace {
            workspace_by_id.insert(record.game_id.clone(), record.clone());
        }

        for assignment in assignments {
            let game_id = assignment.game_id.clone();
            ordered.push(game_id.clone());
            merged.insert(
                game_id,
                EffectiveGameRecord {
                    game_id: assignment.game_id,
                    installation_id: assignment.installation_id,
                    name: assignment.name,
                    artwork_url: assignment.artwork_url,
                    description: assignment.description,
                    enabled: assignment.enabled,
                    exe_path: assignment.exe_path,
                    working_dir: assignment.working_dir,
                    launch_args: assignment.launch_args,
                    path_source: None,
                    health_status: assignment.health_status,
                },
            );
        }

        for record in &workspace {
            let game_id = &record.game_id;
            if let Some(existing) = merged.get_mut(game_id) {
                // Workspace metadata is authoritative for panel games, while
                // the assignment health check stays with the cached row.
                existing.installation_id = record.installation_id.clone();
                existing.name = record.name.clone();
                existing.artwork_url = record.artwork_url.clone();
                existing.description = record.description.clone();
                existing.enabled = record.enabled;
            } else {
                ordered.push(game_id.clone());
                merged.insert(
                    game_id.clone(),
                    EffectiveGameRecord {
                        game_id: game_id.clone(),
                        installation_id: record.installation_id.clone(),
                        name: record.name.clone(),
                        artwork_url: record.artwork_url.clone(),
                        description: record.description.clone(),
                        enabled: record.enabled,
                        exe_path: record.exe_path.clone(),
                        working_dir: record.working_dir.clone(),
                        launch_args: record.launch_args.clone(),
                        path_source: record.path_source.clone(),
                        health_status: "unknown".to_string(),
                    },
                );
            }
        }

        for local in &locals {
            if !merged.contains_key(&local.game_id) {
                ordered.push(local.game_id.clone());
                merged.insert(
                    local.game_id.clone(),
                    EffectiveGameRecord {
                        game_id: local.game_id.clone(),
                        installation_id: local.installation_id.clone(),
                        name: local.name.clone(),
                        artwork_url: local.artwork_url.clone(),
                        description: local.description.clone(),
                        enabled: local.enabled,
                        exe_path: None,
                        working_dir: None,
                        launch_args: None,
                        path_source: None,
                        health_status: "unknown".to_string(),
                    },
                );
            }
        }

        let mut out = Vec::with_capacity(ordered.len());
        for game_id in ordered {
            let Some(mut record) = merged.remove(&game_id) else {
                continue;
            };
            let workspace_record = workspace_by_id.get(&game_id);
            // Panel-provided workspace path is used only when no local/device
            // override exists.
            if !matches!(
                record.path_source.as_deref(),
                Some("device") | Some("local")
            ) {
                if let Some(ws) = workspace_record {
                    if clean_optional(ws.exe_path.as_deref()).is_some() {
                        record.exe_path =
                            clean_optional(ws.exe_path.as_deref()).map(ToString::to_string);
                        record.path_source =
                            ws.path_source.clone().or_else(|| Some("panel".to_string()));
                    }
                    if record.working_dir.is_none() {
                        record.working_dir =
                            clean_optional(ws.working_dir.as_deref()).map(ToString::to_string);
                    }
                    if record.launch_args.is_none() {
                        record.launch_args =
                            clean_optional(ws.launch_args.as_deref()).map(ToString::to_string);
                    }
                }
            }
            if let Some(path) = paths.get(&game_id) {
                record.exe_path = Some(path.exe_path.clone());
                if path.working_dir.is_some() {
                    record.working_dir = path.working_dir.clone();
                }
                if path.launch_args.is_some() {
                    record.launch_args = path.launch_args.clone();
                }
                record.path_source = Some(path.path_source.clone());
            } else if clean_optional(record.exe_path.as_deref()).is_none() {
                record.exe_path = None;
                record.path_source = None;
            } else if record.path_source.is_none() {
                record.path_source = Some("panel".to_string());
            }
            out.push(record);
        }
        Ok(out)
    }

    pub fn effective_game(
        &self,
        pc_id: &str,
        game_id: &str,
    ) -> Result<Option<EffectiveGameRecord>, StorageError> {
        Ok(self
            .list_effective_games(pc_id)?
            .into_iter()
            .find(|record| record.game_id == game_id))
    }

    // ---- Commands and ack outbox ----

    pub fn pending_commands(&self) -> Result<Vec<PendingCommandRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT command_id, pc_id, command_type, payload_json, received_at, executed_at, execution_result_json
             FROM pending_commands ORDER BY received_at, command_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PendingCommandRecord {
                command_id: r.get(0)?,
                pc_id: r.get(1)?,
                command_type: r.get(2)?,
                payload_json: r.get(3)?,
                received_at: r.get(4)?,
                executed_at: r.get(5)?,
                execution_result_json: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn pending_command(
        &self,
        command_id: &str,
    ) -> Result<Option<PendingCommandRecord>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT command_id, pc_id, command_type, payload_json, received_at, executed_at, execution_result_json
                 FROM pending_commands WHERE command_id = ?1",
                params![command_id],
                |r| {
                    Ok(PendingCommandRecord {
                        command_id: r.get(0)?,
                        pc_id: r.get(1)?,
                        command_type: r.get(2)?,
                        payload_json: r.get(3)?,
                        received_at: r.get(4)?,
                        executed_at: r.get(5)?,
                        execution_result_json: r.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    /// Counts commands still awaiting work: not yet executed, or executed but
    /// not yet acknowledged by the server.
    pub fn pending_command_count(&self) -> Result<i64, StorageError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*)
             FROM pending_commands pc
             LEFT JOIN command_outbox o ON o.command_id = pc.command_id
             WHERE pc.executed_at IS NULL OR o.acked_at IS NULL",
            [],
            |r| r.get(0),
        )?)
    }

    /// Atomically records the first execution of `command_id` and queues its ack.
    /// Returns `true` if this call executed/recorded it; `false` if it was
    /// already executed (execute-once guarantee).
    pub fn record_execution(
        &mut self,
        command_id: &str,
        executed_at: &str,
        success: bool,
        result: &Value,
    ) -> Result<bool, StorageError> {
        let result_json = serde_json::to_string(result)?;
        let execution_record = serde_json::json!({
            "success": success,
            "result": result,
        });
        let execution_json = serde_json::to_string(&execution_record)?;
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE pending_commands
             SET executed_at = ?1, execution_result_json = ?2
             WHERE command_id = ?3 AND executed_at IS NULL",
            params![executed_at, execution_json, command_id],
        )?;
        if changed == 1 {
            tx.execute(
                "INSERT OR IGNORE INTO command_outbox (command_id, success, result_json)
                 VALUES (?1, ?2, ?3)",
                params![command_id, success as i64, result_json],
            )?;
        } else {
            let exists: Option<String> = tx
                .query_row(
                    "SELECT command_id FROM pending_commands WHERE command_id = ?1",
                    params![command_id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(StorageError::NotFound(format!("command {command_id}")));
            }
        }
        tx.commit()?;
        Ok(changed == 1)
    }

    pub fn outbox_rows(&self) -> Result<Vec<OutboxRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT command_id, success, result_json, ack_attempts, last_ack_at, acked_at
             FROM command_outbox WHERE acked_at IS NULL ORDER BY rowid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(OutboxRecord {
                command_id: r.get(0)?,
                success: r.get::<_, i64>(1)? != 0,
                result_json: r.get(2)?,
                ack_attempts: r.get(3)?,
                last_ack_at: r.get(4)?,
                acked_at: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn outbox_row(&self, command_id: &str) -> Result<Option<OutboxRecord>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT command_id, success, result_json, ack_attempts, last_ack_at, acked_at
                 FROM command_outbox WHERE command_id = ?1",
                params![command_id],
                |r| {
                    Ok(OutboxRecord {
                        command_id: r.get(0)?,
                        success: r.get::<_, i64>(1)? != 0,
                        result_json: r.get(2)?,
                        ack_attempts: r.get(3)?,
                        last_ack_at: r.get(4)?,
                        acked_at: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn record_ack_attempt(&mut self, command_id: &str, at: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE command_outbox
             SET ack_attempts = ack_attempts + 1, last_ack_at = ?1
             WHERE command_id = ?2",
            params![at, command_id],
        )?;
        Ok(())
    }

    pub fn mark_outbox_acked(&mut self, command_id: &str, at: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE command_outbox
             SET ack_attempts = ack_attempts + 1, last_ack_at = ?1, acked_at = ?2
             WHERE command_id = ?3",
            params![at, at, command_id],
        )?;
        Ok(())
    }

    /// Drops an outbox row, e.g. when the server answers 404 command_not_found.
    pub fn delete_outbox_entry(&mut self, command_id: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM command_outbox WHERE command_id = ?1",
            params![command_id],
        )?;
        Ok(())
    }

    // ---- Journal ----

    pub fn journal(
        &mut self,
        event_type: &str,
        entity_id: Option<&str>,
        details: &Value,
    ) -> Result<(), StorageError> {
        let details_json = serde_json::to_string(details)?;
        self.conn.execute(
            "INSERT INTO journal (event_type, entity_id, details_json, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![event_type, entity_id, details_json, now_iso()],
        )?;
        Ok(())
    }

    pub fn journal_rows(&self) -> Result<Vec<JournalRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, event_type, entity_id, details_json, created_at FROM journal ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(JournalRecord {
                id: r.get(0)?,
                event_type: r.get(1)?,
                entity_id: r.get(2)?,
                details_json: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    // ---- Lockdown / maintenance state (schema v2) ----

    pub fn lockdown_state(&self) -> Result<Option<LockdownRecord>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT installed, lockdown_state, kiosk_user, kiosk_sid, kiosk_exe,
                        maintenance_duration_s, policy_snapshot_json,
                        keyboard_filter_snapshot_json, reboot_required, maintenance_state,
                        maintenance_authorization_id, maintenance_staff_user_id,
                        maintenance_staff_name, maintenance_expires_at,
                        maintenance_started_at, maintenance_reason, keyboard_filter_pending,
                        last_applied_at, last_applied_actions_json, last_error, updated_at
                 FROM lockdown_state WHERE singleton = 1",
                [],
                |r| {
                    Ok(LockdownRecord {
                        installed: r.get::<_, i64>(0)? != 0,
                        lockdown_state: r.get(1)?,
                        kiosk_user: r.get(2)?,
                        kiosk_sid: r.get(3)?,
                        kiosk_exe: r.get(4)?,
                        maintenance_duration_s: r.get::<_, Option<i64>>(5)?.map(|v| v as u32),
                        policy_snapshot_json: r.get(6)?,
                        keyboard_filter_snapshot_json: r.get(7)?,
                        reboot_required: r.get::<_, i64>(8)? != 0,
                        maintenance_state: r.get(9)?,
                        maintenance_authorization_id: r.get(10)?,
                        maintenance_staff_user_id: r.get(11)?,
                        maintenance_staff_name: r.get(12)?,
                        maintenance_expires_at: r.get(13)?,
                        maintenance_started_at: r.get(14)?,
                        maintenance_reason: r.get(15)?,
                        keyboard_filter_pending: r.get::<_, i64>(16)? != 0,
                        last_applied_at: r.get(17)?,
                        last_applied_actions_json: r.get(18)?,
                        last_error: r.get(19)?,
                        updated_at: r.get(20)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn save_lockdown_state(&mut self, record: &LockdownRecord) -> Result<(), StorageError> {
        if !matches!(
            record.lockdown_state.as_str(),
            "inactive" | "installed" | "needs_reboot" | "error"
        ) {
            return Err(StorageError::InvalidInput(format!(
                "unsupported lockdown state '{}'",
                record.lockdown_state
            )));
        }
        if !matches!(
            record.maintenance_state.as_str(),
            "idle" | "authorized" | "active" | "relocking"
        ) {
            return Err(StorageError::InvalidInput(format!(
                "unsupported maintenance state '{}'",
                record.maintenance_state
            )));
        }
        self.conn.execute(
            "INSERT INTO lockdown_state (
                singleton, installed, lockdown_state, kiosk_user, kiosk_sid, kiosk_exe,
                maintenance_duration_s, policy_snapshot_json, keyboard_filter_snapshot_json,
                reboot_required, maintenance_state, maintenance_authorization_id,
                maintenance_staff_user_id, maintenance_staff_name, maintenance_expires_at,
                maintenance_started_at, maintenance_reason, keyboard_filter_pending,
                last_applied_at, last_applied_actions_json, last_error, updated_at
             ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                       ?16, ?17, ?18, ?19, ?20, ?21)
             ON CONFLICT(singleton) DO UPDATE SET
                installed = excluded.installed,
                lockdown_state = excluded.lockdown_state,
                kiosk_user = excluded.kiosk_user,
                kiosk_sid = excluded.kiosk_sid,
                kiosk_exe = excluded.kiosk_exe,
                maintenance_duration_s = excluded.maintenance_duration_s,
                policy_snapshot_json = excluded.policy_snapshot_json,
                keyboard_filter_snapshot_json = excluded.keyboard_filter_snapshot_json,
                reboot_required = excluded.reboot_required,
                maintenance_state = excluded.maintenance_state,
                maintenance_authorization_id = excluded.maintenance_authorization_id,
                maintenance_staff_user_id = excluded.maintenance_staff_user_id,
                maintenance_staff_name = excluded.maintenance_staff_name,
                maintenance_expires_at = excluded.maintenance_expires_at,
                maintenance_started_at = excluded.maintenance_started_at,
                maintenance_reason = excluded.maintenance_reason,
                keyboard_filter_pending = excluded.keyboard_filter_pending,
                last_applied_at = excluded.last_applied_at,
                last_applied_actions_json = excluded.last_applied_actions_json,
                last_error = excluded.last_error,
                updated_at = excluded.updated_at",
            params![
                record.installed as i64,
                record.lockdown_state,
                record.kiosk_user,
                record.kiosk_sid,
                record.kiosk_exe,
                record.maintenance_duration_s.map(|v| v as i64),
                record.policy_snapshot_json,
                record.keyboard_filter_snapshot_json,
                record.reboot_required as i64,
                record.maintenance_state,
                record.maintenance_authorization_id,
                record.maintenance_staff_user_id,
                record.maintenance_staff_name,
                record.maintenance_expires_at,
                record.maintenance_started_at,
                record.maintenance_reason,
                record.keyboard_filter_pending as i64,
                record.last_applied_at,
                record.last_applied_actions_json,
                record.last_error,
                record.updated_at,
            ],
        )?;
        Ok(())
    }
}

fn map_open_error(err: rusqlite::Error) -> StorageError {
    match &err {
        rusqlite::Error::SqliteFailure(code, msg) => {
            let msg_lower = msg.as_deref().unwrap_or("").to_ascii_lowercase();
            if code.code == rusqlite::ErrorCode::DatabaseCorrupt
                || code.code == rusqlite::ErrorCode::NotADatabase
                || msg_lower.contains("not a database")
                || msg_lower.contains("malformed")
                || msg_lower.contains("corrupt")
            {
                return StorageError::Corrupt(err.to_string());
            }
            StorageError::Sqlite(err)
        }
        _ => StorageError::Sqlite(err),
    }
}

fn write_secret_file(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("token"),
        Uuid::new_v4()
    ));
    {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    // On Windows the file contains DPAPI ciphertext only; the agent startup
    // paths harden the state-directory ACL before opening the store or writing
    // this file, so `device-token.dpapi` inherits the protected
    // SYSTEM/Administrators/current-user DACL.
    fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Loads raw bytes helper for tests/diagnostics without exposing secrets.
pub fn file_contains_bytes(path: &Path, needle: &[u8]) -> bool {
    match fs::read(path) {
        Ok(bytes) => bytes.windows(needle.len()).any(|w| w == needle),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use tempfile::tempdir;

    use super::*;
    use crate::protector::DevFallbackProtector;

    fn input() -> ProvisioningInput {
        ProvisioningInput {
            pc_id: "11111111-1111-4111-8111-111111111111".into(),
            tenant_id: "22222222-2222-4222-8222-222222222222".into(),
            branch_id: "33333333-3333-4333-8333-333333333333".into(),
            pc_name: "Real-PC-1".into(),
            api_base_url: "http://127.0.0.1:8000".into(),
            provisioned_at: "2026-12-20T10:00:00Z".into(),
            last_validated_at: "2026-12-20T10:00:00Z".into(),
        }
    }

    #[test]
    fn fresh_database_migrates_and_generates_stable_installation_id() {
        let dir = tempdir().unwrap();
        let mut store = StateStore::open_in_dir(dir.path()).unwrap();
        assert_eq!(store.schema_version().unwrap(), 3);
        assert!(store.recovered_from().is_none());
        let tables = store.table_names().unwrap();
        for expected in [
            "meta",
            "provisioning",
            "api_state",
            "pc_snapshot",
            "game_assignments",
            "pending_commands",
            "command_outbox",
            "local_sessions",
            "offline_events",
            "journal",
            "lockdown_state",
            "workspace_cache",
            "game_paths",
            "local_games",
            "workspace_games",
        ] {
            assert!(
                tables.contains(&expected.to_string()),
                "missing table {expected}"
            );
        }
        let id = store.installation_id().to_string();
        assert!(Uuid::parse_str(&id).is_ok());
        let state = store.api_state().unwrap();
        assert_eq!(state.credential_state, "unknown");
        assert_eq!(state.consecutive_failures, 0);
        store
            .journal("test.event", Some("e1"), &serde_json::json!({"ok": true}))
            .unwrap();
        drop(store);

        let reopened = StateStore::open_in_dir(dir.path()).unwrap();
        assert_eq!(reopened.installation_id(), id);
        assert!(reopened.recovered_from().is_none());
        assert_eq!(reopened.journal_rows().unwrap().len(), 1);
    }

    #[test]
    fn v0_database_upgrades_in_a_transaction() {
        let dir = tempdir().unwrap();
        let db = dir.path().join(DB_FILENAME);
        {
            // Simulate a pre-migration SQLite file (user_version = 0).
            std::fs::write(&db, b"").unwrap();
            let conn = Connection::open(&db).unwrap();
            conn.pragma_update(None, "user_version", 0).unwrap();
            conn.execute_batch("CREATE TABLE legacy_marker (id INTEGER PRIMARY KEY);")
                .unwrap();
        }
        let store = StateStore::open(&db).unwrap();
        assert_eq!(store.schema_version().unwrap(), 3);
        assert!(store.table_names().unwrap().contains(&"meta".to_string()));
        assert!(store
            .table_names()
            .unwrap()
            .contains(&"pending_commands".to_string()));
    }

    #[test]
    fn corrupt_database_moves_aside_and_recreates_fresh() {
        let dir = tempdir().unwrap();
        let db = dir.path().join(DB_FILENAME);
        std::fs::write(&db, b"this is definitely not a sqlite database file").unwrap();
        let store = StateStore::open_in_dir(dir.path()).unwrap();
        let broken = store.recovered_from().expect("recovered path");
        assert!(broken.exists());
        assert!(broken
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("agent.db.broken-"));
        assert_eq!(
            std::fs::read(broken).unwrap(),
            b"this is definitely not a sqlite database file"
        );
        assert_eq!(store.schema_version().unwrap(), 3);
        assert!(store.provisioning().unwrap().is_none());
    }

    #[test]
    fn provisioning_stores_ciphertext_only_and_loads_token_with_fingerprint() {
        let dir = tempdir().unwrap();
        let mut store = StateStore::open_in_dir(dir.path()).unwrap();
        let protector = DevFallbackProtector::new();
        let token = b"ggdev_plaintext_token_must_never_be_on_disk_1234567890";
        let prov = store
            .save_provisioning(&input(), token, &protector)
            .unwrap();
        assert_eq!(prov.token_fingerprint.len(), 16);
        assert_eq!(prov.token_fingerprint, token_fingerprint(token));
        assert_ne!(prov.token_fingerprint, String::from_utf8_lossy(token));
        assert_eq!(store.load_token(&protector).unwrap(), token);

        // Token file has 0600 permissions on Unix.
        #[cfg(unix)]
        {
            let mode = std::fs::metadata(store.token_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Plaintext token must not appear anywhere in DB, WAL/SHM or token file.
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let bytes = std::fs::read(&path).unwrap();
                assert!(
                    !bytes.windows(token.len()).any(|w| w == token),
                    "plaintext token leaked into {}",
                    path.display()
                );
            }
        }

        // Stored provisioning row carries only ciphertext + fingerprint.
        let raw: Vec<u8> = store
            .conn
            .query_row(
                "SELECT token_ciphertext FROM provisioning WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(crate::protector::is_dev_ciphertext(&raw));
        assert!(!raw.windows(token.len()).any(|w| w == token));

        // Tampered token file fails fingerprint/format validation.
        std::fs::write(store.token_path(), b"garbage").unwrap();
        assert!(store.load_token(&protector).is_err());
        std::fs::remove_file(store.token_path()).unwrap();
        assert!(matches!(
            store.load_token(&protector),
            Err(StorageError::NotFound(_))
        ));
    }

    #[test]
    fn sync_upserts_snapshot_assignments_and_keeps_installation_ids() {
        let dir = tempdir().unwrap();
        let mut store = StateStore::open_in_dir(dir.path()).unwrap();
        let pc_id = "11111111-1111-4111-8111-111111111111";
        let game1 = GameAssignmentInput {
            pc_id: pc_id.into(),
            game_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".into(),
            name: "Counter Strike".into(),
            artwork_url: Some("/uploads/games/cs.png".into()),
            description: None,
            enabled: true,
            exe_path: Some("C:\\Games\\cs.exe".into()),
            launch_args: Some("-console".into()),
            working_dir: Some("C:\\Games".into()),
            is_installed: true,
        };
        let game2 = GameAssignmentInput {
            game_id: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".into(),
            name: "Valorant".into(),
            ..game1.clone()
        };
        let cmd = CommandInput {
            command_id: "55555555-5555-4555-8555-555555555555".into(),
            pc_id: pc_id.into(),
            command_type: "sync_games".into(),
            payload_json: "{}".into(),
            received_at: "2026-12-20T10:00:00Z".into(),
        };
        let count = store
            .apply_sync(
                pc_id,
                r#"{"id":"1111"}"#,
                Some("available"),
                None,
                "2026-12-20T10:00:01Z",
                &[game1.clone(), game2.clone()],
                std::slice::from_ref(&cmd),
            )
            .unwrap();
        assert_eq!(count, 2);
        let first = store.game_assignments(pc_id).unwrap();
        assert_eq!(first.len(), 2);
        let cs_iid = first
            .iter()
            .find(|g| g.name == "Counter Strike")
            .unwrap()
            .installation_id
            .clone();

        // Re-sync with same game + a new one: old installation_id stays, removed game disappears.
        let game3 = GameAssignmentInput {
            game_id: "cccccccc-cccc-4ccc-8ccc-cccccccccccc".into(),
            name: "Dota 2".into(),
            ..game1.clone()
        };
        store
            .apply_sync(
                pc_id,
                r#"{"id":"1111","status":"occupied"}"#,
                Some("occupied"),
                None,
                "2026-12-20T10:01:01Z",
                &[game1, game3],
                std::slice::from_ref(&cmd),
            )
            .unwrap();
        let second = store.game_assignments(pc_id).unwrap();
        assert_eq!(second.len(), 2);
        assert_eq!(
            second
                .iter()
                .find(|g| g.name == "Counter Strike")
                .unwrap()
                .installation_id,
            cs_iid
        );
        assert!(second.iter().all(|g| g.name != "Valorant"));
        assert_eq!(store.pending_commands().unwrap().len(), 1);
        let snap = store.snapshot().unwrap().unwrap();
        assert_eq!(snap.status.as_deref(), Some("occupied"));
        assert_eq!(snap.received_at, "2026-12-20T10:01:01Z");
    }

    #[test]
    fn record_execution_is_execute_once_and_creates_outbox() {
        let dir = tempdir().unwrap();
        let mut store = StateStore::open_in_dir(dir.path()).unwrap();
        let pc_id = "11111111-1111-4111-8111-111111111111";
        let cmd = CommandInput {
            command_id: "55555555-5555-4555-8555-555555555555".into(),
            pc_id: pc_id.into(),
            command_type: "sync_games".into(),
            payload_json: "{}".into(),
            received_at: "2026-12-20T10:00:00Z".into(),
        };
        store
            .apply_sync(pc_id, "{}", None, None, "2026-12-20T10:00:00Z", &[], &[cmd])
            .unwrap();
        let id = "55555555-5555-4555-8555-555555555555";
        assert!(store
            .record_execution(
                id,
                "2026-12-20T10:00:01Z",
                true,
                &serde_json::json!({"count": 1})
            )
            .unwrap());
        assert!(!store
            .record_execution(
                id,
                "2026-12-20T10:00:02Z",
                true,
                &serde_json::json!({"count": 99})
            )
            .unwrap());
        let row = store.pending_command(id).unwrap().unwrap();
        assert_eq!(row.executed_at.as_deref(), Some("2026-12-20T10:00:01Z"));
        let outbox = store.outbox_rows().unwrap();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0].command_id, id);
        assert!(outbox[0].success);
        assert_eq!(outbox[0].result_json.as_deref(), Some(r#"{"count":1}"#));
        assert!(store.outbox_row(id).unwrap().unwrap().acked_at.is_none());
        store
            .record_ack_attempt(id, "2026-12-20T10:00:03Z")
            .unwrap();
        store.mark_outbox_acked(id, "2026-12-20T10:00:04Z").unwrap();
        assert_eq!(store.outbox_row(id).unwrap().unwrap().ack_attempts, 2);
        assert_eq!(
            store.outbox_row(id).unwrap().unwrap().acked_at.as_deref(),
            Some("2026-12-20T10:00:04Z")
        );
        assert!(store.outbox_rows().unwrap().is_empty());
    }

    #[test]
    fn set_game_health_updates_matching_rows_and_rejects_invalid_status() {
        let dir = tempdir().unwrap();
        let mut store = StateStore::open_in_dir(dir.path()).unwrap();
        let pc_id = "11111111-1111-4111-8111-111111111111";
        let game_id = "44444444-4444-4444-8444-000000000001";
        let game = GameAssignmentInput {
            pc_id: pc_id.into(),
            game_id: game_id.into(),
            name: "Game 1".into(),
            artwork_url: None,
            description: None,
            enabled: true,
            exe_path: Some("C:\\Games\\game.exe".into()),
            launch_args: None,
            working_dir: None,
            is_installed: true,
        };
        store
            .apply_sync(
                pc_id,
                "{}",
                None,
                None,
                "2026-12-20T10:00:00Z",
                &[game],
                &[],
            )
            .unwrap();

        let initial = store.game_assignments(pc_id).unwrap();
        assert_eq!(initial[0].health_status, "unknown");
        assert!(initial[0].health_checked_at.is_none());

        for (index, status) in ["valid", "missing", "invalid", "unknown"]
            .into_iter()
            .enumerate()
        {
            let checked_at = format!("2026-12-20T10:00:0{}Z", index + 1);
            assert!(store
                .set_game_health(pc_id, game_id, status, &checked_at)
                .unwrap());
            let rows = store.game_assignments(pc_id).unwrap();
            assert_eq!(rows[0].health_status, status);
            assert_eq!(
                rows[0].health_checked_at.as_deref(),
                Some(checked_at.as_str())
            );
        }

        // Missing pc/game combination reports no row changed.
        assert!(!store
            .set_game_health(
                pc_id,
                "44444444-4444-4444-8444-999999999999",
                "valid",
                "2026-12-20T10:01:00Z"
            )
            .unwrap());
        assert!(!store
            .set_game_health(
                "99999999-9999-4999-8999-999999999999",
                game_id,
                "valid",
                "2026-12-20T10:01:00Z"
            )
            .unwrap());

        // Invalid health status is rejected before touching the row.
        let err = store
            .set_game_health(pc_id, game_id, "broken", "2026-12-20T10:02:00Z")
            .unwrap_err();
        assert!(matches!(err, StorageError::InvalidInput(_)));
        let rows = store.game_assignments(pc_id).unwrap();
        assert_eq!(rows[0].health_status, "unknown");
        assert_eq!(
            rows[0].health_checked_at.as_deref(),
            Some("2026-12-20T10:00:04Z")
        );
    }

    #[test]
    fn v2_database_upgrades_to_v3_preserving_existing_data() {
        let dir = tempdir().unwrap();
        let db = dir.path().join(DB_FILENAME);
        {
            let conn = Connection::open(&db).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.execute_batch(crate::migrations::V1_SCHEMA).unwrap();
            conn.execute_batch(crate::migrations::V2_SCHEMA).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            conn.execute(
                "INSERT INTO meta (key, value) VALUES ('installation_id', 'legacy-install')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO provisioning (singleton, pc_id, tenant_id, branch_id, pc_name, api_base_url,
                                           token_ciphertext, token_fingerprint, provisioned_at, last_validated_at)
                 VALUES (1, 'pc-1', 'tenant-1', 'branch-1', 'PC', 'http://127.0.0.1', X'00', 'fp', 't', 't')",
                [],
            )
            .unwrap();
        }
        let mut store = StateStore::open(&db).unwrap();
        assert_eq!(store.schema_version().unwrap(), 3);
        assert_eq!(store.installation_id(), "legacy-install");
        assert_eq!(store.provisioning().unwrap().unwrap().pc_name, "PC");
        assert!(store.workspace_cache().unwrap().is_none());
        assert!(!store.setup_completed().unwrap());
        store
            .update_workspace_cache(
                Some("neon"),
                Some("Neon Arcade"),
                None,
                None,
                "2026-12-21T00:00:00Z",
            )
            .unwrap();
        assert_eq!(
            store
                .workspace_cache()
                .unwrap()
                .unwrap()
                .tenant_name
                .as_deref(),
            Some("Neon Arcade")
        );
    }

    #[test]
    fn workspace_cache_update_preserves_existing_values_on_partial_update() {
        let dir = tempdir().unwrap();
        let mut store = StateStore::open_in_dir(dir.path()).unwrap();
        store
            .update_workspace_cache(
                Some("neon-arcade"),
                Some("Neon Arcade"),
                Some("Downtown"),
                Some("Station 04"),
                "2026-12-21T00:00:00Z",
            )
            .unwrap();
        store
            .update_workspace_cache(
                None,
                Some("Neon Arcade Renamed"),
                None,
                None,
                "2026-12-21T01:00:00Z",
            )
            .unwrap();
        let cached = store.workspace_cache().unwrap().unwrap();
        assert_eq!(cached.tenant_slug.as_deref(), Some("neon-arcade"));
        assert_eq!(cached.tenant_name.as_deref(), Some("Neon Arcade Renamed"));
        assert_eq!(cached.branch_name.as_deref(), Some("Downtown"));
        assert_eq!(cached.pc_name.as_deref(), Some("Station 04"));
        store.mark_setup_completed("2026-12-21T02:00:00Z").unwrap();
        assert!(store.setup_completed().unwrap());
        store.mark_setup_completed("2026-12-21T03:00:00Z").unwrap();
        assert!(store.setup_completed().unwrap());
    }

    #[test]
    fn apply_sync_preserves_locally_saved_paths_and_effective_view_filters() {
        let dir = tempdir().unwrap();
        let mut store = StateStore::open_in_dir(dir.path()).unwrap();
        let pc_id = "11111111-1111-4111-8111-111111111111";
        let g1 = "44444444-4444-4444-8444-000000000001";
        let g2 = "44444444-4444-4444-8444-000000000002";
        let g3 = "default-valorant";
        let server_game = |game_id: &str, name: &str, exe: Option<&str>| GameAssignmentInput {
            pc_id: pc_id.into(),
            game_id: game_id.into(),
            name: name.into(),
            artwork_url: None,
            description: None,
            enabled: true,
            exe_path: exe.map(ToString::to_string),
            launch_args: Some("--server-arg".into()),
            working_dir: Some("C:\\Server".into()),
            is_installed: true,
        };
        store
            .apply_sync(
                pc_id,
                "{}",
                Some("available"),
                None,
                "2026-12-21T00:00:00Z",
                &[
                    server_game(g1, "No Path", None),
                    server_game(g2, "Panel Path", Some("C:\\Panel\\g2.exe")),
                ],
                &[],
            )
            .unwrap();
        store
            .save_game_path(
                g1,
                "D:\\Local\\g1.exe",
                Some("D:\\Local"),
                Some("--custom"),
                "device",
                "2026-12-21T00:01:00Z",
            )
            .unwrap();
        store
            .save_game_path(
                g3,
                "/opt/games/valorant",
                None,
                None,
                "local",
                "2026-12-21T00:02:00Z",
            )
            .unwrap();
        store
            .upsert_local_game(&LocalGameInput {
                game_id: g3.into(),
                installation_id: "inst-default-valorant".into(),
                name: "Valorant".into(),
                artwork_url: None,
                description: Some("Tactical shooter".into()),
                enabled: true,
                updated_at: "2026-12-21T00:02:00Z".into(),
            })
            .unwrap();

        // Re-sync omits the local path: it must survive and win.
        store
            .apply_sync(
                pc_id,
                "{}",
                Some("available"),
                None,
                "2026-12-21T00:03:00Z",
                &[
                    server_game(g1, "No Path", None),
                    server_game(g2, "Panel Path", None),
                ],
                &[],
            )
            .unwrap();
        let assignments = store.game_assignments(pc_id).unwrap();
        let row1 = assignments.iter().find(|g| g.game_id == g1).unwrap();
        assert_eq!(row1.exe_path.as_deref(), Some("D:\\Local\\g1.exe"));
        assert_eq!(row1.launch_args.as_deref(), Some("--custom"));
        // Panel path disappears when server clears it and no local override exists.
        let row2 = assignments.iter().find(|g| g.game_id == g2).unwrap();
        assert_eq!(row2.exe_path, None);

        let effective = store.list_effective_games(pc_id).unwrap();
        assert_eq!(effective.len(), 3);
        let find = |id: &str| effective.iter().find(|g| g.game_id == id).unwrap();
        assert!(find(g1).path_added());
        assert_eq!(find(g1).path_source.as_deref(), Some("device"));
        assert!(!find(g2).path_added());
        assert_eq!(find(g3).path_source.as_deref(), Some("local"));
        assert_eq!(find(g3).exe_path.as_deref(), Some("/opt/games/valorant"));
        assert_eq!(find(g3).installation_id, "inst-default-valorant");
        let found = store.effective_game(pc_id, g1).unwrap().unwrap();
        assert_eq!(found.exe_path.as_deref(), Some("D:\\Local\\g1.exe"));
        assert!(store.effective_game(pc_id, "missing").unwrap().is_none());
    }

    #[test]
    fn apply_workspace_replaces_cache_and_effective_view_merges_panel_paths() {
        let dir = tempdir().unwrap();
        let mut store = StateStore::open_in_dir(dir.path()).unwrap();
        let pc_id = "11111111-1111-4111-8111-111111111111";
        let g1 = "44444444-4444-4444-8444-000000000001";
        let g2 = "44444444-4444-4444-8444-000000000002";
        let ws = |game_id: &str, exe: Option<&str>, source: Option<&str>| WorkspaceGameInput {
            game_id: game_id.into(),
            installation_id: format!("inst-{game_id}"),
            name: format!("WS {game_id}"),
            artwork_url: Some("https://cdn.example/art.png".into()),
            description: Some("desc".into()),
            enabled: true,
            exe_path: exe.map(ToString::to_string),
            working_dir: None,
            launch_args: Some("--ws".into()),
            path_source: source.map(ToString::to_string),
        };
        store
            .apply_workspace(
                &[
                    ws(g1, Some("/panel/g1.exe"), Some("panel")),
                    ws(g2, Some("/panel/g2.exe"), Some("panel")),
                ],
                "2026-12-21T00:00:00Z",
            )
            .unwrap();
        // Local save overrides the panel path for g2.
        store
            .save_game_path(
                g2,
                "/local/g2.exe",
                None,
                Some("--local"),
                "device",
                "2026-12-21T00:01:00Z",
            )
            .unwrap();
        let effective = store.list_effective_games(pc_id).unwrap();
        assert_eq!(effective.len(), 2);
        assert_eq!(
            effective
                .iter()
                .find(|g| g.game_id == g1)
                .unwrap()
                .exe_path
                .as_deref(),
            Some("/panel/g1.exe")
        );
        assert_eq!(
            effective
                .iter()
                .find(|g| g.game_id == g1)
                .unwrap()
                .path_source
                .as_deref(),
            Some("panel")
        );
        let g2row = effective.iter().find(|g| g.game_id == g2).unwrap();
        assert_eq!(g2row.exe_path.as_deref(), Some("/local/g2.exe"));
        assert_eq!(g2row.path_source.as_deref(), Some("device"));
        assert_eq!(g2row.launch_args.as_deref(), Some("--local"));

        // Replacing with an empty workspace clears cached panel games.
        store.apply_workspace(&[], "2026-12-21T00:02:00Z").unwrap();
        assert!(store.workspace_games().unwrap().is_empty());
        assert!(store.game_path(g2).unwrap().is_some());
        let err = store
            .save_game_path(g1, "/x", None, None, "bogus", "2026-12-21T00:03:00Z")
            .unwrap_err();
        assert!(matches!(err, StorageError::InvalidInput(_)));
        let err = store
            .apply_workspace(&[ws(g1, None, Some("bogus"))], "2026-12-21T00:03:00Z")
            .unwrap_err();
        assert!(matches!(err, StorageError::InvalidInput(_)));
    }
}
