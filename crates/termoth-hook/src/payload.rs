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
use termoth_redact::{RedactError, Redactor, RiskAssessment, RiskClassifier, RiskLevel};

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
    /// For structured `argv` arrays, each raw argument is redacted BEFORE POSIX shell quoting so
    /// escaping `'` as `'\''` cannot defeat secret patterns (such as single-quoted `API_KEY='...'`),
    /// then the formatted string is redacted again so cross-argument secrets (such as
    /// `["Authorization:", "Bearer", "<token>"]`) are also redacted.
    fn format_redacted_display(&self, redactor: &Redactor) -> String {
        match self {
            Self::ShellString(s) => redactor.redact(s).into_owned(),
            Self::Argv(args) => {
                let redacted_args: Vec<String> = args
                    .iter()
                    .map(|arg| redactor.redact(arg).into_owned())
                    .collect();
                let formatted = format_posix_argv(&redacted_args);
                redactor.redact(&formatted).into_owned()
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
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input.get(..end).unwrap_or_default().to_owned()
}

const fn is_bidi_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{061C}'
    )
}

/// Sanitizes text into a clean single line free of C0/C1 control characters, Unicode BiDi format
/// characters, and escape sequences.
#[must_use]
pub(crate) fn sanitize_single_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_was_space = false;

    for ch in input.chars() {
        if matches!(ch, '\r' | '\n' | '\t' | ' ') {
            if !last_was_space && !out.is_empty() {
                out.push(' ');
                last_was_space = true;
            }
        } else if ch.is_control() || is_bidi_format_char(ch) {
            out.push('?');
            last_was_space = false;
        } else {
            out.push(ch);
            last_was_space = false;
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Sanitizes a command preview while preserving `\n` and `\t` for multiline commands, replacing
/// escape sequences, C0/C1 control characters, and Unicode BiDi format characters with `?`.
fn sanitize_command_text(input: &str) -> String {
    input
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\t' {
                ch
            } else if ch == '\r' {
                ' '
            } else if ch.is_control() || is_bidi_format_char(ch) {
                '?'
            } else {
                ch
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Redacts, single-line sanitizes, and UTF-8 truncates text AFTER redaction so secrets spanning a
/// truncation boundary are never partially exposed.
#[must_use]
pub(crate) fn redact_sanitize_and_bound_line(
    input: &str,
    redactor: &Redactor,
    max_bytes: usize,
) -> String {
    let redacted = redactor.redact(input);
    let sanitized = sanitize_single_line(redacted.as_ref());
    truncate_utf8_bytes(&sanitized, max_bytes)
}

/// Redacts secrets in a target path and sanitizes it for single-line embedding inside a
/// `[target: ...]` prefix, replacing unredacted `]` characters so untrusted paths cannot break out
/// of or visually spoof the prefix while preserving emitted `[REDACTED:...]` tags.
fn redact_and_sanitize_target_bracket(path: &str, redactor: &Redactor) -> String {
    let report = redactor.redact_with_report(path);
    if report.findings.is_empty() {
        return sanitize_single_line(path).replace(']', "?");
    }

    let mut out = String::with_capacity(report.text.len());
    let mut cursor = 0usize;
    for finding in &report.findings {
        if finding.byte_range.start < cursor || finding.byte_range.end > path.len() {
            continue;
        }
        if let Some(plain) = path.get(cursor..finding.byte_range.start) {
            let sanitized = sanitize_single_line(plain).replace(']', "?");
            if !sanitized.is_empty() {
                if !out.is_empty()
                    && !out.ends_with(' ')
                    && plain.chars().next().is_some_and(char::is_whitespace)
                {
                    out.push(' ');
                }
                out.push_str(&sanitized);
                if plain.chars().last().is_some_and(char::is_whitespace) {
                    out.push(' ');
                }
            } else if !plain.is_empty() && !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        }
        out.push_str("[REDACTED:");
        out.push_str(&finding.kind);
        out.push(':');
        out.push_str(&finding.hash_prefix);
        out.push(']');
        cursor = finding.byte_range.end;
    }
    if let Some(tail) = path.get(cursor..) {
        let sanitized = sanitize_single_line(tail).replace(']', "?");
        if !sanitized.is_empty() {
            if !out.is_empty()
                && !out.ends_with(' ')
                && tail.chars().next().is_some_and(char::is_whitespace)
            {
                out.push(' ');
            }
            out.push_str(&sanitized);
        }
    }
    out.trim().to_owned()
}

fn redact_sanitize_and_bound_command(input: &str, redactor: &Redactor, max_bytes: usize) -> String {
    let redacted = redactor.redact(input);
    let sanitized = sanitize_command_text(redacted.as_ref());
    truncate_utf8_bytes(&sanitized, max_bytes)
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
    let raw_command = build_raw_command(&extracted, redacted_cmd_display.as_deref(), redactor);

    if !event.requires_approval() {
        let notice = pane_id.map(|pane_id| {
            let raw_hook_name = format!("{}:{}", agent.as_str(), event.as_str());
            let hook_name =
                redact_sanitize_and_bound_line(&raw_hook_name, redactor, MAX_PROTOCOL_TAG_BYTES);
            let detail_source = if raw_summary.is_empty() {
                raw_command.as_str()
            } else {
                raw_summary.as_str()
            };
            let detail =
                redact_sanitize_and_bound_line(detail_source, redactor, MAX_PROTOCOL_TEXT_BYTES);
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
        .map(|path| classifier.classify_path_write(path));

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
    let redacted_command =
        redact_sanitize_and_bound_command(&raw_command, redactor, MAX_PROTOCOL_TEXT_BYTES);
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
        ExtractedCommand::ShellString(s) => classifier.classify_command(s),
        ExtractedCommand::Argv(argv) => classifier.classify_argv(argv),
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

fn build_raw_command(
    extracted: &ExtractedPayload,
    redacted_cmd_display: Option<&str>,
    redactor: &Redactor,
) -> String {
    match (redacted_cmd_display, extracted.target_path.as_deref()) {
        (Some(cmd), Some(path)) => {
            let safe_path = redact_and_sanitize_target_bracket(path, redactor);
            format!("[target: {safe_path}] {cmd}")
        }
        (Some(cmd), None) => cmd.to_owned(),
        (None, Some(path)) => {
            let safe_path = sanitize_single_line(redactor.redact(path).as_ref());
            match extracted.tool_name.as_deref() {
                Some(tool) => format!("{tool} {safe_path}"),
                None => safe_path,
            }
        }
        (None, None) => {
            if let Some(fallback) = extracted.fallback_input.as_deref() {
                return fallback.to_owned();
            }
            if let Some(summary) = extracted.explicit_summary.as_deref() {
                return summary.to_owned();
            }
            extracted.tool_name.clone().unwrap_or_default()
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
