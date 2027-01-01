use std::borrow::Cow;
use std::fmt;
use std::io::{self, Read};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ValueEnum;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use termoth_protocol::{
    ApprovalRiskLevel, HookDetail, HookDetailKind, HookEventNotice, MAX_APPROVAL_TIMEOUT_MS,
    MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES, PaneId, SubmitApprovalRequest,
};
use termoth_redact::{
    RedactError, Redactor, RiskAssessment, RiskClassifier, RiskLevel,
    is_unsafe_invisible_or_control, sha256_prefix4, strip_terminal_escapes_and_invisibles,
};

/// Hard upper bound on hook payload bytes read from stdin (1 MiB) to prevent OOM DoS.
pub const MAX_HOOK_STDIN_BYTES: usize = 1024 * 1024;

/// Default approval wait timeout in milliseconds when `--timeout-ms` is omitted (2 minutes).
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 120_000;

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
enum ExtractedCommand {
    ShellString(String),
    Argv(Vec<String>),
}

impl ExtractedCommand {
    fn raw_byte_len(&self) -> usize {
        match self {
            Self::ShellString(s) => s.len(),
            Self::Argv(args) => args.iter().map(String::len).sum(),
        }
    }

    const fn argc(&self) -> Option<usize> {
        match self {
            Self::ShellString(_) => None,
            Self::Argv(args) => Some(args.len()),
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
        }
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
    let redacted_command = build_redacted_command(
        &extracted,
        redacted_cmd_display.as_deref(),
        redactor,
        MAX_PROTOCOL_TEXT_BYTES,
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

    let cmd_assessment = extracted
        .command
        .as_ref()
        .map(|cmd| classify_extracted_command(cmd, classifier));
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
    let highest_level = cmd_level.max(path_level);

    let raw_reason = combine_risk_reasons(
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
    let summary = redact_sanitize_and_bound_line(&raw_summary, redactor, MAX_PROTOCOL_TEXT_BYTES);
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

    let tool_input_val = root
        .get("tool_input")
        .or_else(|| root.get("toolInput"))
        .or_else(|| root.get("input"));

    let mut command = None;
    let mut target_path = None;
    let mut explicit_summary = None;
    let mut fallback_input = None;

    if let Some(input_val) = tool_input_val {
        match input_val {
            Value::Object(input_map) => {
                command = first_command_value(
                    input_map,
                    &["command", "cmd", "script", "bash_command", "shell_command"],
                );
                target_path = first_non_empty_str(
                    input_map,
                    &[
                        "file_path",
                        "filePath",
                        "path",
                        "target_path",
                        "targetPath",
                        "filename",
                        "destination",
                    ],
                );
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

    if command.is_none() {
        command = first_command_value(
            root,
            &["command", "cmd", "script", "bash_command", "shell_command"],
        );
    }
    if target_path.is_none() {
        target_path = first_non_empty_str(
            root,
            &["file_path", "filePath", "path", "target_path", "targetPath"],
        );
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

    ExtractedPayload {
        json_event_name,
        tool_name,
        command,
        target_path,
        explicit_summary,
        fallback_input,
    }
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
    for key in keys {
        let Some(val) = map.get(*key) else {
            continue;
        };
        match val {
            Value::String(s) if !s.trim().is_empty() => {
                return Some(ExtractedCommand::ShellString(s.clone()));
            }
            Value::Array(items) => {
                if let Some(cmd) = extract_argv_command(items) {
                    return Some(cmd);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_argv_command(items: &[Value]) -> Option<ExtractedCommand> {
    let mut parts = Vec::with_capacity(items.len());
    let mut has_non_empty_string = false;

    for item in items {
        match item {
            Value::String(s) => {
                if !s.trim().is_empty() {
                    has_non_empty_string = true;
                }
                parts.push(s.clone());
            }
            Value::Number(n) => parts.push(n.to_string()),
            Value::Bool(b) => parts.push(b.to_string()),
            Value::Null | Value::Array(_) | Value::Object(_) => parts.push("<arg>".to_owned()),
        }
    }

    if !has_non_empty_string {
        return None;
    }
    Some(ExtractedCommand::Argv(parts))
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

/// Says what the summary of [`build_raw_summary`] holds, and names the tool.
pub(crate) fn hook_detail(raw_stdin: &[u8], redactor: &Redactor) -> Option<HookDetail> {
    let root: Value = serde_json::from_slice(raw_stdin).ok()?;
    let extracted = extract_fields(root.as_object()?);
    let kind = match (&extracted.explicit_summary, &extracted.command) {
        (Some(_), _) => HookDetailKind::Description,
        (None, Some(_)) => HookDetailKind::Command,
        (None, None) => HookDetailKind::Unknown,
    };
    let tool = extracted
        .tool_name
        .map(|tool| redact_sanitize_and_bound_line(&tool, redactor, MAX_PROTOCOL_TAG_BYTES));
    Some(HookDetail { kind, tool })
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
