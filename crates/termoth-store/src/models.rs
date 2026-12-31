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
                detail: format!("unrecognized enum value ({} bytes)", other.len()),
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
                detail: format!("unrecognized enum value ({} bytes)", other.len()),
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

/// Risk severity persisted for an interactive approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRiskLevel {
    Normal,
    Elevated,
    Critical,
}

impl ApprovalRiskLevel {
    /// Returns the canonical lowercase snake_case value stored in SQLite.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Elevated => "elevated",
            Self::Critical => "critical",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Result<Self, StoreError> {
        match value {
            "normal" => Ok(Self::Normal),
            "elevated" => Ok(Self::Elevated),
            "critical" => Ok(Self::Critical),
            other => Err(StoreError::InvalidRowData {
                table: "approvals",
                column: "risk_level",
                detail: format!("unrecognized enum value ({} bytes)", other.len()),
            }),
        }
    }
}

/// Terminal resolution outcome persisted for an interactive approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    Approved,
    Denied,
    Superseded,
    TimedOut,
}

impl ApprovalOutcome {
    /// Returns the canonical lowercase snake_case value stored in SQLite.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Superseded => "superseded",
            Self::TimedOut => "timed_out",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Result<Self, StoreError> {
        match value {
            "approved" => Ok(Self::Approved),
            "denied" => Ok(Self::Denied),
            "superseded" => Ok(Self::Superseded),
            "timed_out" => Ok(Self::TimedOut),
            other => Err(StoreError::InvalidRowData {
                table: "approvals",
                column: "outcome",
                detail: format!("unrecognized enum value ({} bytes)", other.len()),
            }),
        }
    }
}

/// Actor identity attributed to a persisted timeline activity event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineActor {
    User,
    Claude,
    Codex,
    Agy,
    Subagent,
    Hook,
    System,
}

impl TimelineActor {
    /// Returns the canonical lowercase snake_case value stored in SQLite.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Subagent => "subagent",
            Self::Hook => "hook",
            Self::System => "system",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Result<Self, StoreError> {
        match value {
            "user" => Ok(Self::User),
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "agy" => Ok(Self::Agy),
            "subagent" => Ok(Self::Subagent),
            "hook" => Ok(Self::Hook),
            "system" => Ok(Self::System),
            other => Err(StoreError::InvalidRowData {
                table: "timeline_events",
                column: "actor",
                detail: format!("unrecognized enum value ({} bytes)", other.len()),
            }),
        }
    }
}

/// Provenance of a code diff attributed to a persisted timeline event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineDiffOrigin {
    ToolExact,
    WorktreeDelta,
}

impl TimelineDiffOrigin {
    /// Returns the canonical lowercase snake_case value stored in SQLite.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolExact => "tool_exact",
            Self::WorktreeDelta => "worktree_delta",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Result<Self, StoreError> {
        match value {
            "tool_exact" => Ok(Self::ToolExact),
            "worktree_delta" => Ok(Self::WorktreeDelta),
            other => Err(StoreError::InvalidRowData {
                table: "timeline_events",
                column: "diff_origin",
                detail: format!("unrecognized enum value ({} bytes)", other.len()),
            }),
        }
    }
}

/// Unredacted input for persisting a pending compare-and-swap approval request.
///
/// [`crate::Store::record_approval`] unconditionally redacts all free-form text
/// fields (over raw, pre-cleaned, boundary-normalized, and control-collapsed forms)
/// before UTF-8 truncation and SQLite binding. Free-form text and `payload_sha256`
/// bytes are omitted from [`fmt::Debug`] output so structured logs never leak
/// secrets or digests.
#[derive(Clone, PartialEq, Eq)]
pub struct NewApprovalRecord {
    pub approval_id: u64,
    pub pane_id: Option<u64>,
    pub agent_kind: String,
    pub hook_event: String,
    pub summary: String,
    pub redacted_command: String,
    pub payload_sha256: [u8; 32],
    pub risk_level: ApprovalRiskLevel,
    pub reason: String,
    pub created_at_ms: u64,
    pub deadline_ms: u64,
}

impl fmt::Debug for NewApprovalRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewApprovalRecord")
            .field("approval_id", &self.approval_id)
            .field("pane_id", &self.pane_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_event_len", &self.hook_event.len())
            .field("summary_len", &self.summary.len())
            .field("redacted_command_len", &self.redacted_command.len())
            .field("payload_sha256_len", &self.payload_sha256.len())
            .field("risk_level", &self.risk_level)
            .field("reason_len", &self.reason.len())
            .field("created_at_ms", &self.created_at_ms)
            .field("deadline_ms", &self.deadline_ms)
            .finish()
    }
}

/// Persisted compare-and-swap approval record with redacted text fields.
///
/// Free-form text fields and `payload_sha256` bytes are omitted from [`fmt::Debug`]
/// output so structured logs never leak prompt text, commands, or digests.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub approval_id: u64,
    pub pane_id: Option<u64>,
    pub agent_kind: String,
    pub hook_event: String,
    pub summary: String,
    pub redacted_command: String,
    pub payload_sha256: [u8; 32],
    pub risk_level: ApprovalRiskLevel,
    pub reason: String,
    pub outcome: Option<ApprovalOutcome>,
    pub resolution_reason: Option<String>,
    pub created_at_ms: u64,
    pub deadline_ms: u64,
    pub resolved_at_ms: Option<u64>,
}

impl fmt::Debug for ApprovalRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalRecord")
            .field("approval_id", &self.approval_id)
            .field("pane_id", &self.pane_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_event_len", &self.hook_event.len())
            .field("summary_len", &self.summary.len())
            .field("redacted_command_len", &self.redacted_command.len())
            .field("payload_sha256_len", &self.payload_sha256.len())
            .field("risk_level", &self.risk_level)
            .field("reason_len", &self.reason.len())
            .field("outcome", &self.outcome)
            .field(
                "resolution_reason_len",
                &self.resolution_reason.as_ref().map(String::len),
            )
            .field("created_at_ms", &self.created_at_ms)
            .field("deadline_ms", &self.deadline_ms)
            .field("resolved_at_ms", &self.resolved_at_ms)
            .finish()
    }
}

/// Unredacted input for persisting a deduplicated timeline activity event.
///
/// [`crate::Store::insert_timeline_event`] unconditionally redacts all free-form
/// text fields before UTF-8 truncation and SQLite binding. Free-form strings are
/// omitted from [`fmt::Debug`] output so structured logs never leak secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct NewTimelineEventRecord {
    pub event_id: String,
    pub pane_id: Option<u64>,
    pub actor: TimelineActor,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub diff_origin: Option<TimelineDiffOrigin>,
    pub diff_path: Option<String>,
    pub diff_additions: u32,
    pub diff_deletions: u32,
    pub timestamp_ms: u64,
}

impl fmt::Debug for NewTimelineEventRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewTimelineEventRecord")
            .field("event_id_len", &self.event_id.len())
            .field("pane_id", &self.pane_id)
            .field("actor", &self.actor)
            .field("kind_len", &self.kind.len())
            .field("title_len", &self.title.len())
            .field("body_len", &self.body.len())
            .field("diff_origin", &self.diff_origin)
            .field("diff_path_len", &self.diff_path.as_ref().map(String::len))
            .field("diff_additions", &self.diff_additions)
            .field("diff_deletions", &self.diff_deletions)
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}

/// Persisted timeline activity event with redacted text fields.
///
/// Free-form strings are omitted from [`fmt::Debug`] output so structured logs
/// never expose timeline excerpts or file paths.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineEventRecord {
    pub seq: i64,
    pub event_id: String,
    pub pane_id: Option<u64>,
    pub actor: TimelineActor,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub diff_origin: Option<TimelineDiffOrigin>,
    pub diff_path: Option<String>,
    pub diff_additions: u32,
    pub diff_deletions: u32,
    pub timestamp_ms: u64,
}

impl fmt::Debug for TimelineEventRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimelineEventRecord")
            .field("seq", &self.seq)
            .field("event_id_len", &self.event_id.len())
            .field("pane_id", &self.pane_id)
            .field("actor", &self.actor)
            .field("kind_len", &self.kind.len())
            .field("title_len", &self.title.len())
            .field("body_len", &self.body.len())
            .field("diff_origin", &self.diff_origin)
            .field("diff_path_len", &self.diff_path.as_ref().map(String::len))
            .field("diff_additions", &self.diff_additions)
            .field("diff_deletions", &self.diff_deletions)
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}

/// Unredacted input for persisting an external or shell hook execution event.
///
/// [`crate::Store::record_hook_event`] unconditionally redacts all free-form
/// text fields before UTF-8 truncation and SQLite binding. Free-form strings are
/// omitted from [`fmt::Debug`] output so structured logs never leak secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct NewHookEventRecord {
    pub pane_id: Option<u64>,
    pub agent_kind: String,
    pub hook_name: String,
    pub detail: String,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub outcome: Option<String>,
    pub timestamp_ms: u64,
}

impl fmt::Debug for NewHookEventRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewHookEventRecord")
            .field("pane_id", &self.pane_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_name_len", &self.hook_name.len())
            .field("detail_len", &self.detail.len())
            .field("exit_code", &self.exit_code)
            .field("duration_ms", &self.duration_ms)
            .field("outcome_len", &self.outcome.as_ref().map(String::len))
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}

/// Persisted external or shell hook execution event with redacted text fields.
///
/// Free-form strings are omitted from [`fmt::Debug`] output so structured logs
/// never expose hook names, details, or outcomes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEventRecord {
    pub seq: i64,
    pub pane_id: Option<u64>,
    pub agent_kind: String,
    pub hook_name: String,
    pub detail: String,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub outcome: Option<String>,
    pub timestamp_ms: u64,
}

impl fmt::Debug for HookEventRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookEventRecord")
            .field("seq", &self.seq)
            .field("pane_id", &self.pane_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_name_len", &self.hook_name.len())
            .field("detail_len", &self.detail.len())
            .field("exit_code", &self.exit_code)
            .field("duration_ms", &self.duration_ms)
            .field("outcome_len", &self.outcome.as_ref().map(String::len))
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}
