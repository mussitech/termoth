use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, TransactionBehavior};

use crate::StoreError;

/// Current SQLite schema version managed via `PRAGMA user_version`.
///
/// Step 3 removes the text earlier versions stored. It is not applied here: it can fail without
/// making the store unusable, so the daemon runs it with [`crate::Store::clear_stored_text`].
pub const CURRENT_SCHEMA_VERSION: i32 = 3;

/// Version of a database that has every table.
const TABLES_VERSION: i32 = 2;

pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

const MIGRATION_V1_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    root_path TEXT NOT NULL,
    default_shell TEXT,
    sort_order INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS workspaces (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    layout_json TEXT NOT NULL,
    active_pane_id TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS panes (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    cwd TEXT NOT NULL,
    shell TEXT NOT NULL,
    status TEXT NOT NULL,
    exit_code INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    closed_at_ms INTEGER
) STRICT;

CREATE TABLE IF NOT EXISTS command_blocks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    pane_id TEXT NOT NULL REFERENCES panes(id) ON DELETE CASCADE,
    command_redacted TEXT NOT NULL,
    cwd TEXT NOT NULL,
    exit_code INTEGER,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER
) STRICT;

CREATE TABLE IF NOT EXISTS notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    pane_id TEXT,
    source TEXT NOT NULL,
    severity TEXT NOT NULL,
    title_redacted TEXT NOT NULL,
    body_redacted TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    read_at_ms INTEGER,
    resolved_at_ms INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS idx_workspaces_project_id
    ON workspaces (project_id);

CREATE INDEX IF NOT EXISTS idx_panes_workspace_id
    ON panes (workspace_id);

CREATE INDEX IF NOT EXISTS idx_command_blocks_pane_started
    ON command_blocks (pane_id, started_at_ms DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_notifications_created
    ON notifications (created_at_ms DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_notifications_pane_id
    ON notifications (pane_id);
"#;

const MIGRATION_V2_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS approvals (
    approval_id INTEGER PRIMARY KEY,
    pane_id INTEGER,
    agent_kind TEXT NOT NULL,
    hook_event TEXT NOT NULL,
    summary TEXT NOT NULL,
    redacted_command TEXT NOT NULL,
    payload_sha256 BLOB NOT NULL CHECK(length(payload_sha256) = 32),
    risk_level TEXT NOT NULL,
    reason TEXT NOT NULL,
    outcome TEXT,
    resolution_reason TEXT,
    created_at_ms INTEGER NOT NULL,
    deadline_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER,
    CHECK((outcome IS NULL) = (resolved_at_ms IS NULL)),
    CHECK(deadline_ms >= created_at_ms)
) STRICT;

CREATE TABLE IF NOT EXISTS approval_watermark (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    max_seen_id INTEGER NOT NULL DEFAULT 0 CHECK (max_seen_id >= 0)
) STRICT;

INSERT OR IGNORE INTO approval_watermark (id, max_seen_id) VALUES (1, 0);

CREATE INDEX IF NOT EXISTS idx_approvals_outcome_created
    ON approvals (outcome, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_approvals_pane_created
    ON approvals (pane_id, created_at_ms);

CREATE TABLE IF NOT EXISTS timeline_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    pane_id INTEGER,
    actor TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    diff_origin TEXT,
    diff_path TEXT,
    diff_additions INTEGER NOT NULL DEFAULT 0,
    diff_deletions INTEGER NOT NULL DEFAULT 0,
    timestamp_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_timeline_events_pane_ts_seq
    ON timeline_events (pane_id, timestamp_ms DESC, seq DESC);

CREATE INDEX IF NOT EXISTS idx_timeline_events_ts_seq
    ON timeline_events (timestamp_ms DESC, seq DESC);

CREATE TABLE IF NOT EXISTS hook_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    pane_id INTEGER,
    agent_kind TEXT NOT NULL,
    hook_name TEXT NOT NULL,
    detail TEXT NOT NULL,
    exit_code INTEGER,
    duration_ms INTEGER,
    outcome TEXT,
    timestamp_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_hook_events_ts_seq
    ON hook_events (timestamp_ms DESC, seq DESC);
"#;

/// Who decided each approval event. A table of its own, created whatever the schema version:
/// an older daemon ignores it, and its rows go with their event.
const DECIDERS_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS approval_deciders (
    seq INTEGER PRIMARY KEY REFERENCES hook_events(seq) ON DELETE CASCADE,
    decider TEXT NOT NULL,
    pane_id INTEGER
) STRICT;
"#;

/// Configures connection PRAGMAs and applies transactional migrations.
///
/// Checks `PRAGMA user_version` read-only before changing `journal_mode` so a
/// database written by a newer Termoth release is rejected fail-closed without
/// mutating even a single header byte. When the database already has every table, returns
/// immediately without taking a `BEGIN IMMEDIATE` write lock.
pub(crate) fn configure_and_migrate(
    conn: &mut Connection,
    file_backed: bool,
) -> Result<(), StoreError> {
    // A tampered file's triggers and views must not run: they could copy stored text elsewhere
    // or stall the start. The schema uses neither, and foreign key actions still run.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "trusted_schema", "OFF")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;

    let precheck_version = read_user_version(conn)?;
    validate_supported_version(precheck_version)?;

    conn.pragma_update(None, "secure_delete", "ON")?;

    if file_backed {
        let current_mode: String = conn.pragma_query_one(None, "journal_mode")?;
        if !current_mode.eq_ignore_ascii_case("wal") {
            let journal_mode: String =
                conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
            if !journal_mode.eq_ignore_ascii_case("wal") {
                return Err(StoreError::UnsupportedJournalMode {
                    actual: journal_mode,
                });
            }
        }
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;

    if precheck_version >= TABLES_VERSION {
        conn.execute_batch(DECIDERS_SQL)?;
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version = read_user_version(&tx)?;
    validate_supported_version(version)?;

    if version < TABLES_VERSION {
        // Asked before the tables are created. A version of 0 alone does not make a file new.
        let new_database: bool = tx.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema)",
            [],
            |row| row.get(0),
        )?;
        if version < 1 {
            tx.execute_batch(MIGRATION_V1_SQL)?;
        }
        if version < 2 {
            tx.execute_batch(MIGRATION_V2_SQL)?;
        }
        // A new database never held old text, so it has nothing left to do.
        let reached = if new_database {
            CURRENT_SCHEMA_VERSION
        } else {
            TABLES_VERSION
        };
        tx.pragma_update(None, "user_version", reached)?;
    }
    tx.execute_batch(DECIDERS_SQL)?;
    tx.commit()?;

    Ok(())
}

pub(crate) fn read_user_version(conn: &Connection) -> Result<i32, StoreError> {
    Ok(conn.pragma_query_one(None, "user_version")?)
}

fn validate_supported_version(found: i32) -> Result<(), StoreError> {
    if found < 0 {
        return Err(StoreError::InvalidSchemaVersion { found });
    }
    if found > CURRENT_SCHEMA_VERSION {
        return Err(StoreError::NewerSchemaVersion {
            found,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    Ok(())
}
