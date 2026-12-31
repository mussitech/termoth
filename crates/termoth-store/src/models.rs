use std::fmt;

use serde::{Deserialize, Serialize};

use crate::StoreError;

/// Semantic lifecycle/attention state persisted for a terminal pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneStatus {
    Working,
    NeedsYou,
    Idle,
    Stuck,
    Exited,
}

impl PaneStatus {
    /// Returns the canonical lowercase snake_case value stored in SQLite.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsYou => "needs_you",
            Self::Idle => "idle",
            Self::Stuck => "stuck",
            Self::Exited => "exited",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Result<Self, StoreError> {
        match value {
            "working" => Ok(Self::Working),
            "needs_you" => Ok(Self::NeedsYou),
            "idle" => Ok(Self::Idle),
            "stuck" => Ok(Self::Stuck),
            "exited" => Ok(Self::Exited),
            other => Err(StoreError::InvalidRowData {
                table: "panes",
                column: "status",
                detail: format!("unrecognized pane status `{other}`"),
            }),
        }
    }
}

/// Severity level persisted for a stored notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationSeverity {
    Info,
    Success,
    Warning,
    Critical,
}

impl NotificationSeverity {
    /// Returns the canonical lowercase snake_case value stored in SQLite.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Result<Self, StoreError> {
        match value {
            "info" => Ok(Self::Info),
            "success" => Ok(Self::Success),
            "warning" => Ok(Self::Warning),
            "critical" => Ok(Self::Critical),
            other => Err(StoreError::InvalidRowData {
                table: "notifications",
                column: "severity",
                detail: format!("unrecognized notification severity `{other}`"),
            }),
        }
    }
}

/// Persisted top-level project record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub root_path: String,
    pub default_shell: Option<String>,
    pub sort_order: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Persisted workspace belonging to a [`Project`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub layout_json: String,
    pub active_pane_id: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Persisted terminal pane record belonging to a [`Workspace`].
///
/// [`crate::Store::upsert_pane`] unconditionally passes `title` and `cwd`
/// through `termoth-redact` before writing to SQLite. Raw `title` and `cwd`
/// values are omitted from [`fmt::Debug`] output (only byte lengths are logged)
/// so callers logging an unredacted [`Pane`] before persistence cannot leak secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    pub id: String,
    pub workspace_id: String,
    pub title: String,
    pub cwd: String,
    pub shell: String,
    pub status: PaneStatus,
    pub exit_code: Option<i32>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub closed_at_ms: Option<i64>,
}

impl fmt::Debug for Pane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pane")
            .field("id", &self.id)
            .field("workspace_id", &self.workspace_id)
            .field("title_len", &self.title.len())
            .field("cwd_len", &self.cwd.len())
            .field("shell", &self.shell)
            .field("status", &self.status)
            .field("exit_code", &self.exit_code)
            .field("created_at_ms", &self.created_at_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .field("closed_at_ms", &self.closed_at_ms)
            .finish()
    }
}

/// Unredacted input for recording a new command block metadata entry.
///
/// [`crate::Store::insert_command_block`] unconditionally passes `command` and
/// `cwd` through `termoth-redact` before writing to SQLite. Raw command text and
/// `cwd` are also omitted from [`fmt::Debug`] output so structured logs never leak secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct NewCommandBlock {
    pub pane_id: String,
    pub command: String,
    pub cwd: String,
    pub exit_code: Option<i32>,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
}

impl fmt::Debug for NewCommandBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewCommandBlock")
            .field("pane_id", &self.pane_id)
            .field("command_len", &self.command.len())
            .field("cwd_len", &self.cwd.len())
            .field("exit_code", &self.exit_code)
            .field("started_at_ms", &self.started_at_ms)
            .field("finished_at_ms", &self.finished_at_ms)
            .finish()
    }
}

/// Persisted command block metadata record (index only; never stores raw stdout blobs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandBlock {
    pub id: i64,
    pub pane_id: String,
    pub command_redacted: String,
    pub cwd: String,
    pub exit_code: Option<i32>,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
}

/// Unredacted input for recording a new notification.
///
/// [`crate::Store::insert_notification`] unconditionally passes `source`, `title`,
/// and `body` through `termoth-redact` before writing to SQLite. Raw text is also
/// omitted from [`fmt::Debug`] output so structured logs never leak secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct NewNotification {
    pub pane_id: Option<String>,
    pub source: String,
    pub severity: NotificationSeverity,
    pub title: String,
    pub body: String,
    pub created_at_ms: i64,
}

impl fmt::Debug for NewNotification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewNotification")
            .field("pane_id", &self.pane_id)
            .field("source_len", &self.source.len())
            .field("severity", &self.severity)
            .field("title_len", &self.title.len())
            .field("body_len", &self.body.len())
            .field("created_at_ms", &self.created_at_ms)
            .finish()
    }
}

/// Persisted notification record with redacted title and body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub id: i64,
    pub pane_id: Option<String>,
    pub source: String,
    pub severity: NotificationSeverity,
    pub title_redacted: String,
    pub body_redacted: String,
    pub created_at_ms: i64,
    pub read_at_ms: Option<i64>,
    pub resolved_at_ms: Option<i64>,
}
