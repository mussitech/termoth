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

/// Extracted command preserving structured `argv` when supplied as a JSON string array.
struct ExtractedCommand {
    display: String,
    argv: Option<Vec<String>>,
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
                &self.command.as_ref().map(|cmd| cmd.display.len()),
            )
            .field(
                "command_argc",
                &self
                    .command
                    .as_ref()
                    .and_then(|cmd| cmd.argv.as_ref().map(Vec::len)),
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

    let raw_summary = build_raw_summary(agent, &event, &extracted);
    let raw_command = build_raw_command(&extracted);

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
                command = Some(ExtractedCommand {
                    display: s.clone(),
                    argv: None,
                });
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
                return Some(ExtractedCommand {
                    display: s.clone(),
                    argv: None,
                });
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
    let parts: Vec<String> = items
        .iter()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect();
    if !parts.iter().any(|part| !part.trim().is_empty()) {
        return None;
    }
    let display = format_posix_argv(&parts);
    Some(ExtractedCommand {
        display,
        argv: Some(parts),
    })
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
    let mut best = classifier.classify_command(&command.display);
    if let Some(argv) = command.argv.as_deref() {
        for inline_script in extract_argv_inline_scripts(argv) {
            let inline_assessment = classifier.classify_command(&inline_script);
            merge_risk_assessment(&mut best, inline_assessment);
        }
    }
    best
}

fn merge_risk_assessment(target: &mut RiskAssessment, other: RiskAssessment) {
    if other.level > target.level {
        target.level = other.level;
    }
    for finding in other.findings {
        if !target.findings.contains(&finding) {
            target.findings.push(finding);
        }
    }
}

fn is_env_assignment_token(token: &str) -> bool {
    let Some((name, _value)) = token.split_once('=') else {
        return false;
    };
    name.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn argv_command_basename(token: &str) -> String {
    let unescaped = if !token.contains('/') && !token.contains(':') && !token.starts_with(r"\\") {
        token.strip_prefix('\\').unwrap_or(token)
    } else {
        token
    };
    let last = unescaped.rsplit(['/', '\\']).next().unwrap_or(unescaped);
    let lower = last.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

fn skip_argv_wrapper_flags(
    argv: &[String],
    mut idx: usize,
    value_flags: &[&str],
    skip_env: bool,
) -> usize {
    while let Some(tok) = argv.get(idx) {
        if tok == "--" {
            return idx + 1;
        }
        if value_flags.contains(&tok.as_str()) {
            idx += 2;
        } else if tok.starts_with('-') || (skip_env && is_env_assignment_token(tok)) {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

fn resolve_argv_shell(argv: &[String]) -> Option<(String, &[String])> {
    let mut idx = 0usize;
    while let Some(tok) = argv.get(idx) {
        let base = argv_command_basename(tok);
        match base.as_str() {
            "sudo" | "doas" => {
                idx = skip_argv_wrapper_flags(
                    argv,
                    idx + 1,
                    &["-u", "-g", "-h", "-p", "-C", "-r", "-t"],
                    false,
                );
            }
            "env" => {
                idx = skip_argv_wrapper_flags(argv, idx + 1, &["-u", "-C", "-S"], true);
            }
            "command" | "nohup" | "time" => {
                idx = skip_argv_wrapper_flags(argv, idx + 1, &[], false);
            }
            "nice" => {
                idx = skip_argv_wrapper_flags(argv, idx + 1, &["-n"], false);
            }
            "xargs" => {
                idx = skip_argv_wrapper_flags(
                    argv,
                    idx + 1,
                    &["-I", "-L", "-n", "-P", "-d", "-E", "-s", "-a"],
                    false,
                );
            }
            _ => return Some((base, argv.get(idx + 1..).unwrap_or_default())),
        }
    }
    None
}

fn extract_argv_inline_scripts(argv: &[String]) -> Vec<String> {
    let Some((shell, args)) = resolve_argv_shell(argv) else {
        return Vec::new();
    };
    let mut scripts = Vec::new();
    match shell.as_str() {
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" => {
            extract_posix_shell_inline_scripts(args, &mut scripts);
        }
        "fish" => extract_fish_inline_scripts(args, &mut scripts),
        "pwsh" | "powershell" => extract_powershell_inline_scripts(args, &mut scripts),
        "cmd" => extract_cmd_inline_scripts(args, &mut scripts),
        _ => {}
    }
    scripts
}

fn extract_posix_shell_inline_scripts(args: &[String], scripts: &mut Vec<String>) {
    let mut saw_c_flag = false;
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            if saw_c_flag
                && let Some(script) = args.get(i + 1)
                && !script.trim().is_empty()
            {
                scripts.push(script.clone());
            }
            break;
        }
        if let Some(script) = arg.strip_prefix("--command=") {
            if !script.trim().is_empty() {
                scripts.push(script.to_owned());
            }
            i += 1;
            continue;
        }
        if arg == "--command" {
            if let Some(script) = args.get(i + 1)
                && !script.trim().is_empty()
            {
                scripts.push(script.clone());
            }
            break;
        }
        if matches!(
            arg.as_str(),
            "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with("--") {
            i += 1;
            continue;
        }
        if let Some(short) = arg.strip_prefix('-')
            && !short.is_empty()
        {
            if short.bytes().any(|b| b == b'c') {
                saw_c_flag = true;
            }
            if short.ends_with('o') || short.ends_with('O') {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if arg.starts_with('+') && arg.len() > 1 {
            i += 1;
            continue;
        }
        if saw_c_flag && !arg.trim().is_empty() {
            scripts.push(arg.clone());
        }
        break;
    }
}

fn extract_fish_inline_scripts(args: &[String], scripts: &mut Vec<String>) {
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            break;
        }
        if let Some(script) = arg
            .strip_prefix("--command=")
            .or_else(|| arg.strip_prefix("--init-command="))
        {
            if !script.trim().is_empty() {
                scripts.push(script.to_owned());
            }
            i += 1;
            continue;
        }
        if matches!(arg.as_str(), "--command" | "--init-command") {
            if let Some(script) = args.get(i + 1)
                && !script.trim().is_empty()
            {
                scripts.push(script.clone());
            }
            i += 2;
            continue;
        }
        if let Some(short) = arg.strip_prefix('-')
            && !short.starts_with('-')
            && !short.is_empty()
        {
            if short.bytes().any(|b| b == b'c' || b == b'C') {
                if let Some(script) = args.get(i + 1)
                    && !script.trim().is_empty()
                {
                    scripts.push(script.clone());
                }
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if arg.starts_with("--") {
            i += 1;
            continue;
        }
        break;
    }
}

fn extract_powershell_inline_scripts(args: &[String], scripts: &mut Vec<String>) {
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            break;
        }
        let Some(flag_body) = arg
            .strip_prefix("--")
            .or_else(|| arg.strip_prefix('-'))
            .or_else(|| arg.strip_prefix('/'))
        else {
            break;
        };
        let (flag_name, inline_val) = match flag_body.split_once([':', '=']) {
            Some((name, val)) => (name, Some(val)),
            None => (flag_body, None),
        };
        let lower = flag_name.to_ascii_lowercase();

        if matches!(
            lower.as_str(),
            "c" | "cmd" | "com" | "comm" | "comma" | "comman" | "command"
        ) {
            if let Some(val) = inline_val {
                if !val.trim().is_empty() {
                    scripts.push(val.to_owned());
                }
                if let Some(rest) = args.get(i + 1..)
                    && !rest.is_empty()
                {
                    scripts.push(format!("{val} {}", rest.join(" ")));
                }
            } else if let Some(rest) = args.get(i + 1..) {
                if let Some(first) = rest.first()
                    && !first.trim().is_empty()
                {
                    scripts.push(first.clone());
                }
                if rest.len() > 1 {
                    scripts.push(rest.join(" "));
                }
            }
            break;
        }

        if matches!(
            lower.as_str(),
            "e" | "ec"
                | "en"
                | "enc"
                | "enco"
                | "encod"
                | "encode"
                | "encoded"
                | "encodedc"
                | "encodedco"
                | "encodedcom"
                | "encodedcomm"
                | "encodedcomma"
                | "encodedcomman"
                | "encodedcommand"
        ) {
            let encoded = inline_val.or_else(|| args.get(i + 1).map(String::as_str));
            if let Some(raw) = encoded
                && !raw.trim().is_empty()
            {
                scripts.push(raw.to_owned());
                scripts.extend(decode_powershell_encoded_command(raw));
            }
            break;
        }

        if matches!(lower.as_str(), "f" | "fi" | "fil" | "file") {
            break;
        }

        if inline_val.is_none()
            && matches!(
                lower.as_str(),
                "ep" | "executionpolicy"
                    | "wd"
                    | "workingdirectory"
                    | "configurationname"
                    | "if"
                    | "inputformat"
                    | "of"
                    | "outputformat"
                    | "w"
                    | "windowstyle"
                    | "settingsfile"
                    | "custompipename"
                    | "v"
                    | "version"
            )
        {
            i += 2;
            continue;
        }

        i += 1;
    }
}

fn push_cmd_script_candidate(raw: &str, scripts: &mut Vec<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    scripts.push(trimmed.to_owned());
    if let Some(unquoted) = trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        let inner = unquoted.trim();
        if !inner.is_empty() {
            scripts.push(inner.to_owned());
        }
    }
}

fn extract_cmd_inline_scripts(args: &[String], scripts: &mut Vec<String>) {
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        let lower = arg.to_ascii_lowercase();
        if lower == "/c" || lower == "/k" {
            if let Some(rest) = args.get(i + 1..) {
                if let Some(first) = rest.first() {
                    push_cmd_script_candidate(first, scripts);
                }
                if rest.len() > 1 {
                    push_cmd_script_candidate(&rest.join(" "), scripts);
                }
            }
            break;
        }
        if (lower.starts_with("/c") || lower.starts_with("/k"))
            && let Some(inline_head) = arg.get(2..)
            && !inline_head.trim().is_empty()
        {
            push_cmd_script_candidate(inline_head, scripts);
            if let Some(rest) = args.get(i + 1..)
                && !rest.is_empty()
            {
                push_cmd_script_candidate(&format!("{inline_head} {}", rest.join(" ")), scripts);
            }
            break;
        }
        if arg.starts_with('/') {
            i += 1;
            continue;
        }
        break;
    }
}

fn decode_base64_char(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() || cleaned.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3 + 3);
    let mut chunks = cleaned.chunks_exact(4);
    let mut saw_pad = false;
    for chunk in &mut chunks {
        if saw_pad {
            return None;
        }
        let a = decode_base64_char(*chunk.first()?)?;
        let b = decode_base64_char(*chunk.get(1)?)?;
        let c_raw = *chunk.get(2)?;
        let d_raw = *chunk.get(3)?;
        if c_raw == b'=' {
            if d_raw != b'=' {
                return None;
            }
            out.push((a << 2) | (b >> 4));
            saw_pad = true;
        } else if d_raw == b'=' {
            let c = decode_base64_char(c_raw)?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            saw_pad = true;
        } else {
            let c = decode_base64_char(c_raw)?;
            let d = decode_base64_char(d_raw)?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        if saw_pad {
            return None;
        }
        let a = decode_base64_char(*rem.first()?)?;
        let b = decode_base64_char(*rem.get(1)?)?;
        out.push((a << 2) | (b >> 4));
        if let Some(&c_raw) = rem.get(2) {
            let c = decode_base64_char(c_raw)?;
            out.push((b << 4) | (c >> 2));
        }
    }
    Some(out)
}

fn decode_powershell_encoded_command(encoded: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(bytes) = decode_base64(encoded) else {
        return out;
    };
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .filter_map(|pair| {
                let lo = *pair.first()?;
                let hi = *pair.get(1)?;
                Some(u16::from_le_bytes([lo, hi]))
            })
            .collect();
        if let Ok(utf16) = String::from_utf16(&units) {
            let trimmed = utf16.trim_start_matches('\u{feff}').trim();
            if !trimmed.is_empty() && !trimmed.contains('\0') {
                out.push(trimmed.to_owned());
            }
        }
    }
    if !bytes.contains(&0)
        && let Ok(utf8) = std::str::from_utf8(&bytes)
    {
        let trimmed = utf8.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn build_raw_summary(
    agent: HookAgent,
    event: &HookEventKind,
    extracted: &ExtractedPayload,
) -> String {
    match (
        extracted.tool_name.as_deref(),
        extracted.explicit_summary.as_deref(),
        extracted.command.as_ref().map(|cmd| cmd.display.as_str()),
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

fn build_raw_command(extracted: &ExtractedPayload) -> String {
    match (
        extracted.command.as_ref().map(|cmd| cmd.display.as_str()),
        extracted.target_path.as_deref(),
    ) {
        (Some(cmd), Some(path)) => format!("{cmd} [target: {path}]"),
        (Some(cmd), None) => cmd.to_owned(),
        (None, Some(path)) => match extracted.tool_name.as_deref() {
            Some(tool) => format!("{tool} {path}"),
            None => path.to_owned(),
        },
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
