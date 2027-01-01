#![forbid(unsafe_code)]

//! Owner-only SQLite persistence with automatic secret redaction for Termoth.
//!
//! Security boundaries enforced by construction:
//! - Database paths must be absolute (and on a local non-UNC disk on Windows).
//! - Unix parent directories are created/hardened to exact `0o700` and database
//!   plus SQLite WAL/SHM/journal sidecar files to exact `0o600` (disallowing
//!   group/other/exec and `0o7000` special mode bits, symlinks, and hardlinks);
//!   unsafe or un-hardenable paths are refused fail-closed.
//! - Windows state defaults to user-local `%LOCALAPPDATA%\termoth\state.db`
//!   (inheriting the current user's profile ACLs) and rejects symlinks and NTFS
//!   reparse points / directory junctions in pure safe Rust (`#![forbid(unsafe_code)]`).
//! - Connection safety enables `PRAGMA trusted_schema = OFF`,
//!   `PRAGMA foreign_keys = ON`, and `PRAGMA secure_delete = ON`. Steady-state
//!   opens at `CURRENT_SCHEMA_VERSION` avoid taking a write lock; migrations run
//!   inside `BEGIN IMMEDIATE` transactions only when upgrading, and databases
//!   with `PRAGMA user_version > CURRENT_SCHEMA_VERSION` are refused fail-closed
//!   without modifying the file.
//! - [`Store`] owns a [`termoth_redact::Redactor`] and unconditionally redacts
//!   pane titles/cwds, command text/cwds, notification sources/titles/bodies,
//!   approval metadata/commands/reasons, timeline events, and hook events
//!   (over raw, pre-cleaned, boundary-normalized, and control-collapsed forms
//!   for v2 control-plane writes) before writing to SQLite.

mod fs_security;
mod migrations;
mod models;
mod queries;
mod v2_queries;

use std::fmt;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use termoth_redact::Redactor;

pub use fs_security::{default_db_path, prepare_database_dir};
pub use migrations::CURRENT_SCHEMA_VERSION;
pub use models::{
    ApprovalOutcome, ApprovalRecord, ApprovalRiskLevel, CommandBlock, HookEventRecord,
    NewApprovalRecord, NewCommandBlock, NewHookEventRecord, NewNotification,
    NewTimelineEventRecord, Notification, NotificationSeverity, Pane, PaneStatus, Project,
    TimelineActor, TimelineDiffOrigin, TimelineEventRecord, Workspace,
};
pub use v2_queries::{
    ApprovalCommit, MAX_HOOK_EVENTS, MAX_PENDING_ASKS, MAX_STORED_HOOK_EVENTS,
    MAX_STORED_RESOLVED_APPROVALS, MAX_STORED_TIMELINE_EVENTS, MAX_TIMELINE_EVENTS,
};

/// Errors returned while opening, migrating, hardening, or querying [`Store`].
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("filesystem I/O error at `{}`: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("secret redactor initialization failed: {0}")]
    Redact(#[from] termoth_redact::RedactError),
    #[error("database schema version {found} is newer than supported version {supported}")]
    NewerSchemaVersion { found: i32, supported: i32 },
    #[error("invalid database schema version: {found}")]
    InvalidSchemaVersion { found: i32 },
    #[error("database journal mode `{actual}` does not match required WAL mode")]
    UnsupportedJournalMode { actual: String },
    #[error(
        "insecure filesystem permissions {mode:#05o} on `{}` (expected owner-only {expected:#05o})",
        .path.display()
    )]
    InsecurePermissions {
        path: PathBuf,
        mode: u32,
        expected: u32,
    },
    #[error("unsafe store path `{}`: {reason}", .path.display())]
    UnsafePath { path: PathBuf, reason: &'static str },
    #[error("could not determine user state or home directory")]
    MissingHomeDirectory,
    #[error("invalid argument: {0}")]
    InvalidArgument(&'static str),
    #[error("invalid persisted data in {table}.{column}: {detail}")]
    InvalidRowData {
        table: &'static str,
        column: &'static str,
        detail: String,
    },
}

/// Persistent SQLite state store enforcing owner-only storage and automatic redaction.
pub struct Store {
    conn: Connection,
    redactor: Redactor,
    path: Option<PathBuf>,
    max_stored_timeline_events: usize,
    max_stored_hook_events: usize,
    max_stored_resolved_approvals: usize,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .field("redactor", &self.redactor)
            .field(
                "max_stored_timeline_events",
                &self.max_stored_timeline_events,
            )
            .field("max_stored_hook_events", &self.max_stored_hook_events)
            .field(
                "max_stored_resolved_approvals",
                &self.max_stored_resolved_approvals,
            )
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (or initializes) a persistent SQLite store at `path` with the default [`Redactor`].
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let redactor = Redactor::new()?;
        Self::open_with_redactor(path, redactor)
    }

    /// Opens (or initializes) a persistent SQLite store at `path` with a caller-supplied [`Redactor`].
    pub fn open_with_redactor(path: &Path, redactor: Redactor) -> Result<Self, StoreError> {
        fs_security::prepare_storage_path(path)?;

        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut conn = match Connection::open_with_flags(path, flags) {
            Ok(conn) => conn,
            Err(err) => {
                let _ = fs_security::harden_database_files(path);
                return Err(err.into());
            }
        };
        let migrate_result = migrations::configure_and_migrate(&mut conn, true);
        let harden_result = fs_security::harden_database_files(path);
        migrate_result?;
        harden_result?;

        Ok(Self {
            conn,
            redactor,
            path: Some(path.to_path_buf()),
            max_stored_timeline_events: MAX_STORED_TIMELINE_EVENTS,
            max_stored_hook_events: MAX_STORED_HOOK_EVENTS,
            max_stored_resolved_approvals: MAX_STORED_RESOLVED_APPROVALS,
        })
    }

    /// Opens an ephemeral in-memory SQLite store with the default [`Redactor`].
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let redactor = Redactor::new()?;
        Self::open_in_memory_with_redactor(redactor)
    }

    /// Opens an ephemeral in-memory SQLite store with a caller-supplied [`Redactor`].
    pub fn open_in_memory_with_redactor(redactor: Redactor) -> Result<Self, StoreError> {
        let mut conn = Connection::open_in_memory()?;
        migrations::configure_and_migrate(&mut conn, false)?;
        Ok(Self {
            conn,
            redactor,
            path: None,
            max_stored_timeline_events: MAX_STORED_TIMELINE_EVENTS,
            max_stored_hook_events: MAX_STORED_HOOK_EVENTS,
            max_stored_resolved_approvals: MAX_STORED_RESOLVED_APPROVALS,
        })
    }

    /// Configures automatic bounded retention caps for `timeline_events` and `hook_events`. The
    /// hook cap applies separately to approval events and to external events.
    ///
    /// Both limits must be at least `1`.
    pub fn with_retention_limits(
        mut self,
        max_timeline_events: usize,
        max_hook_events: usize,
    ) -> Result<Self, StoreError> {
        if max_timeline_events == 0 {
            return Err(StoreError::InvalidArgument(
                "max_timeline_events retention limit must be at least 1",
            ));
        }
        if max_hook_events == 0 {
            return Err(StoreError::InvalidArgument(
                "max_hook_events retention limit must be at least 1",
            ));
        }
        self.max_stored_timeline_events = max_timeline_events;
        self.max_stored_hook_events = max_hook_events;
        Ok(self)
    }

    /// Returns the filesystem path of this store, or `None` when opened in memory.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns the store's compiled secret [`Redactor`].
    pub fn redactor(&self) -> &Redactor {
        &self.redactor
    }

    /// Queries the current SQLite `PRAGMA user_version` of the open database.
    pub fn schema_version(&self) -> Result<i32, StoreError> {
        migrations::read_user_version(&self.conn)
    }
}
