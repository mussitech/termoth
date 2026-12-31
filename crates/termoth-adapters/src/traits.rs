use core::fmt;

use serde::{Deserialize, Serialize};
use termoth_protocol::{TimelineActor, TimelineDiffOrigin};
use termoth_redact::Redactor;

use crate::AdapterError;

/// Identifies the external coding agent supported by an adapter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentKind {
    Claude,
    Codex,
    Agy,
    Generic(String),
}

impl AgentKind {
    /// Returns a stable lowercase identifier tag for this agent kind.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Generic(name) => name.as_str(),
        }
    }

    /// Maps this agent kind to the canonical protocol [`TimelineActor`].
    pub const fn timeline_actor(&self) -> TimelineActor {
        match self {
            Self::Claude => TimelineActor::Claude,
            Self::Codex => TimelineActor::Codex,
            Self::Agy => TimelineActor::Agy,
            Self::Generic(_) => TimelineActor::System,
        }
    }
}

/// Declares the fidelity of structured telemetry an agent adapter can provide without screen-scraping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AdapterSignalCapability {
    /// Agent supports interactive permission/lifecycle hooks plus structured transcripts.
    FullHooks,
    /// Agent provides structured transcripts (and optional advisory hooks) without interactive permission gating.
    TranscriptOnly,
    /// Agent exposes only generic terminal I/O signals.
    TerminalFallback,
}

/// Normalized, redacted activity record parsed from an agent JSONL transcript line.
///
/// All free-text, identifier, and path fields are redacted in [`fmt::Debug`] output so
/// structured logs never leak transcript contents or local filesystem paths.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedTranscriptRecord {
    pub record_id: String,
    pub actor: TimelineActor,
    pub kind: String,
    pub summary: String,
    pub tool_name: Option<String>,
    pub file_path: Option<String>,
    pub diff_origin: Option<TimelineDiffOrigin>,
    pub timestamp_ms: u64,
}

impl fmt::Debug for NormalizedTranscriptRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NormalizedTranscriptRecord")
            .field("record_id_len", &self.record_id.len())
            .field("actor", &self.actor)
            .field("kind_len", &self.kind.len())
            .field("summary_len", &self.summary.len())
            .field("tool_name_len", &self.tool_name.as_ref().map(String::len))
            .field("file_path_len", &self.file_path.as_ref().map(String::len))
            .field("diff_origin", &self.diff_origin)
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}

/// Normalized, redacted payload parsed from an external agent hook JSON event.
///
/// All free-text, command, tool, and path fields are redacted in [`fmt::Debug`] output so
/// structured logs never leak commands, prompts, or local filesystem paths.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedHookPayload {
    pub agent_kind: String,
    pub hook_event: String,
    pub tool_name: Option<String>,
    pub summary: String,
    pub command_or_input: String,
    pub file_path: Option<String>,
    pub requires_approval: bool,
}

impl fmt::Debug for NormalizedHookPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NormalizedHookPayload")
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_event_len", &self.hook_event.len())
            .field("tool_name_len", &self.tool_name.as_ref().map(String::len))
            .field("summary_len", &self.summary.len())
            .field("command_or_input_len", &self.command_or_input.len())
            .field("file_path_len", &self.file_path.as_ref().map(String::len))
            .field("requires_approval", &self.requires_approval)
            .finish()
    }
}

/// Pure-Rust normalization contract for external coding-agent transcripts and hook payloads.
pub trait AgentTranscriptAdapter: Send + Sync {
    /// Returns the agent kind handled by this adapter.
    fn kind(&self) -> AgentKind;

    /// Returns the honest structured signal capability supported by this agent.
    fn capabilities(&self) -> AdapterSignalCapability;

    /// Parses and redacts a single JSONL transcript line, returning `None` for blank,
    /// malformed, oversized, or non-activity lines without panicking.
    fn parse_jsonl_line(
        &self,
        line: &str,
        redactor: &Redactor,
    ) -> Option<NormalizedTranscriptRecord>;

    /// Parses and redacts an external agent hook JSON payload.
    fn parse_hook_json(
        &self,
        raw: &serde_json::Value,
        redactor: &Redactor,
    ) -> Result<NormalizedHookPayload, AdapterError>;
}
