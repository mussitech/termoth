//! Everything [`crate::Store`] may write. This module is the one place that decides what reaches
//! disk.
//!
//! No write type has a `String` field. Text is a literal of this program (`&'static str`), a
//! value from a closed set, or [`NOT_KEPT`], so a command, path, title or reason sent by an
//! agent or a shell cannot be stored. Parsers here take that text and return only closed values.

use std::fmt;

use crate::{
    ApprovalOutcome, ApprovalRiskLevel, NotificationSeverity, PaneStatus, TimelineActor,
    TimelineDiffOrigin,
};

/// Stored where a column would otherwise hold text from an agent or a shell.
pub const NOT_KEPT: &str = "command not kept";

/// Identifier of a project, workspace or pane row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowId {
    Fixed(&'static str),
    Pane(u64),
}

impl fmt::Display for RowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fixed(id) => f.write_str(id),
            Self::Pane(id) => write!(f, "pane-{id}"),
        }
    }
}

/// Agent behind an approval or hook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentTag {
    Claude,
    Codex,
    Agy,
    Generic,
    Other,
}

impl AgentTag {
    const KNOWN: [Self; 4] = [Self::Claude, Self::Codex, Self::Agy, Self::Generic];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Generic => "generic",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        Self::KNOWN
            .into_iter()
            .find(|tag| tag.as_str().eq_ignore_ascii_case(raw))
            .unwrap_or(Self::Other)
    }
}

/// Lifecycle point of an agent hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookPoint {
    PermissionRequest,
    PreToolUse,
    PostToolUse,
    Stop,
    Notification,
    Other,
}

impl HookPoint {
    const KNOWN: [Self; 5] = [
        Self::PermissionRequest,
        Self::PreToolUse,
        Self::PostToolUse,
        Self::Stop,
        Self::Notification,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PermissionRequest => "PermissionRequest",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::Stop => "Stop",
            Self::Notification => "Notification",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        Self::KNOWN
            .into_iter()
            .find(|point| point.as_str().eq_ignore_ascii_case(raw))
            .unwrap_or(Self::Other)
    }
}

/// Who decided an approval: a closed value, and the pane for an agent's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decider {
    Person,
    ReadOnlyCommand,
    FullAutomation,
    AgentInPane(u64),
    CommandLine,
    UnknownCaller,
}

impl Decider {
    pub(crate) const fn columns(self) -> (&'static str, Option<u64>) {
        match self {
            Self::Person => ("person", None),
            Self::ReadOnlyCommand => ("read_only", None),
            Self::FullAutomation => ("full_automation", None),
            Self::AgentInPane(pane) => ("pane", Some(pane)),
            Self::CommandLine => ("command_line", None),
            Self::UnknownCaller => ("unknown", None),
        }
    }

    /// `None` for text this program did not write.
    pub(crate) fn from_columns(decider: &str, pane: Option<u64>) -> Option<Self> {
        match (decider, pane) {
            ("person", _) => Some(Self::Person),
            ("read_only", _) => Some(Self::ReadOnlyCommand),
            ("full_automation", _) => Some(Self::FullAutomation),
            ("pane", Some(pane)) => Some(Self::AgentInPane(pane)),
            ("command_line", _) => Some(Self::CommandLine),
            ("unknown", _) => Some(Self::UnknownCaller),
            _ => None,
        }
    }
}

const KNOWN_TOOLS: &[&str] = &[
    "Agent",
    "AskUserQuestion",
    "Bash",
    "Edit",
    "ExitPlanMode",
    "Glob",
    "Grep",
    "LS",
    "MultiEdit",
    "NotebookEdit",
    "PowerShell",
    "Read",
    "Skill",
    "Task",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
    "Write",
    "apply_patch",
    "exec_command",
    "multi_replace_file_content",
    "read_file",
    "replace",
    "replace_file_content",
    "run_command",
    "run_shell_command",
    "shell",
    "view_file",
    "write_file",
    "write_to_file",
];

/// `summary` without the notices Termoth's hook leads it with. The hook escapes these openers in
/// agent text.
fn after_notices(mut summary: &str) -> &str {
    while ["[conflicting: ", "[in: ", "[not shown: "]
        .iter()
        .any(|opener| summary.starts_with(opener))
    {
        let mut depth = 0usize;
        let end = summary.char_indices().find_map(|(index, ch)| {
            match ch {
                '[' => depth += 1,
                ']' => depth = depth.saturating_sub(1),
                _ => {}
            }
            (depth == 0).then_some(index + 1)
        });
        let Some(rest) = end.and_then(|end| summary.get(end..)) else {
            break;
        };
        summary = rest.trim_start();
    }
    summary
}

/// Tool name from a known set; every other name is `other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToolName(&'static str);

impl ToolName {
    pub const OTHER: Self = Self("other");

    pub const fn as_str(self) -> &'static str {
        self.0
    }

    /// The known tool a hook summary starts with, after Termoth's notices: `Tool: ..`, `Tool path`
    /// or `PreToolUse Tool`.
    pub fn known_in_summary(summary: &str) -> Option<Self> {
        let mut words = after_notices(summary).split_whitespace();
        let mut word = words.next()?;
        if HookPoint::parse(word) != HookPoint::Other {
            word = words.next()?;
        }
        let word = word.trim_end_matches(':');
        KNOWN_TOOLS
            .iter()
            .find(|known| **known == word)
            .map(|known| Self(known))
    }

    /// [`ToolName::known_in_summary`], with [`ToolName::OTHER`] for anything unknown.
    pub fn from_summary(summary: &str) -> Self {
        Self::known_in_summary(summary).unwrap_or(Self::OTHER)
    }

    /// The stored form of a summary about this tool.
    pub(crate) fn kept_summary(self) -> String {
        format!("{}: {NOT_KEPT}", self.0)
    }
}

/// Where a hook event came from; the stored `agent_kind` and `hook_name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookSource {
    Agent(AgentTag, HookPoint),
    Osc9,
    Osc777,
    Bell,
    Unnamed,
}

impl HookSource {
    pub fn parse(hook_name: &str) -> Self {
        match hook_name {
            "osc9" => Self::Osc9,
            "osc777" => Self::Osc777,
            "bell" => Self::Bell,
            _ => match hook_name.split_once(':') {
                Some((agent, point)) => {
                    Self::Agent(AgentTag::parse(agent), HookPoint::parse(point))
                }
                None => Self::Unnamed,
            },
        }
    }

    /// Whether the event reports a tool call, the only case where its text starts with a tool name.
    #[must_use]
    pub const fn is_tool_hook(self) -> bool {
        matches!(
            self,
            Self::Agent(
                _,
                HookPoint::PermissionRequest | HookPoint::PreToolUse | HookPoint::PostToolUse
            )
        )
    }

    pub(crate) const fn agent_kind(self) -> &'static str {
        match self {
            Self::Agent(agent, _) => agent.as_str(),
            Self::Osc9 | Self::Osc777 | Self::Bell | Self::Unnamed => "hook",
        }
    }
}

impl fmt::Display for HookSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Agent(agent, point) => write!(f, "{}:{}", agent.as_str(), point.as_str()),
            Self::Osc9 => f.write_str("osc9"),
            Self::Osc777 => f.write_str("osc777"),
            Self::Bell => f.write_str("bell"),
            Self::Unnamed => f.write_str("hook"),
        }
    }
}

/// Category of a timeline event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimelineKind {
    Message,
    ToolCall,
    ToolResult,
    Diff,
    Approval,
    Hook,
    StatusChange,
    Error,
}

impl TimelineKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::ToolCall => "tool_call",
            Self::ToolResult => "tool_result",
            Self::Diff => "diff",
            Self::Approval => "approval",
            Self::Hook => "hook",
            Self::StatusChange => "status_change",
            Self::Error => "error",
        }
    }
}

/// Stored title of a timeline event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimelineLabel {
    Tool(ToolName),
    Hook(HookSource),
}

impl fmt::Display for TimelineLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tool(tool) => f.write_str(tool.as_str()),
            Self::Hook(source) => source.fmt(f),
        }
    }
}

/// Stored body of a timeline event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimelineBody {
    NotKept,
    Resolved(ApprovalOutcome),
    NotDelivered,
}

impl fmt::Display for TimelineBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotKept => f.write_str(NOT_KEPT),
            Self::Resolved(outcome) => write!(f, "{}: {NOT_KEPT}", outcome.as_str()),
            Self::NotDelivered => write!(f, "not_delivered: {NOT_KEPT}"),
        }
    }
}

/// Which daemon path produced a timeline event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventPrefix {
    ApprovalRequest,
    ApprovalResolution,
    Hook,
}

/// Deduplication key of a timeline event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimelineEventId {
    pub prefix: EventPrefix,
    pub timestamp_ms: u64,
    pub seq: u64,
}

impl fmt::Display for TimelineEventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = match self.prefix {
            EventPrefix::ApprovalRequest => "approval-req",
            EventPrefix::ApprovalResolution => "approval-res",
            EventPrefix::Hook => "hook",
        };
        write!(f, "{prefix}-{}-{}", self.timestamp_ms, self.seq)
    }
}

/// Terminal escape sequence that raised a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NotificationSource {
    Osc9,
    Osc777,
}

impl NotificationSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Osc9 => "osc9",
            Self::Osc777 => "osc777",
        }
    }
}

/// Project row to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewProject {
    pub id: RowId,
    pub name: &'static str,
    pub root_path: &'static str,
    pub default_shell: Option<&'static str>,
    pub sort_order: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Workspace row to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewWorkspace {
    pub id: RowId,
    pub project_id: RowId,
    pub name: &'static str,
    pub layout_json: &'static str,
    pub active_pane_id: Option<RowId>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Pane row to write. Title, working directory and shell are not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewPane {
    pub id: RowId,
    pub workspace_id: RowId,
    pub status: PaneStatus,
    pub exit_code: Option<i32>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub closed_at_ms: Option<i64>,
}

/// Command block to write: when a command ran and how it ended, never what it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewCommandBlock {
    pub pane_id: RowId,
    pub exit_code: Option<i32>,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
}

/// Notification to write. Its title and body are not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewNotification {
    pub pane_id: Option<RowId>,
    pub source: NotificationSource,
    pub severity: NotificationSeverity,
    pub created_at_ms: i64,
}

/// Pending approval to write.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NewApprovalRecord {
    pub approval_id: u64,
    pub pane_id: Option<u64>,
    pub agent: AgentTag,
    pub hook_point: HookPoint,
    pub tool: ToolName,
    pub payload_sha256: [u8; 32],
    pub risk_level: ApprovalRiskLevel,
    pub created_at_ms: u64,
    pub deadline_ms: u64,
}

impl fmt::Debug for NewApprovalRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewApprovalRecord")
            .field("approval_id", &self.approval_id)
            .field("pane_id", &self.pane_id)
            .field("agent", &self.agent)
            .field("hook_point", &self.hook_point)
            .field("tool", &self.tool)
            .field("payload_sha256_len", &self.payload_sha256.len())
            .field("risk_level", &self.risk_level)
            .field("created_at_ms", &self.created_at_ms)
            .field("deadline_ms", &self.deadline_ms)
            .finish()
    }
}

/// Timeline event to write, deduplicated by `event_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewTimelineEventRecord {
    pub event_id: TimelineEventId,
    pub pane_id: Option<u64>,
    pub actor: TimelineActor,
    pub kind: TimelineKind,
    pub title: TimelineLabel,
    pub body: TimelineBody,
    pub diff_origin: Option<TimelineDiffOrigin>,
    pub diff_additions: u32,
    pub diff_deletions: u32,
    pub timestamp_ms: u64,
}

/// Hook event to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewHookEventRecord {
    pub pane_id: Option<u64>,
    pub source: HookSource,
    pub tool: Option<ToolName>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub outcome: Option<ApprovalOutcome>,
    pub timestamp_ms: u64,
}
