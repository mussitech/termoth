use std::borrow::Cow;
use std::fmt;
use std::io::{self, Read};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ValueEnum;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use termoth_protocol::{
    ApprovalRiskLevel, HookEventNotice, MAX_APPROVAL_TIMEOUT_MS, MAX_PROTOCOL_TAG_BYTES,
    MAX_PROTOCOL_TEXT_BYTES, PaneId, SubmitApprovalRequest,
};
use termoth_redact::{
    RedactError, Redactor, RiskAssessment, RiskClassifier, RiskLevel,
    is_unsafe_invisible_or_control, sha256_prefix4, strip_terminal_escapes_and_invisibles,
};

/// Hard upper bound on hook payload bytes read from stdin (1 MiB) to prevent OOM DoS.
pub const MAX_HOOK_STDIN_BYTES: usize = 1024 * 1024;

/// Default approval wait timeout in milliseconds when `--timeout-ms` is omitted (2 minutes).
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 120_000;

const COMMAND_KEYS: [&str; 5] = ["command", "cmd", "script", "bash_command", "shell_command"];
const PATH_KEYS: [&str; 7] = [
    "file_path",
    "filePath",
    "path",
    "target_path",
    "targetPath",
    "filename",
    "destination",
];
/// Root-level path keys; the other [`PATH_KEYS`] are only read inside the tool input.
const ROOT_PATH_KEY_COUNT: usize = 5;
const INPUT_KEYS: [&str; 3] = ["tool_input", "toolInput", "input"];
/// Keys whose values are arguments of the command and are displayed and classified with it.
const ARG_KEYS: [&str; 7] = [
    "args",
    "argv",
    "arguments",
    "command_args",
    "commandArgs",
    "cmd_args",
    "script_args",
];
/// Scalar fields that describe a call or bound its output without changing what runs.
const DESCRIPTIVE_KEYS: [&str; 16] = [
    "description",
    "summary",
    "title",
    "message",
    "justification",
    "timeout",
    "timeout_ms",
    "run_in_background",
    "yield_time_ms",
    "max_output_tokens",
    "offset",
    "limit",
    "toolAction",
    "toolSummary",
    "WaitMsBeforeAsync",
    "SafeToAutoRun",
];
/// File-tool data. Announced when omitted, without raising risk, if there is a path and no command.
const FILE_DATA_KEYS: [&str; 8] = [
    "content",
    "old_string",
    "new_string",
    "replace_all",
    "edits",
    "pattern",
    "glob",
    "output_mode",
];
/// Working folder keys, compared without case, `_` or `-`.
const DIR_KEYS: [&str; 4] = ["cwd", "workdir", "workingdir", "workingdirectory"];
const MAX_SHOWN_DIRS: usize = 2;
const MAX_SHOWN_DIR_BYTES: usize = 200;
/// Openers of the notice line. Untrusted text has them escaped, so an unescaped one is Termoth's.
const NOTICE_OPENERS: [&str; 3] = ["[conflicting:", "[in:", "[not shown:"];
const MAX_ANNOUNCED_NAMES: usize = 6;
const MAX_ANNOUNCED_NAME_BYTES: usize = 32;

/// Supported external coding agent CLIs invoking `termoth-hook`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum HookAgent {
    #[value(name = "claude")]
    Claude,
    #[value(name = "codex")]
    Codex,
    #[value(name = "agy")]
    Agy,
    #[value(name = "generic")]
    Generic,
}

impl HookAgent {
    /// Returns the canonical lowercase protocol tag for this agent.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Generic => "generic",
        }
    }
}

impl fmt::Display for HookAgent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle or permission hook event raised by an external agent CLI.
///
/// Unknown event names (`Other`) are redacted in [`fmt::Debug`] output so untrusted hook fields
/// never leak into structured logs.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum HookEventKind {
    PermissionRequest,
    PreToolUse,
    PostToolUse,
    Stop,
    Notification,
    Other(String),
}

impl fmt::Debug for HookEventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PermissionRequest => f.write_str("PermissionRequest"),
            Self::PreToolUse => f.write_str("PreToolUse"),
            Self::PostToolUse => f.write_str("PostToolUse"),
            Self::Stop => f.write_str("Stop"),
            Self::Notification => f.write_str("Notification"),
            Self::Other(raw) => f.debug_struct("Other").field("len", &raw.len()).finish(),
        }
    }
}

impl HookEventKind {
    /// Parses a hook event name (case-insensitive, supporting PascalCase and snake/kebab-case).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        match trimmed.to_ascii_lowercase().as_str() {
            "permissionrequest" | "permission_request" | "permission-request" => {
                Self::PermissionRequest
            }
            "pretooluse" | "pre_tool_use" | "pre-tool-use" => Self::PreToolUse,
            "posttooluse" | "post_tool_use" | "post-tool-use" => Self::PostToolUse,
            "stop" => Self::Stop,
            "notification" => Self::Notification,
            _ => Self::Other(trimmed.to_owned()),
        }
    }

    /// Returns the canonical wire/CLI name for this hook event.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::PermissionRequest => "PermissionRequest",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::Stop => "Stop",
            Self::Notification => "Notification",
            Self::Other(other) => other.as_str(),
        }
    }

    /// Returns `true` when this event gates execution on an interactive approval decision.
    #[must_use]
    pub const fn requires_approval(&self) -> bool {
        matches!(self, Self::PermissionRequest | Self::PreToolUse)
    }
}

/// Errors produced while reading, parsing, redacting, or classifying a hook payload.
///
/// Error displays never include raw stdin bytes, JSON text, or matched secrets.
#[derive(Debug, thiserror::Error)]
pub enum HookPayloadError {
    #[error("stdin payload exceeded maximum limit of {max_bytes} bytes")]
    StdinTooLarge { max_bytes: usize },
    #[error("failed reading hook payload from stdin ({0:?})")]
    StdinIo(io::ErrorKind),
    #[error("hook payload is not valid JSON")]
    InvalidJson,
    #[error("hook payload root must be a JSON object")]
    NotJsonObject,
    #[error("failed to initialize redaction or risk classification engine: {0}")]
    Redact(#[from] RedactError),
}

/// Prepared, redacted, protocol-bounded daemon action derived from raw hook stdin JSON.
///
/// Implements custom redacted [`fmt::Debug`] so structured logs never leak summaries, commands,
/// paths, or hook detail text.
#[derive(Clone, PartialEq, Eq)]
pub enum PreparedHook {
    Approval {
        agent: HookAgent,
        event: HookEventKind,
        request: SubmitApprovalRequest,
    },
    Informational {
        agent: HookAgent,
        event: HookEventKind,
        notice: Option<HookEventNotice>,
    },
}

impl fmt::Debug for PreparedHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Approval {
                agent,
                event,
                request,
            } => f
                .debug_struct("PreparedHook::Approval")
                .field("agent", agent)
                .field("event", event)
                .field("request", request)
                .finish(),
            Self::Informational {
                agent,
                event,
                notice,
            } => {
                let mut builder = f.debug_struct("PreparedHook::Informational");
                builder.field("agent", agent).field("event", event);
                match notice {
                    Some(n) => {
                        builder
                            .field("pane_id", &n.pane_id)
                            .field("hook_name_len", &n.hook_name.len())
                            .field("detail_len", &n.detail.len())
                            .field("timestamp_ms", &n.timestamp_ms);
                    }
                    None => {
                        builder.field("notice", &Option::<()>::None);
                    }
                }
                builder.finish()
            }
        }
    }
}

/// Extracted command preserving raw `argv` elements when supplied as a JSON array.
#[derive(Clone, PartialEq, Eq)]
enum ExtractedCommand {
    ShellString(String),
    Argv(Vec<String>),
    /// A shell string followed by separately supplied arguments.
    ShellWithArgs(String, Vec<String>),
}

/// Value of one argument field.
#[derive(PartialEq, Eq)]
enum ArgTail {
    Text(String),
    List(Vec<String>),
}

impl ExtractedCommand {
    fn raw_byte_len(&self) -> usize {
        match self {
            Self::ShellString(s) => s.len(),
            Self::Argv(args) => args.iter().map(String::len).sum(),
            Self::ShellWithArgs(s, args) => s.len() + args.iter().map(String::len).sum::<usize>(),
        }
    }

    const fn argc(&self) -> Option<usize> {
        match self {
            Self::ShellString(_) => None,
            Self::Argv(args) => Some(args.len()),
            Self::ShellWithArgs(_, args) => Some(args.len()),
        }
    }

    /// Formats a redacted display command.
    ///
    /// For structured `argv` arrays, individual arguments and cross-argument secret spans (such as
    /// `["Authorization: Bearer", "<token>"]`, `["Authorization:", "Bearer", "<token>"]`, or
    /// `["env", "API_KEY=", "<value>"]`) are redacted BEFORE POSIX shell quoting so quoting or
    /// escaping `'` as `'\''` cannot defeat secret patterns, then a post-format redaction pass
    /// runs as defense-in-depth.
    fn format_redacted_display(&self, redactor: &Redactor) -> String {
        match self {
            Self::ShellString(s) => redactor.redact_and_sanitize(s, false, usize::MAX),
            Self::Argv(args) => {
                let redacted_args = redact_argv_cross_arg(args, redactor);
                let formatted = format_posix_argv(&redacted_args);
                redactor.redact_and_sanitize(&formatted, false, usize::MAX)
            }
            Self::ShellWithArgs(s, args) => {
                let mut redacted = redact_argv_cross_arg(&shell_argv(s, args), redactor);
                let tail = redacted.split_off(1);
                let formatted = format!("{} {}", redacted.concat(), format_posix_argv(&tail));
                redactor.redact_and_sanitize(&formatted, false, usize::MAX)
            }
        }
    }

    fn with_tail(self, tail: &ArgTail) -> Self {
        match (self, tail) {
            (Self::ShellString(s), ArgTail::Text(t)) => Self::ShellString(format!("{s} {t}")),
            (Self::ShellString(s), ArgTail::List(list)) => Self::ShellWithArgs(s, list.clone()),
            (Self::Argv(mut args), ArgTail::Text(t)) => {
                args.push(t.clone());
                Self::Argv(args)
            }
            (Self::Argv(mut args), ArgTail::List(list)) => {
                args.extend_from_slice(list);
                Self::Argv(args)
            }
            (Self::ShellWithArgs(s, mut args), ArgTail::Text(t)) => {
                args.push(t.clone());
                Self::ShellWithArgs(s, args)
            }
            (Self::ShellWithArgs(s, mut args), ArgTail::List(list)) => {
                args.extend_from_slice(list);
                Self::ShellWithArgs(s, args)
            }
        }
    }
}

fn shell_argv(shell: &str, args: &[String]) -> Vec<String> {
    std::iter::once(shell.to_owned())
        .chain(args.iter().cloned())
        .collect()
}

/// What the approval text does not present as one plain command and target.
#[derive(Default)]
struct Omissions {
    /// Commands that differ from the primary one, each displayed under its key.
    conflicting: Vec<(&'static str, ExtractedCommand)>,
    /// Working folders to display, other than the request's own.
    dirs: Vec<String>,
    /// Raw names of fields whose values are not displayed.
    hidden: Vec<String>,
    /// Set when a hidden field could change what runs.
    risky: bool,
}

impl Omissions {
    fn hide(&mut self, name: impl Into<String>) {
        self.hidden.push(name.into());
        self.risky = true;
    }
}

/// Unredacted fields extracted from hook stdin JSON prior to redaction and classification.
///
/// Custom [`fmt::Debug`] emits only byte lengths and argument counts so raw secrets can never
/// leak in diagnostics.
struct ExtractedPayload {
    json_event_name: Option<String>,
    tool_name: Option<String>,
    command: Option<ExtractedCommand>,
    target_path: Option<String>,
    explicit_summary: Option<String>,
    fallback_input: Option<String>,
    omissions: Omissions,
}

impl fmt::Debug for ExtractedPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtractedPayload")
            .field(
                "json_event_name_len",
                &self.json_event_name.as_ref().map(String::len),
            )
            .field("tool_name_len", &self.tool_name.as_ref().map(String::len))
            .field(
                "command_len",
                &self.command.as_ref().map(ExtractedCommand::raw_byte_len),
            )
            .field(
                "command_argc",
                &self.command.as_ref().and_then(ExtractedCommand::argc),
            )
            .field(
                "target_path_len",
                &self.target_path.as_ref().map(String::len),
            )
            .field(
                "explicit_summary_len",
                &self.explicit_summary.as_ref().map(String::len),
            )
            .field(
                "fallback_input_len",
                &self.fallback_input.as_ref().map(String::len),
            )
            .field("conflicting_count", &self.omissions.conflicting.len())
            .field("hidden_count", &self.omissions.hidden.len())
            .finish()
    }
}

/// Reads raw hook bytes from `reader`, failing closed without allocating past `max_bytes + 1`.
pub fn read_bounded_stdin<R: Read>(
    reader: R,
    max_bytes: usize,
) -> Result<Vec<u8>, HookPayloadError> {
    let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let mut buf = Vec::new();
    reader
        .take(cap.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| HookPayloadError::StdinIo(err.kind()))?;
    if buf.len() > max_bytes {
        return Err(HookPayloadError::StdinTooLarge { max_bytes });
    }
    Ok(buf)
}

/// Computes the immutable canonical SHA-256 digest of the raw hook stdin bytes BEFORE redaction,
/// binding CAS approval resolution strictly to the original payload.
#[must_use]
pub fn compute_payload_sha256(raw_stdin: &[u8]) -> [u8; 32] {
    Sha256::digest(raw_stdin).into()
}

/// Maps a [`termoth_redact::RiskLevel`] to its wire [`ApprovalRiskLevel`].
#[must_use]
pub const fn map_risk_level(level: RiskLevel) -> ApprovalRiskLevel {
    match level {
        RiskLevel::Normal => ApprovalRiskLevel::Normal,
        RiskLevel::Elevated => ApprovalRiskLevel::Elevated,
        RiskLevel::Critical => ApprovalRiskLevel::Critical,
    }
}

/// Truncates `input` at a valid UTF-8 character boundary so its byte length is `<= max_bytes`.
#[must_use]
pub fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let end = input.floor_char_boundary(max_bytes);
    input.get(..end).unwrap_or_default().to_owned()
}

fn collapse_single_line_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_was_space = false;

    for ch in input.chars() {
        if matches!(ch, '\r' | '\n' | '\t' | ' ') {
            if !last_was_space && !out.is_empty() {
                out.push(' ');
                last_was_space = true;
            }
        } else if !is_unsafe_invisible_or_control(ch) {
            out.push(ch);
            last_was_space = false;
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Sanitizes text into a clean single line free of ANSI escape sequences, C0/C1 control
/// characters, and Unicode BiDi/invisible format characters.
#[must_use]
pub(crate) fn sanitize_single_line(input: &str) -> String {
    let stripped = strip_terminal_escapes_and_invisibles(input, true);
    collapse_single_line_whitespace(&stripped)
}

/// Redacts, single-line sanitizes, and UTF-8 truncates text AFTER redaction so secrets spanning a
/// truncation boundary are never partially exposed.
#[must_use]
pub(crate) fn redact_sanitize_and_bound_line(
    input: &str,
    redactor: &Redactor,
    max_bytes: usize,
) -> String {
    let redacted = redactor.redact_and_sanitize(input, true, usize::MAX);
    let sanitized = collapse_single_line_whitespace(&redacted);
    truncate_utf8_bytes(&sanitized, max_bytes)
}

fn escape_non_marker_closing_brackets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let mut next_close = input.find(']');
    while let Some(rest) = input.get(cursor..) {
        if let Some(close_idx) = next_close
            && close_idx < cursor
        {
            next_close = rest.find(']').map(|rel| cursor + rel);
        }
        if rest.starts_with("[REDACTED:")
            && let Some(close_idx) = next_close
        {
            let end = close_idx + 1;
            if let Some(candidate) = input.get(cursor..end)
                && termoth_redact::is_redaction_marker(candidate)
            {
                out.push_str(candidate);
                cursor = end;
                continue;
            }
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == ']' {
            out.push('?');
        } else {
            out.push(ch);
        }
        cursor += ch.len_utf8();
    }
    out
}

/// Redacts secrets in a target path and sanitizes it for single-line embedding inside a
/// `[target: ...]` prefix, replacing unredacted `]` characters so untrusted paths cannot break out
/// of or visually spoof the prefix while preserving emitted `[REDACTED:...]` tags.
fn redact_and_sanitize_target_bracket(path: &str, redactor: &Redactor) -> String {
    let (redacted, count) = redactor.redact_and_sanitize_with_count(path, true, usize::MAX);
    let sanitized = collapse_single_line_whitespace(&redacted);
    if count == 0 {
        sanitized.replace(']', "?")
    } else {
        escape_non_marker_closing_brackets(&sanitized)
    }
}

fn redact_sanitize_and_bound_command(input: &str, redactor: &Redactor, max_bytes: usize) -> String {
    let redacted = redactor.redact_and_sanitize(input, false, usize::MAX);
    truncate_utf8_bytes(redacted.trim(), max_bytes)
}

/// Parses raw hook JSON stdin, computes its pre-redaction SHA-256 digest, classifies risk across
/// command and target write path, redacts all strings, and enforces all protocol byte/timeout
/// bounds.
pub fn prepare_hook_action(
    raw_stdin: &[u8],
    agent: HookAgent,
    event_override: Option<&HookEventKind>,
    pane_id: Option<PaneId>,
    timeout_ms: u64,
    redactor: &Redactor,
    classifier: &RiskClassifier,
) -> Result<PreparedHook, HookPayloadError> {
    if raw_stdin.len() > MAX_HOOK_STDIN_BYTES {
        return Err(HookPayloadError::StdinTooLarge {
            max_bytes: MAX_HOOK_STDIN_BYTES,
        });
    }

    let payload_sha256 = compute_payload_sha256(raw_stdin);
    let root_value: Value =
        serde_json::from_slice(raw_stdin).map_err(|_| HookPayloadError::InvalidJson)?;
    let root = root_value
        .as_object()
        .ok_or(HookPayloadError::NotJsonObject)?;

    let extracted = extract_fields(root);
    let event = match event_override {
        Some(ev) => ev.clone(),
        None => match extracted.json_event_name.as_deref() {
            Some(name) if !name.is_empty() => HookEventKind::parse(name),
            _ => HookEventKind::PermissionRequest,
        },
    };

    let redacted_cmd_display = extracted
        .command
        .as_ref()
        .map(|cmd| cmd.format_redacted_display(redactor));
    let raw_summary = build_raw_summary(agent, &event, &extracted, redacted_cmd_display.as_deref());
    let mut redacted_command = build_redacted_command(
        &extracted,
        redacted_cmd_display.as_deref(),
        redactor,
        usize::MAX,
    );

    if !event.requires_approval() {
        let notice = pane_id.map(|pane_id| {
            let raw_hook_name = format!("{}:{}", agent.as_str(), event.as_str());
            let hook_name =
                redact_sanitize_and_bound_line(&raw_hook_name, redactor, MAX_PROTOCOL_TAG_BYTES);
            let detail = if raw_summary.is_empty() {
                truncate_utf8_bytes(
                    &sanitize_single_line(&redacted_command),
                    MAX_PROTOCOL_TEXT_BYTES,
                )
            } else {
                redact_sanitize_and_bound_line(&raw_summary, redactor, MAX_PROTOCOL_TEXT_BYTES)
            };
            HookEventNotice {
                pane_id,
                hook_name,
                detail,
                timestamp_ms: current_unix_timestamp_ms(),
            }
        });
        return Ok(PreparedHook::Informational {
            agent,
            event,
            notice,
        });
    }

    let omissions = &extracted.omissions;
    // The highest assessment wins; `rev` keeps the primary command's reason on a tie.
    let cmd_assessment = omissions
        .conflicting
        .iter()
        .map(|(_, cmd)| cmd)
        .rev()
        .chain(extracted.command.as_ref())
        .map(|cmd| classify_extracted_command(cmd, classifier))
        .max_by_key(|assessment| assessment.level);
    let path_assessment = extracted
        .target_path
        .as_deref()
        .map(|path| classify_target_path(path, classifier));

    let cmd_level = cmd_assessment
        .as_ref()
        .map_or(RiskLevel::Normal, |a| a.level);
    let path_level = path_assessment
        .as_ref()
        .map_or(RiskLevel::Normal, |a| a.level);
    let mut highest_level = cmd_level.max(path_level);

    let mut raw_reason = combine_risk_reasons(
        agent,
        &event,
        cmd_assessment.as_ref().and_then(|a| a.primary_reason()),
        cmd_level,
        path_assessment.as_ref().and_then(|a| a.primary_reason()),
        path_level,
    );

    let agent_kind =
        redact_sanitize_and_bound_line(agent.as_str(), redactor, MAX_PROTOCOL_TAG_BYTES);
    let hook_event =
        redact_sanitize_and_bound_line(event.as_str(), redactor, MAX_PROTOCOL_TAG_BYTES);
    redacted_command = escape_notice_openers(&redacted_command);
    for (key, cmd) in &omissions.conflicting {
        let display = cmd.format_redacted_display(redactor);
        let display = escape_notice_openers(display.trim());
        redacted_command.push_str(&format!("\n{key}: {display}"));
    }
    let mut notice = announcement(omissions, false, redactor);
    let cut = redacted_command.len() > room_after(&notice);
    if cut {
        notice = announcement(omissions, true, redactor);
    }
    redacted_command = truncate_utf8_bytes(&redacted_command, room_after(&notice));
    let full_summary =
        redact_sanitize_and_bound_line(&raw_summary, redactor, MAX_PROTOCOL_TEXT_BYTES);
    let mut summary =
        truncate_utf8_bytes(&escape_notice_openers(&full_summary), room_after(&notice));
    if !notice.is_empty() {
        redacted_command = format!("{notice}\n{redacted_command}");
        summary = format!("{notice} {summary}");
    }
    if highest_level < RiskLevel::Elevated
        && (omissions.risky || cut || !omissions.conflicting.is_empty())
    {
        highest_level = RiskLevel::Elevated;
        "tool input is not fully or unambiguously shown".clone_into(&mut raw_reason);
    }
    let reason = redact_sanitize_and_bound_line(&raw_reason, redactor, MAX_PROTOCOL_TEXT_BYTES);
    let clamped_timeout_ms = timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS);

    let request = SubmitApprovalRequest {
        pane_id,
        agent_kind,
        hook_event,
        summary,
        redacted_command,
        payload_sha256,
        risk_level: map_risk_level(highest_level),
        reason,
        timeout_ms: clamped_timeout_ms,
    };

    Ok(PreparedHook::Approval {
        agent,
        event,
        request,
    })
}

fn extract_fields(root: &Map<String, Value>) -> ExtractedPayload {
    let json_event_name = first_non_empty_str(root, &["hook_event_name", "hookEventName", "event"]);
    let tool_name = first_non_empty_str(root, &["tool_name", "toolName", "tool"]);

    let input_key = INPUT_KEYS.into_iter().find(|key| root.contains_key(*key));
    let tool_input_val = input_key.and_then(|key| root.get(key));

    let mut command = None;
    let mut target_path = None;
    let mut explicit_summary = None;
    let mut fallback_input = None;

    if let Some(input_val) = tool_input_val {
        match input_val {
            Value::Object(input_map) => {
                command = first_command_value(input_map, &COMMAND_KEYS);
                target_path = first_non_empty_str(input_map, &PATH_KEYS);
                explicit_summary =
                    first_non_empty_str(input_map, &["description", "summary", "title", "message"]);
                if command.is_none()
                    && target_path.is_none()
                    && let Ok(serialized) = serde_json::to_string(input_val)
                    && serialized != "{}"
                {
                    fallback_input = Some(serialized);
                }
            }
            Value::String(s) if !s.trim().is_empty() => {
                command = Some(ExtractedCommand::ShellString(s.clone()));
            }
            Value::Array(items) => {
                command = extract_argv_command(items);
            }
            _ => {}
        }
    }

    let command_from_root = command.is_none();
    if command_from_root {
        command = first_command_value(root, &COMMAND_KEYS);
    }
    if target_path.is_none() {
        let root_path_keys = PATH_KEYS.get(..ROOT_PATH_KEY_COUNT).unwrap_or_default();
        target_path = first_non_empty_str(root, root_path_keys);
    }
    if explicit_summary.is_none() {
        explicit_summary = first_non_empty_str(
            root,
            &[
                "summary",
                "description",
                "title",
                "message",
                "notification",
                "stop_reason",
            ],
        );
    }

    // With neither command nor path, the display is the whole serialized input.
    let input_shown_whole = command.is_none() && target_path.is_none() && fallback_input.is_some();
    let mut omissions = Omissions::default();
    note_other_inputs(root, input_key, &mut omissions);
    if !input_shown_whole {
        let input_map = tool_input_val.and_then(Value::as_object);
        command = note_omissions(
            root,
            input_map,
            command,
            command_from_root,
            target_path.as_deref(),
            &mut omissions,
        );
        if tool_input_val.is_some_and(has_nested_items) {
            omissions.hide("input (nested)");
        }
    }

    ExtractedPayload {
        json_event_name,
        tool_name,
        command,
        target_path,
        explicit_summary,
        fallback_input,
        omissions,
    }
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

fn has_nested_items(value: &Value) -> bool {
    value.as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| matches!(item, Value::Null | Value::Array(_) | Value::Object(_)))
    })
}

/// Records tool input the parser never reads: a second input field, or an unsupported shape.
fn note_other_inputs(
    root: &Map<String, Value>,
    input_key: Option<&str>,
    omissions: &mut Omissions,
) {
    let chosen = input_key.and_then(|key| root.get(key));
    let unsupported = match chosen {
        Some(Value::Bool(_) | Value::Number(_)) => true,
        // An array with no string in it yields no command, so nothing of it is displayed.
        Some(Value::Array(items)) => !items.is_empty() && extract_argv_command(items).is_none(),
        _ => false,
    };
    if let Some(key) = input_key
        && unsupported
    {
        omissions.hide(key);
    }
    let unread: &[&str] = if input_key.is_some() {
        &INPUT_KEYS
    } else {
        &["toolCall", "tool_call"]
    };
    for key in unread {
        if let Some(value) = root.get(*key)
            && Some(*key) != input_key
            && Some(value) != chosen
            && !is_blank(value)
        {
            omissions.hide(*key);
        }
    }
}

/// Appends argument fields to the command and records every tool input field left undisplayed.
fn note_omissions(
    root: &Map<String, Value>,
    input_map: Option<&Map<String, Value>>,
    command: Option<ExtractedCommand>,
    command_from_root: bool,
    target_path: Option<&str>,
    omissions: &mut Omissions,
) -> Option<ExtractedCommand> {
    let has_command = command.is_some();
    let mut tails: Vec<ArgTail> = Vec::new();

    if has_command {
        for (map, is_root) in input_map
            .map(|map| (map, false))
            .into_iter()
            .chain([(root, true)])
        {
            for key in COMMAND_KEYS {
                let Some(value) = map.get(key) else {
                    continue;
                };
                let Some(other) = command_value(value) else {
                    continue;
                };
                if has_nested_items(value) {
                    omissions.hide(format!("{key} (nested)"));
                }
                if Some(&other) != command.as_ref()
                    && !omissions.conflicting.iter().any(|(_, seen)| *seen == other)
                {
                    omissions.conflicting.push((key, other));
                }
            }
            for key in ARG_KEYS {
                let Some(value) = map.get(key).filter(|value| !is_blank(value)) else {
                    continue;
                };
                let tail = match value {
                    Value::String(s) => ArgTail::Text(s.clone()),
                    Value::Array(items) => ArgTail::List(items.iter().map(argv_item).collect()),
                    Value::Bool(_) | Value::Number(_) => ArgTail::List(vec![value.to_string()]),
                    Value::Null | Value::Object(_) => {
                        if is_root {
                            omissions.hide(key);
                        }
                        continue;
                    }
                };
                if tails.contains(&tail) {
                    continue;
                }
                if is_root && !command_from_root {
                    omissions.hide(key);
                    continue;
                }
                if has_nested_items(value) {
                    omissions.hide(format!("{key} (nested)"));
                }
                tails.push(tail);
            }
        }
    }

    let root_path_keys = PATH_KEYS.get(..ROOT_PATH_KEY_COUNT).unwrap_or_default();
    for key in root_path_keys {
        if let Some(path) = root.get(*key).and_then(Value::as_str)
            && !path.trim().is_empty()
            && Some(path.trim()) != target_path
        {
            omissions.hide(*key);
        }
    }

    for (key, value) in input_map.into_iter().flatten() {
        let key = key.as_str();
        if is_dir_key(key) && !is_blank(value) {
            note_dir(key, value, omissions);
            continue;
        }
        let displayed =
            (has_command && COMMAND_KEYS.contains(&key) && command_value(value).is_some())
                || (has_command && ARG_KEYS.contains(&key) && !value.is_object())
                || (PATH_KEYS.contains(&key)
                    && value
                        .as_str()
                        .is_some_and(|p| Some(p.trim()) == target_path));
        let descriptive =
            DESCRIPTIVE_KEYS.contains(&key) && !value.is_object() && !value.is_array();
        let default_flag = match key {
            "dangerouslyDisableSandbox" | "with_escalated_permissions" => {
                value.as_bool() == Some(false)
            }
            "sandbox_permissions" => value.as_str() == Some("use_default"),
            _ => false,
        };
        if displayed || descriptive || default_flag || is_blank(value) {
            continue;
        }
        omissions.hidden.push(key.to_owned());
        omissions.risky |= has_command || target_path.is_none() || !FILE_DATA_KEYS.contains(&key);
    }

    // Two different folders are ambiguous; one equal to the request's own adds nothing.
    omissions.risky |= omissions.dirs.len() > 1;
    let own_dir = root.get("cwd").and_then(Value::as_str).map(str::trim);
    if omissions.dirs.len() == 1 && omissions.dirs.first().map(String::as_str) == own_dir {
        omissions.dirs.clear();
    }

    let with_tails = |cmd: ExtractedCommand| tails.iter().fold(cmd, ExtractedCommand::with_tail);
    omissions.conflicting = std::mem::take(&mut omissions.conflicting)
        .into_iter()
        .map(|(key, cmd)| (key, with_tails(cmd)))
        .collect();
    command.map(with_tails)
}

fn is_dir_key(key: &str) -> bool {
    let folded: String = key
        .chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    DIR_KEYS.contains(&folded.as_str())
}

/// Queues a working folder for display, or hides it when it cannot be shown whole as plain text.
fn note_dir(key: &str, value: &Value, omissions: &mut Omissions) {
    let plain = value.as_str().map(str::trim).filter(|dir| {
        dir.len() <= MAX_SHOWN_DIR_BYTES
            && !dir.chars().any(|c| {
                c.is_control()
                    || matches!(c, '\u{2028}' | '\u{2029}')
                    || is_unsafe_invisible_or_control(c)
            })
    });
    match plain {
        Some(dir) if omissions.dirs.iter().any(|seen| seen == dir) => {}
        Some(dir) if omissions.dirs.len() < MAX_SHOWN_DIRS => omissions.dirs.push(dir.to_owned()),
        _ => omissions.hide(key),
    }
}

/// Escapes notice openers in untrusted text with a leading backslash.
fn escape_notice_openers(text: &str) -> String {
    NOTICE_OPENERS.iter().fold(text.to_owned(), |text, opener| {
        text.replace(opener, &format!("\\{opener}"))
    })
}

fn first_non_empty_str(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(val) = map.get(*key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn first_command_value(map: &Map<String, Value>, keys: &[&str]) -> Option<ExtractedCommand> {
    keys.iter()
        .find_map(|key| map.get(*key).and_then(command_value))
}

fn command_value(value: &Value) -> Option<ExtractedCommand> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(ExtractedCommand::ShellString(s.clone())),
        Value::Array(items) => extract_argv_command(items),
        _ => None,
    }
}

fn argv_item(item: &Value) -> String {
    match item {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null | Value::Array(_) | Value::Object(_) => "<arg>".to_owned(),
    }
}

fn extract_argv_command(items: &[Value]) -> Option<ExtractedCommand> {
    let has_non_empty_string = items
        .iter()
        .any(|item| item.as_str().is_some_and(|s| !s.trim().is_empty()));
    has_non_empty_string.then(|| ExtractedCommand::Argv(items.iter().map(argv_item).collect()))
}

fn suffix_utf8_bytes(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let start = input.ceil_char_boundary(input.len() - max_bytes);
    input.get(start..).unwrap_or_default()
}

fn strip_filler_quotes_and_ws(input: &str) -> &str {
    input.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
}

fn collapse_whitespace_runs(input: &str) -> Cow<'_, str> {
    let mut prev_ws = false;
    let needs_collapse = input.chars().any(|ch| {
        if ch.is_whitespace() {
            let needs_rewrite = prev_ws || ch != ' ';
            prev_ws = true;
            needs_rewrite
        } else {
            prev_ws = false;
            false
        }
    });
    if !needs_collapse {
        return Cow::Borrowed(input);
    }

    let mut out = String::new();
    let mut in_ws = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    Cow::Owned(out)
}

fn is_filler_arg(input: &str) -> bool {
    strip_filler_quotes_and_ws(input).is_empty()
}

fn probe_cross_arg_secret_kind(
    prev_non_filler: &[&str],
    arg_len: usize,
    redactor: &Redactor,
) -> Option<String> {
    const PROBE_TOKEN: &str = "AAAAAAAA";
    const MAX_PREFIX_TAIL: usize = 128;

    let prev = *prev_non_filler.last()?;
    let prev_tail = strip_filler_quotes_and_ws(prev);

    if let Some(before_eq_in_arg) = prev_tail.strip_suffix('=')
        && arg_len >= 4
    {
        let lhs = strip_filler_quotes_and_ws(before_eq_in_arg);
        let lhs_slice = if lhs.is_empty() {
            prev_non_filler
                .len()
                .checked_sub(2)
                .and_then(|idx| prev_non_filler.get(idx))
                .copied()
                .map_or("", strip_filler_quotes_and_ws)
        } else {
            lhs
        };
        let mut probe = String::new();
        probe.push_str(suffix_utf8_bytes(lhs_slice, MAX_PREFIX_TAIL));
        probe.push_str("= \"");
        let token_start = probe.len();
        probe.push_str(PROBE_TOKEN);
        let token_end = probe.len();
        probe.push('"');

        let report = redactor.redact_with_report(&probe);
        if let Some(finding) = report
            .findings
            .iter()
            .find(|f| f.byte_range.start <= token_start && f.byte_range.end >= token_end)
        {
            return Some(finding.kind.clone());
        }
    }

    if prev_tail.len() >= 6
        && prev_tail
            .get(prev_tail.len() - 6..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case("bearer"))
        && arg_len >= 8
    {
        let mut probe = String::new();
        for (i, item) in prev_non_filler.iter().enumerate() {
            if i > 0 {
                probe.push(' ');
            }
            let trimmed = if i + 1 == prev_non_filler.len() {
                prev_tail
            } else {
                strip_filler_quotes_and_ws(item)
            };
            let collapsed = collapse_whitespace_runs(trimmed);
            probe.push_str(suffix_utf8_bytes(&collapsed, MAX_PREFIX_TAIL));
        }
        probe.push(' ');
        let token_start = probe.len();
        probe.push_str(PROBE_TOKEN);
        let token_end = probe.len();

        let report = redactor.redact_with_report(&probe);
        if let Some(finding) = report
            .findings
            .iter()
            .find(|f| f.byte_range.start <= token_start && f.byte_range.end >= token_end)
        {
            return Some(finding.kind.clone());
        }
    }

    None
}

fn apply_arg_redaction_edits(arg: &str, edits: &[(usize, usize, String)]) -> String {
    let mut normalized: Vec<(usize, usize, &str)> = edits
        .iter()
        .filter_map(|(start, end, tag)| {
            let s = arg.floor_char_boundary(*start);
            let e = arg.ceil_char_boundary(*end);
            (s < e).then_some((s, e, tag.as_str()))
        })
        .collect();
    if normalized.is_empty() {
        return arg.to_owned();
    }
    normalized.sort_by_key(|&(start, end, _)| (start, end));

    let mut merged: Vec<(usize, usize, &str)> = Vec::with_capacity(normalized.len());
    for (start, end, tag) in normalized {
        if let Some(last) = merged.last_mut()
            && start < last.1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end, tag));
        }
    }

    let mut out = String::with_capacity(arg.len());
    let mut cursor = 0usize;
    for (start, end, tag) in merged {
        if let Some(prefix) = arg.get(cursor..start) {
            out.push_str(prefix);
        }
        out.push_str(tag);
        cursor = end;
    }
    if let Some(tail) = arg.get(cursor..) {
        out.push_str(tail);
    }
    out
}

fn redact_argv_cross_arg(raw_args: &[String], redactor: &Redactor) -> Vec<String> {
    let mut redacted_args: Vec<String> = Vec::with_capacity(raw_args.len());
    // Rolling 3-slot window of the most recent non-filler indices in `redacted_args` so any
    // number of empty, whitespace, quote-only, or invisible filler arguments is skipped in O(1)
    // per argument (strictly O(n) overall).
    let mut recent_non_filler = [0usize; 3];
    let mut recent_len = 0usize;

    // Process arguments left-to-right so atomic secret values whose introducing context sits in
    // preceding argv elements (such as `["Authorization:", "Bearer", "secret!value99"]` or
    // `["env", "API_KEY=", "a'mySecretPass99"]`) are hashed and redacted as a whole BEFORE
    // per-argument collapsed rules can partially mutate them or POSIX quoting can escape them.
    for (idx, raw_arg) in raw_args.iter().enumerate() {
        let mut cross_arg_redacted = None;
        if recent_len > 0 && !termoth_redact::is_redaction_marker(raw_arg) {
            let stripped = strip_terminal_escapes_and_invisibles(raw_arg, false);
            if !is_filler_arg(&stripped) {
                let raw_trimmed_len = stripped.trim().len();
                let mut prev_non_filler = [""; 3];
                let mut prev_len = 0usize;
                for &prev_idx in recent_non_filler.get(..recent_len).unwrap_or_default() {
                    if let Some(arg) = redacted_args.get(prev_idx)
                        && let Some(slot) = prev_non_filler.get_mut(prev_len)
                    {
                        *slot = arg.as_str();
                        prev_len += 1;
                    }
                }
                let prev_window = prev_non_filler.get(..prev_len).unwrap_or_default();
                if let Some(kind) =
                    probe_cross_arg_secret_kind(prev_window, raw_trimmed_len, redactor)
                {
                    cross_arg_redacted = Some(format!(
                        "[REDACTED:{kind}:{}]",
                        sha256_prefix4(raw_arg.as_bytes())
                    ));
                }
            }
        }
        let final_arg = cross_arg_redacted
            .unwrap_or_else(|| redactor.redact_and_sanitize(raw_arg, false, usize::MAX));
        if !is_filler_arg(&final_arg) {
            if let Some(slot) = recent_non_filler.get_mut(recent_len) {
                *slot = idx;
                recent_len += 1;
            } else {
                recent_non_filler.rotate_left(1);
                if let Some(last) = recent_non_filler.last_mut() {
                    *last = idx;
                }
            }
        }
        redacted_args.push(final_arg);
    }

    // Scan the unquoted space-joined view and map any remaining cross-argument findings back onto
    // exact per-argument byte ranges before POSIX shell quoting runs.
    let total_len: usize = redacted_args
        .iter()
        .map(String::len)
        .sum::<usize>()
        .saturating_add(redacted_args.len());
    let mut joined = String::with_capacity(total_len);
    let mut arg_ranges: Vec<(usize, usize)> = Vec::with_capacity(redacted_args.len());
    for (idx, arg) in redacted_args.iter().enumerate() {
        if idx > 0 {
            joined.push(' ');
        }
        let start = joined.len();
        joined.push_str(arg);
        let end = joined.len();
        arg_ranges.push((start, end));
    }

    let report = redactor.redact_with_report(&joined);
    if !report.findings.is_empty() {
        let mut arg_edits: Vec<Vec<(usize, usize, String)>> = vec![Vec::new(); redacted_args.len()];
        let mut arg_idx = 0usize;

        for finding in &report.findings {
            let f_start = finding.byte_range.start;
            let f_end = finding.byte_range.end;
            if f_start >= f_end || f_end > joined.len() {
                continue;
            }
            if arg_ranges
                .get(arg_idx)
                .is_some_and(|&(a_start, _)| a_start > f_start)
            {
                arg_idx = 0;
            }
            while arg_ranges
                .get(arg_idx)
                .is_some_and(|&(_, a_end)| a_end <= f_start)
            {
                arg_idx += 1;
            }
            let tag = format!("[REDACTED:{}:{}]", finding.kind, finding.hash_prefix);
            let mut scan = arg_idx;
            while let Some(&(a_start, a_end)) = arg_ranges.get(scan) {
                if a_start >= f_end {
                    break;
                }
                let ov_start = f_start.max(a_start);
                let ov_end = f_end.min(a_end);
                if ov_start < ov_end
                    && let Some(edits) = arg_edits.get_mut(scan)
                {
                    edits.push((ov_start - a_start, ov_end - a_start, tag.clone()));
                }
                scan += 1;
            }
        }

        for (arg, edits) in redacted_args.iter_mut().zip(arg_edits) {
            if !edits.is_empty() && !termoth_redact::is_redaction_marker(arg) {
                *arg = apply_arg_redaction_edits(arg, &edits);
            }
        }
    }

    redacted_args
}

fn is_safe_unquoted_posix_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b',' | b'='
        )
}

fn format_posix_argv(argv: &[String]) -> String {
    let mut out = String::new();
    for (idx, arg) in argv.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        append_posix_quoted_arg(&mut out, arg);
    }
    out
}

fn append_posix_quoted_arg(out: &mut String, arg: &str) {
    if arg.is_empty() {
        out.push_str("''");
        return;
    }
    if arg.bytes().all(is_safe_unquoted_posix_byte) {
        out.push_str(arg);
        return;
    }
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
}

fn classify_extracted_command(
    command: &ExtractedCommand,
    classifier: &RiskClassifier,
) -> RiskAssessment {
    match command {
        ExtractedCommand::ShellString(s) => {
            let raw = classifier.classify_command(s);
            let stripped = strip_terminal_escapes_and_invisibles(s, false);
            if stripped == *s {
                return raw;
            }
            let stripped_assessment = classifier.classify_command(&stripped);
            if stripped_assessment.level > raw.level {
                stripped_assessment
            } else {
                raw
            }
        }
        ExtractedCommand::ShellWithArgs(s, args) => {
            let joined = format!("{s} {}", format_posix_argv(args));
            [
                ExtractedCommand::ShellString(joined),
                ExtractedCommand::Argv(shell_argv(s, args)),
            ]
            .iter()
            .fold(
                classify_extracted_command(&ExtractedCommand::ShellString(s.clone()), classifier),
                |best, view| {
                    let next = classify_extracted_command(view, classifier);
                    if next.level > best.level { next } else { best }
                },
            )
        }
        ExtractedCommand::Argv(argv) => {
            let raw = classifier.classify_argv(argv);
            let stripped_argv: Vec<String> = argv
                .iter()
                .map(|arg| strip_terminal_escapes_and_invisibles(arg, false))
                .collect();
            if stripped_argv == *argv {
                return raw;
            }
            let stripped_assessment = classifier.classify_argv(&stripped_argv);
            if stripped_assessment.level > raw.level {
                stripped_assessment
            } else {
                raw
            }
        }
    }
}

fn classify_target_path(path: &str, classifier: &RiskClassifier) -> RiskAssessment {
    let raw = classifier.classify_path_write(path);
    let stripped = strip_terminal_escapes_and_invisibles(path, false);
    if stripped == path {
        return raw;
    }
    let stripped_assessment = classifier.classify_path_write(&stripped);
    if stripped_assessment.level > raw.level {
        stripped_assessment
    } else {
        raw
    }
}

fn build_raw_summary(
    agent: HookAgent,
    event: &HookEventKind,
    extracted: &ExtractedPayload,
    redacted_cmd_display: Option<&str>,
) -> String {
    match (
        extracted.tool_name.as_deref(),
        extracted.explicit_summary.as_deref(),
        redacted_cmd_display,
        extracted.target_path.as_deref(),
    ) {
        (Some(tool), Some(desc), _, _) => format!("{tool}: {desc}"),
        (Some(tool), None, None, Some(path)) => format!("{tool} {path}"),
        (Some(tool), None, Some(cmd), _) => format!("{tool}: {cmd}"),
        (None, Some(desc), _, _) => desc.to_owned(),
        (None, None, Some(cmd), _) => cmd.to_owned(),
        (None, None, None, Some(path)) => format!("{} {path}", event.as_str()),
        (Some(tool), None, None, None) => format!("{} {tool}", event.as_str()),
        (None, None, None, None) => format!("{} {}", agent.as_str(), event.as_str()),
    }
}

fn build_redacted_command(
    extracted: &ExtractedPayload,
    redacted_cmd_display: Option<&str>,
    redactor: &Redactor,
    max_bytes: usize,
) -> String {
    match (redacted_cmd_display, extracted.target_path.as_deref()) {
        (Some(cmd), Some(path)) => {
            let safe_path = redact_and_sanitize_target_bracket(path, redactor);
            let safe_cmd_full = redactor.redact_and_sanitize(cmd, false, usize::MAX);
            let safe_cmd = safe_cmd_full.trim();
            let combined = if safe_cmd.is_empty() {
                format!("[target: {safe_path}]")
            } else {
                format!("[target: {safe_path}] {safe_cmd}")
            };
            truncate_utf8_bytes(&combined, max_bytes)
        }
        (Some(cmd), None) => redact_sanitize_and_bound_command(cmd, redactor, max_bytes),
        (None, Some(path)) => {
            let safe_path = redact_sanitize_and_bound_line(path, redactor, usize::MAX);
            let combined = match extracted.tool_name.as_deref() {
                Some(tool) => {
                    let safe_tool = redact_sanitize_and_bound_line(tool, redactor, usize::MAX);
                    format!("{safe_tool} {safe_path}")
                }
                None => safe_path,
            };
            truncate_utf8_bytes(&combined, max_bytes)
        }
        (None, None) => {
            let fallback = extracted
                .fallback_input
                .as_deref()
                .or(extracted.explicit_summary.as_deref())
                .or(extracted.tool_name.as_deref())
                .unwrap_or_default();
            redact_sanitize_and_bound_command(fallback, redactor, max_bytes)
        }
    }
}

/// Builds the notice line: conflicts, working folder and what is not shown. Empty when none apply.
///
/// It is always the first line of the command text and the start of the summary.
fn announcement(omissions: &Omissions, cut: bool, redactor: &Redactor) -> String {
    let clean =
        |raw: &str| escape_notice_openers(&redact_and_sanitize_target_bracket(raw, redactor));
    let label = |name: &str| {
        let safe = clean(name).replace(',', "?");
        if safe.is_empty() {
            "?".to_owned()
        } else if safe.len() > MAX_ANNOUNCED_NAME_BYTES {
            format!(
                "{}...",
                truncate_utf8_bytes(&safe, MAX_ANNOUNCED_NAME_BYTES)
            )
        } else {
            safe
        }
    };
    let mut parts = Vec::new();
    if !omissions.conflicting.is_empty() {
        let keys: Vec<&str> = omissions.conflicting.iter().map(|(key, _)| *key).collect();
        parts.push(format!("[conflicting: {}]", keys.join(", ")));
    }
    parts.extend(
        omissions
            .dirs
            .iter()
            .map(|dir| format!("[in: {}]", clean(dir))),
    );
    let mut names: Vec<String> = omissions
        .hidden
        .iter()
        .take(MAX_ANNOUNCED_NAMES)
        .map(|name| label(name))
        .collect();
    let more = omissions.hidden.len().saturating_sub(MAX_ANNOUNCED_NAMES);
    if more > 0 {
        names.push(format!("+{more} more"));
    }
    if cut {
        names.push("rest of text".to_owned());
    }
    if !names.is_empty() {
        parts.push(format!("[not shown: {}]", names.join(", ")));
    }
    parts.join(" ")
}

/// Bytes left for a text field once `notice` and its separator are reserved.
fn room_after(notice: &str) -> usize {
    let reserved = if notice.is_empty() {
        0
    } else {
        notice.len() + 1
    };
    MAX_PROTOCOL_TEXT_BYTES.saturating_sub(reserved)
}

fn combine_risk_reasons(
    agent: HookAgent,
    event: &HookEventKind,
    cmd_reason: Option<&str>,
    cmd_level: RiskLevel,
    path_reason: Option<&str>,
    path_level: RiskLevel,
) -> String {
    match (cmd_reason, path_reason) {
        (Some(cmd_r), Some(_)) if cmd_level > path_level => cmd_r.to_owned(),
        (Some(_), Some(path_r)) if path_level > cmd_level => path_r.to_owned(),
        (Some(cmd_r), Some(path_r)) if cmd_r != path_r => format!("{cmd_r}; {path_r}"),
        (Some(cmd_r), _) => cmd_r.to_owned(),
        (None, Some(path_r)) => path_r.to_owned(),
        (None, None) => format!(
            "{} {} requires user approval",
            agent.as_str(),
            event.as_str()
        ),
    }
}

fn current_unix_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| u64::try_from(dur.as_millis()).ok())
        .unwrap_or(0)
}
