use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::io::{self, Read};
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::ValueEnum;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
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

use crate::context::{file_path_key, is_file_field};
use crate::exact::EVENT_KEYS;

/// Hard upper bound on hook payload bytes read from stdin (1 MiB) to prevent OOM DoS.
pub const MAX_HOOK_STDIN_BYTES: usize = 1024 * 1024;

/// Default approval wait timeout in milliseconds when `--timeout-ms` is omitted (2 minutes).
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 120_000;
/// The wait for `agy`, which stops a hook after 30 s by default and then runs the tool.
const AGY_HOOK_TIMEOUT_MS: u64 = 25_000;

pub(crate) const COMMAND_KEYS: [&str; 5] =
    ["command", "cmd", "script", "bash_command", "shell_command"];
const PATH_KEYS: [&str; 8] = [
    "file_path",
    "filePath",
    "path",
    "target_path",
    "targetPath",
    "filename",
    "destination",
    // Antigravity's.
    "Path",
];
/// Root-level path keys; the other [`PATH_KEYS`] are only read inside the tool input.
const ROOT_PATH_KEY_COUNT: usize = 5;
pub(crate) const INPUT_KEYS: [&str; 3] = ["tool_input", "toolInput", "input"];
/// Keys whose values are arguments of the command and are displayed and classified with it.
pub(crate) const ARG_KEYS: [&str; 7] = [
    "args",
    "argv",
    "arguments",
    "command_args",
    "commandArgs",
    "cmd_args",
    "script_args",
];
/// Fields of one group of built-in agent tools that never change what runs or where it writes.
/// Any other undisplayed field is shown after the target if [`is_shown_option`] allows it, and else
/// announced, raising the risk as [`field_effect`] decides.
struct KnownTool {
    names: &'static [&'static str],
    /// Search, read and permission-prompt options: not shown and not announced.
    options: &'static [&'static str],
    /// Like `options`, only while the value is a number or a boolean.
    switches: &'static [&'static str],
    /// Only searches or reads: its options are not quiet once the call carries a command.
    read_only: bool,
}
const KNOWN_TOOLS: [KnownTool; 5] = [
    KnownTool {
        names: &[
            "Bash",
            "PowerShell",
            "Monitor",
            "shell",
            "local_shell",
            "shell_command",
            "exec_command",
            "apply_patch",
            "run_command",
        ],
        options: &[],
        switches: &["persistent", "tty", "login"],
        read_only: false,
    },
    KnownTool {
        names: &["Read"],
        options: &["pages"],
        switches: &["allow_large"],
        read_only: true,
    },
    KnownTool {
        names: &["Grep", "Glob"],
        options: &["output_mode"],
        switches: &[
            "-n",
            "-i",
            "-o",
            "-A",
            "-B",
            "-C",
            "context",
            "head_limit",
            "multiline",
        ],
        read_only: true,
    },
    KnownTool {
        names: &["LS"],
        options: &["ignore"],
        switches: &[],
        read_only: true,
    },
    KnownTool {
        names: &[
            "Write",
            "Edit",
            "MultiEdit",
            "NotebookEdit",
            "write_file",
            "edit_file",
            "write_to_file",
            "replace_file_content",
            "multi_replace_file_content",
        ],
        options: &["CodeMarkupLanguage", "TargetLintErrorIds"],
        switches: &[],
        read_only: false,
    },
];
/// What a file tool writes: announced, without raising risk if there is a path and no command.
const BULK_KEYS: [&str; 16] = [
    "content",
    "contents",
    "old_string",
    "new_string",
    "oldString",
    "newString",
    "replace_all",
    "edits",
    // Antigravity's.
    "Content",
    "Target",
    "Replacement",
    "new_source",
    "CodeContent",
    "ReplacementContent",
    "TargetContent",
    "ReplacementChunks",
];
/// Parts of a key, folded, whose value is never shown as an option.
const SECRET_KEY_PARTS: [&str; 17] = [
    "passcode",
    "cookie",
    "signingkey",
    "encryptionkey",
    "sshkey",
    "passphrase",
    "password",
    "passwd",
    "pwd",
    "credential",
    "token",
    "secret",
    "apikey",
    "accesskey",
    "privatekey",
    "authorization",
    "bearer",
];
/// Names of a secret that count only as a whole word of a key, unlike in `mapping` or `author`.
const SECRET_KEY_WORDS: [&str; 13] = [
    "pass",
    "pin",
    "pincode",
    "otp",
    "totp",
    "mfa",
    "cvv",
    "cvc",
    "auth",
    "oauth",
    "jwt",
    "session",
    "sessionid",
];
/// Keys, folded, that select the files read: shown at any length and rated with their braces.
const FILTER_KEYS: [&str; 6] = [
    "glob",
    "globpattern",
    "include",
    "includepattern",
    "filepattern",
    "fileglob",
];
/// Longest glob, and most alternatives, whose brace group is written out. Both bound the work per
/// input byte.
const MAX_BRACE_GLOB_BYTES: usize = 256;
const MAX_BRACE_ALTERNATIVES: usize = 32;
/// Last words of a key that holds prose, which is never shown as an option or rated as a path.
const PROSE_WORDS: [&str; 10] = [
    "message",
    "body",
    "text",
    "comment",
    "description",
    "content",
    "contents",
    "prompt",
    "title",
    "summary",
];
/// Text about a call: quiet when it is the summary's own text, else announced for a known tool.
pub(crate) const TEXT_KEYS: [&str; 7] = [
    "description",
    "summary",
    "title",
    "message",
    "justification",
    "toolAction",
    "toolSummary",
];
/// Bounds on waiting and output, quiet for any tool while the value is a number or a boolean.
pub(crate) const SCALAR_KEYS: [&str; 8] = [
    "timeout",
    "timeout_ms",
    "run_in_background",
    "yield_time_ms",
    "max_output_tokens",
    "offset",
    "limit",
    "WaitMsBeforeAsync",
];
/// Search terms, shown at any length after the target of a call without a command.
const SEARCH_KEYS: [&str; 2] = ["pattern", "query"];
/// Parts of a key that names content, something to run, a path or more rights, whose string is never an option.
const GUARDED_KEY_PARTS: [&str; 16] = [
    "path",
    "file",
    "dir",
    "dest",
    "content",
    "body",
    "text",
    "data",
    "code",
    "script",
    "shell",
    "string",
    "value",
    "sandbox",
    "permission",
    "sudo",
];
/// `shell` values that name a standard shell.
pub(crate) const STANDARD_SHELLS: [&str; 21] = [
    "bash",
    "zsh",
    "sh",
    "fish",
    "pwsh",
    "powershell",
    "pwsh.exe",
    "powershell.exe",
    "cmd.exe",
    "/bin/bash",
    "/bin/zsh",
    "/bin/sh",
    "/bin/fish",
    "/usr/bin/bash",
    "/usr/bin/zsh",
    "/usr/bin/fish",
    "/usr/local/bin/fish",
    "/opt/homebrew/bin/fish",
    r"C:\Program Files\PowerShell\7\pwsh.exe",
    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
    r"C:\Windows\System32\cmd.exe",
];
/// Root keys that describe the hook call itself. In the flat shape, where the command sits at the
/// root, every other root key is a field of the call.
/// Accepted limit: a rare shape, such as root fields beside an empty input, may hide one unannounced.
pub(crate) const ENVELOPE_KEYS: [&str; 18] = [
    "hook_event_name",
    "hookEventName",
    "event",
    "tool_name",
    "toolName",
    "tool",
    "toolCall",
    "tool_call",
    "session_id",
    "sessionId",
    "transcript_path",
    "cwd",
    "permission_mode",
    "tool_use_id",
    "turn_id",
    "model",
    "notification",
    "stop_reason",
];
/// Working folder keys, compared without case, `_` or `-`.
pub(crate) const DIR_KEYS: [&str; 4] = ["cwd", "workdir", "workingdir", "workingdirectory"];
const MAX_SHOWN_DIRS: usize = 2;
const MAX_SHOWN_DIR_BYTES: usize = 200;
/// Folder bytes kept in the one-line summary, from the end, so the command stays in view.
const MAX_SUMMARY_DIR_BYTES: usize = 40;
const MAX_SHOWN_CONFLICTS: usize = 3;
/// `CommandLine` values rated one by one. Past it the request is only raised, to keep cost linear.
const MAX_RATED_COMMAND_LINES: usize = 32;
/// Bytes of command rated for one payload, so that the time to rate it does not grow with the number
/// of commands that repeat its arguments. What is likeliest to run is rated first and in full,
/// whatever its size; past the budget the rest leaves the request not fully checked.
const MAX_RATED_BYTES: usize = 4 * MAX_HOOK_STDIN_BYTES;
/// Bytes that one reading may copy into further commands or paths: arguments appended to conflicting
/// commands, and brace groups written out. Past it the request is not fully checked.
const MAX_COPIED_BYTES: usize = MAX_HOOK_STDIN_BYTES;
/// Openers of the notice line after `[`, without whitespace. Untrusted text has them escaped, so an
/// unescaped one is Termoth's.
const NOTICE_OPENERS: [&str; 3] = ["conflicting:", "in:", "notshown:"];
const MAX_ANNOUNCED_NAMES: usize = 6;
/// Announced when the shown text loses control, bidirectional or invisible characters.
const HIDDEN_CHARACTERS: &str = "hidden characters";
/// Announced when any text of what runs was redacted: what is hidden is never judged.
const HIDDEN_COMMAND_TEXT: &str =
    "hidden text that may contain another command - read the exact command";
/// Announced when a lone UTF-16 surrogate, which no text can hold, was replaced to read the request.
const ALTERED_TEXT: &str = "altered text: broken characters replaced";
/// Announced when a file filter or a command value was too complex or too many to be rated.
const NOT_CHECKED: &str = "filter or command not fully checked";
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
    /// How long to wait for an answer when no timeout is given: it must end before the agent
    /// stops the hook. Claude Code and Codex give 600 s by default.
    #[must_use]
    pub const fn default_timeout_ms(self) -> u64 {
        match self {
            Self::Agy => AGY_HOOK_TIMEOUT_MS,
            Self::Claude | Self::Codex | Self::Generic => DEFAULT_HOOK_TIMEOUT_MS,
        }
    }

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

impl ArgTail {
    /// Its bytes, with one for each word.
    fn byte_len(&self) -> usize {
        match self {
            Self::Text(text) => text.len() + 1,
            Self::List(list) => list.iter().map(|word| word.len() + 1).sum(),
        }
    }
}

impl ExtractedCommand {
    /// What rating it takes from [`MAX_RATED_BYTES`]. A command with separate arguments is rated
    /// both as text and as words.
    fn rating_cost(&self) -> usize {
        let bytes: usize = self.words().map(|word| word.len() + 1).sum();
        match self {
            Self::ShellString(_) | Self::Argv(_) => bytes,
            Self::ShellWithArgs(..) => bytes.saturating_mul(2),
        }
    }

    fn raw_byte_len(&self) -> usize {
        match self {
            Self::ShellString(s) => s.len(),
            Self::Argv(args) => args.iter().map(String::len).sum(),
            Self::ShellWithArgs(s, args) => s.len() + args.iter().map(String::len).sum::<usize>(),
        }
    }

    /// Every string of the command.
    fn words(&self) -> impl Iterator<Item = &String> {
        let (first, rest): (Option<&String>, &[String]) = match self {
            Self::ShellString(s) => (Some(s), &[]),
            Self::Argv(args) => (None, args),
            Self::ShellWithArgs(s, args) => (Some(s), args),
        };
        first.into_iter().chain(rest)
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

    /// The display of a command that nothing was redacted or sanitized from.
    fn unchanged_display(&self) -> String {
        match self {
            Self::ShellString(s) => s.clone(),
            Self::Argv(args) => format_posix_argv(args),
            Self::ShellWithArgs(s, args) => format!("{s} {}", format_posix_argv(args)),
        }
    }

    /// The argv joined with spaces, as a shell would read it.
    fn spaced(&self) -> Option<Self> {
        match self {
            Self::ShellString(_) => None,
            Self::Argv(args) => Some(Self::ShellString(args.join(" "))),
            Self::ShellWithArgs(s, args) => Some(Self::ShellString(shell_argv(s, args).join(" "))),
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
    /// Working folders to display, other than the request's own, each with its field name.
    dirs: Vec<(String, String)>,
    /// Raw names of fields whose values are not displayed.
    hidden: Vec<String>,
    /// Names of `hidden` fields with a blank value, which the notice lists last.
    blank: HashSet<String>,
    /// Set when the shown text loses a hidden character. Not a name in `hidden`, where a field of
    /// the same name would read as it.
    hidden_characters: bool,
    /// Set when something of what runs is shown with a redaction marker.
    hidden_command_text: bool,
    /// Set when a field that could change what runs is named in `hidden`.
    hidden_raises: bool,
    /// Set when a part of the request could not be rated.
    not_checked: bool,
    /// Set when the request could only be read with some of its characters replaced.
    altered_text: bool,
    /// Set when the summary is an argument of a tool that is not a known one, so its text is what
    /// runs.
    summary_is_argument: bool,
    /// Other views of what runs, rated and never shown: space-joined commands with separately
    /// supplied arguments, and a whole input before redaction. `true` marks a view of the primary
    /// command or of the whole input, which is rated whatever the budget.
    rated: Vec<(bool, ExtractedCommand)>,
    /// `key=value` options displayed after the target of a call without a command.
    shown: Vec<String>,
    /// Values rated as a path, shown or not: prose, search terms and file filters are left out.
    shown_values: Vec<String>,
    /// File filters of the tool input, which select the files read: rated as paths.
    filters: Vec<String>,
}

impl Omissions {
    fn hide(&mut self, name: impl Into<String>) {
        self.hidden.push(name.into());
        self.hidden_raises = true;
    }

    /// The one decision to raise an ask for what it does not present plainly. Each condition here
    /// also writes its part of the notice line, in [`announcement`], so neither comes alone.
    fn raises_risk(&self) -> bool {
        self.hidden_raises
            || self.hidden_characters
            || self.hidden_command_text
            || self.not_checked
            || self.altered_text
            || !self.conflicting.is_empty()
            || self.dirs.len() > 1
    }
}

/// Unredacted fields extracted from hook stdin JSON prior to redaction and classification.
///
/// Custom [`fmt::Debug`] emits only byte lengths and argument counts so raw secrets can never
/// leak in diagnostics.
struct ExtractedPayload<'a> {
    /// The `CommandLine` values to rate, when they were read as commands.
    command_lines: Option<CommandLines<'a>>,
    json_event_name: Option<String>,
    tool_name: Option<String>,
    command: Option<ExtractedCommand>,
    /// `command` is the text or list input of a tool that is not a shell, so it may not be one.
    command_unconfirmed: bool,
    /// The command without separately supplied arguments.
    bare_command: Option<ExtractedCommand>,
    target_path: Option<String>,
    explicit_summary: Option<String>,
    /// The whole tool input, displayed when it holds neither a command nor a path.
    fallback_input: Option<Value>,
    omissions: Omissions,
    /// The request has a `CommandLine` field, in any place.
    has_command_line: bool,
    /// The command is the value of a `CommandLine` field.
    command_line_promoted: bool,
}

impl fmt::Debug for ExtractedPayload<'_> {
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
            .field("has_fallback_input", &self.fallback_input.is_some())
            .field("conflicting_count", &self.omissions.conflicting.len())
            .field("hidden_count", &self.omissions.hidden.len())
            .finish()
    }
}

/// Reads raw hook bytes from `reader`, keeping at most `max_bytes + 1`: a result longer than
/// `max_bytes` is a payload over the limit. The rest is read and dropped, so the agent's write does
/// not fail before it reads the answer.
pub fn read_bounded_stdin<R: Read>(
    mut reader: R,
    max_bytes: usize,
) -> Result<Vec<u8>, HookPayloadError> {
    let failed = |err: io::Error| HookPayloadError::StdinIo(err.kind());
    let cap = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let mut buf = Vec::new();
    reader
        .by_ref()
        .take(cap.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(failed)?;
    io::copy(&mut reader, &mut io::sink()).map_err(failed)?;
    Ok(buf)
}

/// `raw` with the `\u` escape of each lone surrogate replaced by that of U+FFFD, which is as long
/// and is seen where it stands. `None` when there is none.
fn mend_surrogates(raw: &[u8]) -> Option<Vec<u8>> {
    let unit = |at: usize| {
        let escape = raw.get(at..at + 6)?.strip_prefix(b"\\u")?;
        u16::from_str_radix(std::str::from_utf8(escape).ok()?, 16).ok()
    };
    let mut mended = None;
    let mut at = 0;
    while let Some(&byte) = raw.get(at) {
        if byte != b'\\' {
            at += 1;
            continue;
        }
        at += match unit(at) {
            Some(0xD800..=0xDBFF) if matches!(unit(at + 6), Some(0xDC00..=0xDFFF)) => 12,
            Some(0xD800..=0xDFFF) => {
                let copy = mended.get_or_insert_with(|| raw.to_vec());
                if let Some(escape) = copy.get_mut(at..at + 6) {
                    escape.copy_from_slice(b"\\ufffd");
                }
                6
            }
            Some(_) => 6,
            // Another escape: its second byte starts none.
            None => 2,
        };
    }
    mended
}

/// The event named at the root of a payload that may not parse, as far as its bytes go. An ask
/// wins over another name, so that a repeated key cannot turn an ask into no ask.
pub(crate) fn sniff_event(raw: &[u8]) -> Option<HookEventKind> {
    const KEYS: [&[u8]; 3] = [b"hook_event_name", b"hookEventName", b"event"];
    // A key or name written with an escape reads as the parser reads it.
    let decoded = |quoted: &[u8], text: &[u8]| {
        text.contains(&b'\\')
            .then(|| serde_json::from_slice::<String>(quoted).ok())
            .flatten()
            .map_or_else(|| text.to_vec(), String::into_bytes)
    };
    let mut found: Option<HookEventKind> = None;
    let mut depth = 0usize;
    // The last two strings and what stood between them, at the root.
    let mut key: Vec<u8> = Vec::new();
    let mut after_colon = false;
    let mut at = 0;
    while let Some(&byte) = raw.get(at) {
        match byte {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b':' => after_colon = true,
            b',' => after_colon = false,
            b'"' => {
                let start = at + 1;
                let mut closed = false;
                at += 1;
                while let Some(&inner) = raw.get(at) {
                    match inner {
                        b'"' => {
                            closed = true;
                            break;
                        }
                        b'\\' => at += 2,
                        _ => at += 1,
                    }
                }
                // A string that does not end: what was named before it still stands.
                let Some(text) = raw.get(start..at).filter(|_| closed) else {
                    break;
                };
                if depth == 1 {
                    let quoted = raw.get(start - 1..=at).unwrap_or_default();
                    if !after_colon {
                        key = decoded(quoted, text);
                    } else if KEYS.contains(&key.as_slice()) {
                        let value = decoded(quoted, text);
                        let name = HookEventKind::parse(&String::from_utf8_lossy(&value));
                        if name.requires_approval() {
                            return Some(name);
                        }
                        found = Some(name);
                    }
                }
            }
            _ => {}
        }
        at += 1;
    }
    found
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

/// The strings of the root and the tool input that were read, trimmed, as one of `shown`.
fn untrimmed<'a>(
    root: &'a Map<String, Value>,
    shown: [&'a Option<String>; 3],
) -> impl Iterator<Item = &'a str> {
    let input = INPUT_KEYS.into_iter().find_map(|key| root.get(key));
    std::iter::once(root)
        .chain(input.and_then(Value::as_object))
        .flat_map(Map::values)
        .filter_map(Value::as_str)
        .filter(move |raw| shown.iter().any(|s| s.as_deref() == Some(raw.trim())))
}

const fn is_emoji(ch: char) -> bool {
    matches!(
        ch,
        '\u{a9}' | '\u{ae}' | '\u{203c}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
            | '\u{2194}'..='\u{21aa}'
            | '\u{231a}'..='\u{23fa}'
            | '\u{24c2}'
            | '\u{25aa}'..='\u{27bf}'
            | '\u{2934}'..='\u{2935}'
            | '\u{2b05}'..='\u{2b55}'
            | '\u{3030}' | '\u{303d}' | '\u{3297}' | '\u{3299}'
            | '\u{1f000}'..='\u{1faff}'
    )
}

/// Whether `text` holds a character that is not seen in the shown text: a control, bidirectional or
/// invisible one. A tab, a line break, and the variation selector or joiner of an emoji are not.
fn has_hidden_characters(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    let mut previous = None;
    let mut after_emoji = false;
    while let Some(ch) = chars.next() {
        let hidden = match ch {
            '\t' | '\n' => false,
            // After a backslash the line reads as continued, but the next one runs on its own.
            '\r' => chars.peek() != Some(&'\n') || previous == Some('\\'),
            '\u{fe0e}' | '\u{fe0f}' => {
                // One per emoji. A digit, `#` or `*` takes one only in a keycap.
                !(previous.is_some_and(is_emoji)
                    || matches!(previous, Some('0'..='9' | '#' | '*'))
                        && chars.peek() == Some(&'\u{20e3}'))
            }
            '\u{200d}' => !(after_emoji && chars.peek().copied().is_some_and(is_emoji)),
            '\u{2028}' | '\u{2029}' => true,
            _ => is_unsafe_invisible_or_control(ch),
        };
        if hidden {
            return true;
        }
        if !matches!(ch, '\u{fe0e}' | '\u{fe0f}') {
            after_emoji = is_emoji(ch);
        }
        previous = Some(ch);
    }
    false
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

/// Whether trimming the shown text drops, at either end, more than what a shell reads as blank.
fn trim_drops_more_than_blanks(text: &str) -> bool {
    let kept = text.trim_matches([' ', '\t', '\n']);
    kept.trim() != kept
}

fn redact_trimmed(input: &str, redactor: &Redactor) -> String {
    redactor
        .redact_and_sanitize(input, false, usize::MAX)
        .trim()
        .to_owned()
}

/// Whether `text` holds a whole redaction marker, not only the words that open one.
fn holds_marker(text: &str) -> bool {
    text.split_inclusive(']').any(|piece| {
        piece
            .rfind("[REDACTED:")
            .and_then(|start| piece.get(start..))
            .is_some_and(termoth_redact::is_redaction_marker)
    })
}

fn redact_text(redactor: &Redactor, text: &str) -> String {
    redactor.redact_and_sanitize(text, false, usize::MAX)
}

// The daemon redacts each approval text whole, so a "secret" opened in one part could close in a
// later one and swallow what lies between. Every text composed of several parts is compared, as
// sent, with the same text built from parts redacted alone.

/// The check for parts joined by `separator`.
fn joins_cleanly(redactor: &Redactor, parts: &[&str], separator: &str) -> bool {
    let alone: Vec<String> = parts
        .iter()
        .map(|part| redact_text(redactor, part))
        .collect();
    redact_text(redactor, &parts.join(separator)) == alone.join(separator)
}

/// Whether JSON writes any of `text` as an escape, which the redactor does not read past.
fn json_escapes(text: &str) -> bool {
    text.chars().any(|ch| ch < ' ' || matches!(ch, '"' | '\\'))
}

/// A string that JSON would escape, as the normal redaction shows it when that hides any of it,
/// else as received.
fn redacted_before_json(redactor: &Redactor, text: &str) -> String {
    if !json_escapes(text) {
        return text.to_owned();
    }
    let (redacted, hidden) = redactor.redact_and_sanitize_with_count(text, false, usize::MAX);
    if hidden > 0 {
        redacted
    } else {
        text.to_owned()
    }
}

/// `value` with each key and string redacted as received where serializing it would hide a
/// secret from the redactor, so this comes before serializing.
fn redact_strings(redactor: &Redactor, value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(redacted_before_json(redactor, text)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_strings(redactor, item))
                .collect(),
        ),
        Value::Object(map) => {
            let mut redacted = Map::new();
            for (key, item) in map {
                let mut key = redacted_before_json(redactor, key);
                // Two keys that redact alike must not drop a field.
                while redacted.contains_key(&key) {
                    key.push('?');
                }
                redacted.insert(key, redact_strings(redactor, item));
            }
            Value::Object(redacted)
        }
        _ => value.clone(),
    }
}

/// Whether JSON writes any of a key or string of `value` as an escape.
fn holds_escapes(value: &Value) -> bool {
    match value {
        Value::String(text) => json_escapes(text),
        Value::Array(items) => items.iter().any(holds_escapes),
        Value::Object(map) => map
            .iter()
            .any(|(key, item)| json_escapes(key) || holds_escapes(item)),
        _ => false,
    }
}

/// `value` serialized with every key and scalar redacted alone, for the same check on JSON.
fn redact_json_parts(redactor: &Redactor, value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let fields: Vec<String> = map
                .iter()
                .map(|(key, item)| {
                    let key = redact_text(redactor, &Value::from(key.as_str()).to_string());
                    format!("{key}:{}", redact_json_parts(redactor, item))
                })
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => {
            let items: Vec<String> = items
                .iter()
                .map(|item| redact_json_parts(redactor, item))
                .collect();
            format!("[{}]", items.join(","))
        }
        _ => redact_text(redactor, &value.to_string()),
    }
}

/// Drops the rule name of each redaction marker, keeping what was hidden: its place and hash. One
/// token can match one rule inside the whole input and another alone.
fn without_marker_kinds(text: &str) -> String {
    let mut pieces = text.split("[REDACTED:");
    let mut out = pieces.next().unwrap_or_default().to_owned();
    for piece in pieces {
        out.push_str("[REDACTED:");
        out.push_str(match piece.split_once(':') {
            Some((kind, rest)) if kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
                rest
            }
            _ => piece,
        });
    }
    out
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
    prepare_with_detail(
        raw_stdin,
        agent,
        event_override,
        pane_id,
        timeout_ms,
        redactor,
        classifier,
    )
    .map(|(prepared, _)| prepared)
}

/// [`prepare_hook_action`] with the tool name and what the summary holds.
pub(crate) fn prepare_with_detail(
    raw_stdin: &[u8],
    agent: HookAgent,
    event_override: Option<&HookEventKind>,
    pane_id: Option<PaneId>,
    timeout_ms: u64,
    redactor: &Redactor,
    classifier: &RiskClassifier,
) -> Result<(PreparedHook, HookDetail), HookPayloadError> {
    let mended = mend_surrogates(raw_stdin);
    let mut rater = Rater::new(classifier);
    let mut prepare = |read_command_line| {
        prepare_reading(
            (raw_stdin, mended.as_deref()),
            agent,
            event_override,
            pane_id,
            timeout_ms,
            (redactor, &mut rater),
            read_command_line,
        )
    };
    let mut reading = prepare(true)?;
    // Reading `CommandLine` as a command lowers no rating of what runs: the request is also rated
    // with it read as any other field, and the higher rating stays. A rise that the other reading
    // makes only for what it does not show is not carried over, since that is not what is shown here,
    // so the level can be lower than that reading alone would give.
    if reading.has_command_line
        && let PreparedHook::Approval { request, .. } = &mut reading.prepared
        && let Some((level, reason)) = prepare(false)?.rating
        && level > request.risk_level
    {
        request.risk_level = level;
        request.reason = reason;
    }
    Ok((reading.prepared, reading.detail))
}

/// One reading of the request.
struct Reading {
    prepared: PreparedHook,
    detail: HookDetail,
    has_command_line: bool,
    /// For an approval, the level and reason of what runs, before any rise for what is not shown.
    rating: Option<(ApprovalRiskLevel, String)>,
}

fn prepare_reading(
    (raw_stdin, mended): (&[u8], Option<&[u8]>),
    agent: HookAgent,
    event_override: Option<&HookEventKind>,
    pane_id: Option<PaneId>,
    timeout_ms: u64,
    (redactor, rater): (&Redactor, &mut Rater<'_>),
    read_command_line: bool,
) -> Result<Reading, HookPayloadError> {
    if raw_stdin.len() > MAX_HOOK_STDIN_BYTES {
        return Err(HookPayloadError::StdinTooLarge {
            max_bytes: MAX_HOOK_STDIN_BYTES,
        });
    }

    let payload_sha256 = compute_payload_sha256(raw_stdin);
    let text = mended.unwrap_or(raw_stdin);
    let root_value: Value =
        serde_json::from_slice(text).map_err(|_| HookPayloadError::InvalidJson)?;
    let root = root_value
        .as_object()
        .ok_or(HookPayloadError::NotJsonObject)?;
    let called = name_tool_call(root);
    let root = called.as_ref().unwrap_or(root);

    let mut extracted = extract_fields(root, read_command_line);
    let has_command_line = extracted.has_command_line;
    // A `CommandLine` shown with anything redacted or removed is not shown as it will run.
    if extracted.command_line_promoted
        && let Some(cmd) = &extracted.command
        && (escape_untrusted(&cmd.format_redacted_display(redactor), redactor)
            != escape_notice_openers(&cmd.unchanged_display())
            || trim_drops_more_than_blanks(&cmd.unchanged_display()))
    {
        extracted.omissions.hide("CommandLine");
    }
    let repeated_keys = serde_json::from_slice::<RepeatedKeys>(text).is_ok_and(|found| found.0);
    if repeated_keys {
        extracted.omissions.hide("duplicate keys");
    }
    extracted.omissions.altered_text = mended.is_some();
    let event = match event_override {
        Some(ev) => ev.clone(),
        None => {
            let parsed = match extracted.json_event_name.as_deref() {
                Some(name) if !name.is_empty() => HookEventKind::parse(name),
                _ => HookEventKind::PermissionRequest,
            };
            // The parser keeps the last of a repeated key, and one of the names a key can have:
            // neither may turn an ask into none.
            match sniff_event(text) {
                Some(held) if !parsed.requires_approval() && held.requires_approval() => held,
                _ => parsed,
            }
        }
    };

    // The command text with nothing dropped, cut or announced. Rated below if the sent one differs,
    // so that the daemon, which rates only what it receives, is never the only one to have seen it.
    let bare_display = extracted
        .bare_command
        .as_ref()
        .map(|cmd| cmd.format_redacted_display(redactor));
    let whole_text = whole_command_text(&extracted, bare_display.as_deref(), redactor);

    // A whole input is rated before redaction. It is dropped if redacting it as one text differs
    // from redacting its parts, or if redacting the shown text again would change it.
    if extracted.command.is_none()
        && extracted.target_path.is_none()
        && let Some(input) = &extracted.fallback_input
    {
        let text = input.to_string();
        let redacted = redact_strings(redactor, input);
        let whole = redact_text(redactor, &redacted.to_string());
        let shown = escape_untrusted(&whole, redactor);
        let joins = without_marker_kinds(&whole)
            == without_marker_kinds(&redact_json_parts(redactor, &redacted))
            && redact_text(redactor, &shown) == shown;
        if names_something_to_run(input) {
            extracted
                .omissions
                .rated
                .push((true, ExtractedCommand::ShellString(text)));
        }
        if !joins {
            extracted.fallback_input = None;
            extracted.omissions.hide("input");
        }
    }

    let redacted_cmd_display = extracted
        .command
        .as_ref()
        .map(|cmd| cmd.format_redacted_display(redactor));
    let (summary, kind, summary_dropped) = build_summary(
        agent,
        &event,
        &extracted,
        redacted_cmd_display.as_deref(),
        redactor,
    );
    let tool = extracted
        .tool_name
        .as_deref()
        .map(|tool| redact_sanitize_and_bound_line(tool, redactor, MAX_PROTOCOL_TAG_BYTES));
    let detail = HookDetail { kind, tool };
    // The summary never carries Termoth's own target prefix.
    let mut summary = escape_target_lines(&summary, false, redactor);
    let (mut redacted_command, command_dropped) =
        build_redacted_command(&extracted, redacted_cmd_display.as_deref(), redactor);
    if !extracted.omissions.shown.is_empty() {
        let options = ExtractedCommand::Argv(extracted.omissions.shown.clone())
            .format_redacted_display(redactor);
        let line = collapse_single_line_whitespace(&options);
        if joins_cleanly(redactor, &[&summary, &line], " ")
            && joins_cleanly(redactor, &[&redacted_command, &options], " ")
        {
            summary = format!("{summary} {line}");
            let options = escape_target_lines(&options, true, redactor);
            redacted_command = format!("{redacted_command} {options}");
        } else {
            extracted.omissions.hide("options");
        }
    }

    if !event.requires_approval() {
        let notice = pane_id.map(|pane_id| {
            let raw_hook_name = format!("{}:{}", agent.as_str(), event.as_str());
            let hook_name =
                redact_sanitize_and_bound_line(&raw_hook_name, redactor, MAX_PROTOCOL_TAG_BYTES);
            let detail = truncate_utf8_bytes(&summary, MAX_PROTOCOL_TEXT_BYTES);
            HookEventNotice {
                pane_id,
                hook_name,
                detail,
                timestamp_ms: current_unix_timestamp_ms(),
            }
        });
        let prepared = PreparedHook::Informational {
            agent,
            event,
            notice,
        };
        return Ok(Reading {
            prepared,
            detail,
            has_command_line,
            rating: None,
        });
    }

    let mut omissions = std::mem::take(&mut extracted.omissions);
    let agent_kind =
        redact_sanitize_and_bound_line(agent.as_str(), redactor, MAX_PROTOCOL_TAG_BYTES);
    // Input in the pane settles a Claude `PermissionRequest`, so it is called that only when the
    // agent's own payload does: `--event` or a missing name must not make another ask into one.
    let unconfirmed = agent == HookAgent::Claude
        && event == HookEventKind::PermissionRequest
        && extracted
            .json_event_name
            .as_deref()
            .map(HookEventKind::parse)
            != Some(HookEventKind::PermissionRequest);
    let event_name = if unconfirmed {
        "Unconfirmed"
    } else {
        event.as_str()
    };
    let hook_event = redact_sanitize_and_bound_line(event_name, redactor, MAX_PROTOCOL_TAG_BYTES);
    let dropped_too = summary_dropped.filter(|name| command_dropped != Some(*name));
    for name in command_dropped.into_iter().chain(dropped_too) {
        omissions.hide(name);
    }
    // A path shown with part of it redacted is not fully shown; the marker stands in the text.
    omissions.hidden_command_text |= extracted.target_path.as_deref().is_some_and(|path| {
        redactor
            .redact_and_sanitize_with_count(path, true, usize::MAX)
            .1
            > 0
    });
    // The shell still runs what sanitizing removes from the text.
    // Each field shown as text is checked as received: JSON would have escaped what it hides.
    let mut url_escaped = false;
    let whole_input: Vec<String> = if extracted.command.is_some() || extracted.target_path.is_some()
    {
        Vec::new()
    } else if let Some(fields) = prose_fields(&extracted, redactor) {
        url_escaped = fields.iter().any(|field| field.escaped);
        fields.iter().map(|field| field.raw.to_owned()).collect()
    } else {
        let json = extracted.fallback_input.as_ref().map(Value::to_string);
        json.into_iter().collect()
    };
    let removes_text = extracted
        .command
        .iter()
        .chain(omissions.conflicting.iter().map(|(_, cmd)| cmd))
        .flat_map(ExtractedCommand::words)
        .chain(
            [
                &extracted.tool_name,
                &extracted.target_path,
                &extracted.explicit_summary,
            ]
            .into_iter()
            .flatten()
            .chain(&whole_input),
        )
        .chain(&omissions.shown)
        .chain(&omissions.hidden)
        .any(|part| strips_printable_text(part));
    // Sanitizing leaves no trace of a hidden character, so it is said. Read on the text as received.
    let shown_text = extracted
        .command
        .iter()
        .chain(omissions.conflicting.iter().map(|(_, cmd)| cmd))
        .flat_map(ExtractedCommand::words)
        .chain(&whole_input)
        .chain(&omissions.shown)
        .chain(&omissions.hidden)
        .map(String::as_str)
        .chain(untrimmed(
            root,
            [
                &extracted.tool_name,
                &extracted.target_path,
                &extracted.explicit_summary,
            ],
        ))
        .any(has_hidden_characters);
    // The shown command is trimmed, which drops spaces that a shell reads as part of it.
    let trimmed_away = extracted
        .command
        .iter()
        .chain(omissions.conflicting.iter().map(|(_, cmd)| cmd))
        .any(|cmd| trim_drops_more_than_blanks(&cmd.unchanged_display().replace("\r\n", "\n")));
    // A path is shown on one line, where a tab or a line break reads as a space.
    let broken_path = extracted
        .target_path
        .as_deref()
        .is_some_and(|path| path.contains(['\t', '\n']));
    if shown_text || trimmed_away || url_escaped || broken_path {
        omissions.hidden_characters = true;
    }
    // An exclusion (`!`) narrows what is read; `*` is dropped so `*.env` rates like `.env`.
    let mut filtered = Vec::new();
    let mut written = 0usize;
    for glob in omissions
        .filters
        .iter()
        .flat_map(|filter| split_globs(filter))
    {
        let paths = (written <= MAX_COPIED_BYTES || !glob.contains('{'))
            .then(|| expand_braces(glob))
            .flatten()
            .filter(|paths| {
                let bytes: usize = paths.iter().map(String::len).sum();
                written = written.saturating_add(bytes.saturating_sub(glob.len()));
                written <= MAX_COPIED_BYTES
            });
        match paths {
            Some(paths) if !glob.starts_with('!') => {
                filtered.extend(paths.iter().map(|path| path.replace('*', "")));
            }
            Some(_) => {}
            // Not written out, so the request is not fully checked. Its literal pieces still are.
            None => {
                omissions.not_checked = true;
                filtered.extend(
                    glob.split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}'))
                        .filter(|piece| !piece.is_empty() && !piece.starts_with('!'))
                        .map(|piece| piece.replace('*', "")),
                );
            }
        }
    }
    // Whether the command text holds what runs, a patch included. The text of a call with no
    // command, path, input or shown option only describes it.
    let command_runs = extracted.command.is_some()
        || extracted.target_path.is_some()
        || extracted.fallback_input.is_some()
        || !omissions.shown.is_empty();
    // Rated before the texts say what was not checked, in the order of what is likeliest to run, so
    // that the budget is not spent before it is reached.
    let primary = extracted.command.as_ref().map(|cmd| rater.always(cmd));
    let mut views: Vec<Option<RiskAssessment>> = omissions
        .rated
        .iter()
        .map(|(own, cmd)| own.then(|| rater.always(cmd)))
        .collect();
    let conflicting: Vec<Option<RiskAssessment>> = omissions
        .conflicting
        .iter()
        .map(|(_, cmd)| rater.within_budget(cmd))
        .collect();
    for (view, (_, cmd)) in views.iter_mut().zip(&omissions.rated) {
        if view.is_none() {
            *view = rater.within_budget(cmd);
        }
    }
    omissions.not_checked |= conflicting.iter().chain(&views).any(Option::is_none);
    let lines = extracted
        .command_lines
        .take()
        .map_or_else(Vec::new, |lines| {
            lines.rate(primary.is_some(), rater, &mut omissions)
        });
    let texts = compose_texts(
        &mut omissions,
        escape_untrusted(&redacted_command, redactor),
        &escape_untrusted(&summary, redactor),
        command_runs,
        redactor,
    );
    let whole = (texts.command != whole_text)
        .then(|| rater.always(&ExtractedCommand::ShellString(whole_text)));
    // The highest assessment wins; the order keeps the primary command's reason on a tie.
    let cmd_assessment = lines
        .into_iter()
        .chain(views.into_iter().flatten())
        .chain(whole)
        .chain(conflicting.into_iter().rev().flatten())
        .chain(primary)
        .max_by_key(|assessment| assessment.level);
    let classifier = rater.classifier;
    let path_assessment = filtered
        .iter()
        .chain(&omissions.shown_values)
        .map(String::as_str)
        .chain(extracted.target_path.as_deref())
        .map(|path| classify_target_path(path, classifier))
        .max_by_key(|assessment| assessment.level);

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

    if removes_text && highest_level < RiskLevel::Critical {
        highest_level = RiskLevel::Elevated;
        "terminal control sequences remove text from the request shown".clone_into(&mut raw_reason);
    }
    // A cut patch, file or whole input is only announced. A cut command, option or `CommandLine` is
    // also raised.
    // A prompt or address that is cut cannot be read whole by another agent.
    let reaching = matches!(
        extracted.tool_name.as_deref(),
        Some("Task" | "Agent" | "WebFetch" | "WebSearch")
    );
    let command_cut = texts.command_cut
        && (reaching
            || !omissions.shown.is_empty()
            || extracted.command.is_some()
                && (extracted.command_line_promoted
                    || extracted.tool_name.as_deref() != Some("apply_patch")));
    let rating_reason =
        redact_sanitize_and_bound_line(&raw_reason, redactor, MAX_PROTOCOL_TEXT_BYTES);
    let rating = Some((map_risk_level(highest_level), rating_reason));
    if highest_level < RiskLevel::Elevated && (omissions.raises_risk() || command_cut) {
        highest_level = RiskLevel::Elevated;
        "tool input is not fully or unambiguously shown".clone_into(&mut raw_reason);
    }
    let reason = redact_sanitize_and_bound_line(&raw_reason, redactor, MAX_PROTOCOL_TEXT_BYTES);
    let clamped_timeout_ms = timeout_ms.clamp(1, MAX_APPROVAL_TIMEOUT_MS);

    let request = SubmitApprovalRequest {
        pane_id,
        agent_kind,
        hook_event,
        summary: texts.summary,
        redacted_command: texts.command,
        payload_sha256,
        risk_level: map_risk_level(highest_level),
        reason,
        timeout_ms: clamped_timeout_ms,
    };

    let prepared = PreparedHook::Approval {
        agent,
        event,
        request,
    };
    Ok(Reading {
        prepared,
        detail,
        has_command_line,
        rating,
    })
}

fn extract_fields(original: &Map<String, Value>, read_command_line: bool) -> ExtractedPayload<'_> {
    let promoted = read_command_line
        .then(|| promote_command_line(original))
        .flatten();
    let (root, command_line) = match &promoted {
        Some((renamed, value)) => (renamed, Some(*value)),
        None => (original, None),
    };
    let json_event_name = first_non_empty_str(root, &["hook_event_name", "hookEventName", "event"]);
    let tool_name = first_non_empty_str(root, &["tool_name", "toolName", "tool"]);

    let input_key = INPUT_KEYS.into_iter().find(|key| root.contains_key(*key));
    let tool_input_val = input_key.and_then(|key| root.get(key));

    // A file tool is titled by its file, whatever else the call says or in which order.
    let path_key = tool_name.as_deref().and_then(file_path_key);
    let mut command = None;
    let mut target_path = None;
    let mut explicit_summary = None;
    let mut fallback_input = None;

    if let Some(input_val) = tool_input_val {
        match input_val {
            Value::Object(input_map) => {
                command = first_command_value(input_map, &COMMAND_KEYS);
                target_path = path_key
                    .and_then(|key| first_non_empty_str(input_map, &[key]))
                    .or_else(|| first_non_empty_str(input_map, &PATH_KEYS));
                explicit_summary =
                    first_non_empty_str(input_map, &["description", "summary", "title", "message"]);
                if command.is_none() && target_path.is_none() && !input_map.is_empty() {
                    fallback_input = Some(input_val.clone());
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

    if path_key.is_some() && target_path.is_some() {
        explicit_summary = None;
    }

    let command_unconfirmed = !command_from_root
        && matches!(tool_input_val, Some(Value::String(_) | Value::Array(_)))
        && !tool_name.as_deref().is_some_and(is_shell_tool);

    // With neither command nor path, the display is the whole serialized input.
    let input_shown_whole = command.is_none() && target_path.is_none() && fallback_input.is_some();
    let bare_command = command.clone();
    let mut omissions = Omissions::default();
    note_other_inputs(root, input_key, &mut omissions);
    let mut command_lines = CommandLines {
        root: original,
        input: input_key
            .and_then(|key| original.get(key))
            .and_then(Value::as_object),
        promoted: command_line,
        found: false,
        announced: false,
        values: Vec::new(),
    };
    if read_command_line {
        command_lines.walk_map(original, None, 0, &mut omissions);
    }
    if !input_shown_whole {
        let input_map = tool_input_val.and_then(Value::as_object);
        let call = Call {
            tool: tool_name
                .as_deref()
                .and_then(|name| KNOWN_TOOLS.iter().find(|tool| tool.names.contains(&name))),
            target_path: target_path.as_deref(),
            path_key,
            tool_name: tool_name.as_deref(),
            summary: explicit_summary.as_deref(),
            read_command_line,
            // Without a tool or a path, the root is an event such as a notification, not a call.
            flat: input_key.is_none() && (tool_name.is_some() || target_path.is_some()),
        };
        command = note_omissions(
            root,
            input_map,
            command,
            command_from_root,
            &call,
            &mut omissions,
        );
        if tool_input_val.is_some_and(has_nested_items) {
            omissions.hide("input (nested)");
        }
    }

    // A glob tool selects files by its `pattern`; elsewhere a `pattern` searches content.
    let glob_tool = tool_name
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case("glob"));
    omissions.filters = tool_input_val
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(key, _)| is_filter_key(key) || glob_tool && key.as_str() == "pattern")
        .filter_map(|(_, value)| value.as_str().map(str::to_owned))
        .collect();

    ExtractedPayload {
        json_event_name,
        tool_name,
        command,
        command_unconfirmed,
        bare_command,
        target_path,
        explicit_summary,
        fallback_input,
        omissions,
        has_command_line: command_lines.found,
        command_line_promoted: command_line.is_some(),
        command_lines: read_command_line.then_some(command_lines),
    }
}

/// Antigravity names the tool and its arguments inside `toolCall`: they are read as `tool_name`
/// and `tool_input`. `None`, and the request as it is, for a payload that has either already, or a
/// `toolCall` holding anything else, which is then announced as not shown.
fn name_tool_call(root: &Map<String, Value>) -> Option<Map<String, Value>> {
    let named = ["tool_name", "toolName", "tool"];
    if named
        .iter()
        .chain(&INPUT_KEYS)
        .any(|key| root.contains_key(*key))
    {
        return None;
    }
    let call = root.get("toolCall")?.as_object()?;
    if !call
        .keys()
        .all(|key| matches!(key.as_str(), "name" | "args" | "id"))
    {
        return None;
    }
    let name = call.get("name").filter(|name| name.is_string())?;
    let args = call.get("args").filter(|args| args.is_object())?;
    let mut renamed = root.clone();
    renamed.remove("toolCall");
    renamed.insert("tool_name".to_owned(), name.clone());
    renamed.insert("tool_input".to_owned(), args.clone());
    Some(renamed)
}

/// Antigravity's name for the command field, in any letter case.
pub(crate) fn is_command_line_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("CommandLine")
}

/// The request with its `CommandLine` renamed to `command`, and the value that was renamed, so that
/// it is read as `command` would be. Only the one `CommandLine` of the tool input and the root is
/// renamed, and only when they hold no other command.
fn promote_command_line(root: &Map<String, Value>) -> Option<(Map<String, Value>, &Value)> {
    let input_key = INPUT_KEYS.into_iter().find(|key| root.contains_key(*key));
    let input = input_key.and_then(|key| root.get(key));
    // A text or list input is itself the command.
    if matches!(input, Some(Value::String(_) | Value::Array(_)))
        && input.and_then(command_value).is_some()
    {
        return None;
    }
    let maps = input.and_then(Value::as_object).into_iter().chain([root]);
    if maps
        .clone()
        .any(|map| first_command_value(map, &COMMAND_KEYS).is_some())
    {
        return None;
    }
    let mut fields = maps.flat_map(|map| {
        map.iter()
            .filter(|(key, _)| is_command_line_key(key))
            .map(move |(key, value)| (map, key, value))
    });
    let (map, key, value) = fields.next()?;
    if fields.next().is_some() || map.contains_key("command") || command_value(value).is_none() {
        return None;
    }
    let mut renamed = root.clone();
    let target = if ptr::eq(map, root) {
        &mut renamed
    } else {
        renamed.get_mut(input_key?)?.as_object_mut()?
    };
    let moved = target.remove(key)?;
    target.insert("command".to_owned(), moved);
    Some((renamed, value))
}

/// Rates the commands of one payload within [`MAX_RATED_BYTES`], each distinct one once.
struct Rater<'c> {
    classifier: &'c RiskClassifier,
    left: usize,
    done: Vec<(ExtractedCommand, RiskAssessment)>,
}

impl<'c> Rater<'c> {
    const fn new(classifier: &'c RiskClassifier) -> Self {
        Self {
            classifier,
            left: MAX_RATED_BYTES,
            done: Vec::new(),
        }
    }

    /// For what is likeliest to run: rated whatever the budget, which it still uses.
    fn always(&mut self, command: &ExtractedCommand) -> RiskAssessment {
        if let Some((_, known)) = self.done.iter().find(|(seen, _)| seen == command) {
            return known.clone();
        }
        self.left = self.left.saturating_sub(command.rating_cost());
        let assessment = classify_extracted_command(command, self.classifier);
        self.done.push((command.clone(), assessment.clone()));
        assessment
    }

    /// `None` for a command not yet rated that the budget has no room for.
    fn within_budget(&mut self, command: &ExtractedCommand) -> Option<RiskAssessment> {
        let known = self.done.iter().any(|(seen, _)| seen == command);
        (known || command.rating_cost() <= self.left).then(|| self.always(command))
    }
}

/// A value under a `CommandLine`, and the object that holds that `CommandLine`.
#[derive(Clone, Copy)]
struct Line<'a> {
    depth: usize,
    value: &'a Value,
    beside: &'a Map<String, Value>,
}

/// Walks the whole request once. Every value under a `CommandLine` is rated as a command, alone and
/// with the arguments beside it. Any `CommandLine` other than the command of the request is
/// announced as not shown.
struct CommandLines<'a> {
    root: &'a Map<String, Value>,
    input: Option<&'a Map<String, Value>>,
    /// The value that became the command of the request.
    promoted: Option<&'a Value>,
    found: bool,
    announced: bool,
    /// The values that can be rated, as walked.
    values: Vec<Line<'a>>,
}

impl<'a> CommandLines<'a> {
    /// `beside` is the object that holds the enclosing `CommandLine`, if there is one.
    fn walk_map(
        &mut self,
        map: &'a Map<String, Value>,
        beside: Option<&'a Map<String, Value>>,
        depth: usize,
        omissions: &mut Omissions,
    ) {
        for (key, value) in map {
            let named = is_command_line_key(key);
            if named {
                self.found = true;
                if !self.announced
                    && self
                        .promoted
                        .is_none_or(|promoted| !ptr::eq(promoted, value))
                {
                    self.announced = true;
                    omissions.hide(key.clone());
                }
            }
            let beside = if named { Some(map) } else { beside };
            self.walk(value, beside, depth + 1, omissions);
        }
    }

    fn walk(
        &mut self,
        value: &'a Value,
        beside: Option<&'a Map<String, Value>>,
        depth: usize,
        omissions: &mut Omissions,
    ) {
        if let Some(beside) = beside
            && holds_command(value)
        {
            self.values.push(Line {
                depth,
                value,
                beside,
            });
        }
        match value {
            Value::Object(map) => self.walk_map(map, beside, depth, omissions),
            Value::Array(items) => {
                for item in items {
                    self.walk(item, beside, depth + 1, omissions);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }

    /// The argument fields that go with a value, from beside it, the input and the root.
    fn arguments(&self, beside: &'a Map<String, Value>) -> Vec<&'a Value> {
        let mut arguments: Vec<&Value> = Vec::new();
        for map in [Some(beside), self.input, Some(self.root)]
            .into_iter()
            .flatten()
        {
            for value in ARG_KEYS.iter().filter_map(|key| map.get(*key)) {
                let appended = !is_blank(value) && !value.is_object() && !value.is_null();
                if appended && !arguments.contains(&value) {
                    arguments.push(value);
                }
            }
        }
        arguments
    }

    /// Rates at most [`MAX_RATED_COMMAND_LINES`] values: the command of the request first, then the
    /// least nested, as a tool's own field is. All are rated alone before any is rated with its
    /// arguments, which can be large. The first is rated whatever the budget when it is the command
    /// of the request or there is no other. Returns the ratings with the one to prefer on a tie last.
    fn rate(
        &self,
        has_command: bool,
        rater: &mut Rater<'_>,
        omissions: &mut Omissions,
    ) -> Vec<RiskAssessment> {
        let promoted = |line: &Line<'_>| self.promoted.is_some_and(|p| ptr::eq(p, line.value));
        let mut order: Vec<(usize, Line<'a>)> = self.values.iter().copied().enumerate().collect();
        order.sort_by_key(|(_, line)| (!promoted(line), line.depth));
        omissions.not_checked |= order.len() > MAX_RATED_COMMAND_LINES;
        order.truncate(MAX_RATED_COMMAND_LINES);

        // A value with the same arguments as an earlier one has the same ratings.
        let mut seen: Vec<(&Value, Vec<&Value>)> = Vec::new();
        order.retain(|(_, line)| {
            let key = (line.value, self.arguments(line.beside));
            let new = !seen.contains(&key);
            if new {
                seen.push(key);
            }
            new
        });
        let exempt = order
            .first()
            .filter(|(_, line)| !has_command || promoted(line))
            .map(|(at, _)| *at);

        // Each rating with its place: the order of the walk, then the form.
        let mut rated: Vec<((usize, u8), RiskAssessment)> = Vec::new();
        let mut rate = |place, command: &ExtractedCommand, always: bool| {
            let assessment = if always {
                Some(rater.always(command))
            } else {
                rater.within_budget(command)
            };
            omissions.not_checked |= assessment.is_none();
            rated.extend(assessment.map(|assessment| (place, assessment)));
        };
        for &(at, line) in &order {
            if let Some(command) = command_value(line.value) {
                rate((at, 2), &command, exempt == Some(at));
            }
        }
        for &(at, line) in &order {
            let arguments = self.arguments(line.beside);
            let Some(command) = command_value(line.value).filter(|_| !arguments.is_empty()) else {
                continue;
            };
            let mut tails: Vec<ArgTail> = Vec::new();
            for tail in arguments.into_iter().filter_map(arg_tail) {
                if !tails.contains(&tail) {
                    tails.push(tail);
                }
            }
            let joined = tails.iter().fold(command, ExtractedCommand::with_tail);
            rate((at, 1), &joined, exempt == Some(at));
            if let Some(spaced) = joined.spaced() {
                rate((at, 0), &spaced, exempt == Some(at));
            }
        }
        rated.sort_by_key(|(place, _)| *place);
        rated
            .into_iter()
            .map(|(_, assessment)| assessment)
            .collect()
    }
}

/// Whether [`command_value`] reads a command from `value`.
fn holds_command(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => has_text_item(items),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => false,
    }
}

/// The value of an argument field. `None` for a shape that cannot be appended.
fn arg_tail(value: &Value) -> Option<ArgTail> {
    match value {
        Value::String(s) => Some(ArgTail::Text(s.clone())),
        Value::Array(items) => Some(ArgTail::List(items.iter().map(argv_item).collect())),
        Value::Bool(_) | Value::Number(_) => Some(ArgTail::List(vec![value.to_string()])),
        Value::Null | Value::Object(_) => None,
    }
}

/// Whether a tool runs commands: the first group of [`KNOWN_TOOLS`], without the patch tool.
pub(crate) fn is_shell_tool(name: &str) -> bool {
    name != "apply_patch"
        && KNOWN_TOOLS
            .first()
            .is_some_and(|shells| shells.names.contains(&name))
}

pub(crate) fn is_known_tool(name: &str) -> bool {
    KNOWN_TOOLS.iter().any(|tool| tool.names.contains(&name))
}

pub(crate) fn is_blank(value: &Value) -> bool {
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
    for key in INPUT_KEYS.iter().chain(&["toolCall", "tool_call"]) {
        if let Some(value) = root.get(*key)
            && Some(*key) != input_key
            && Some(value) != chosen
            && !is_blank(value)
        {
            omissions.hide(*key);
        }
    }
}

/// What decides whether an undisplayed field of one tool call is quiet.
struct Call<'a> {
    tool: Option<&'static KnownTool>,
    target_path: Option<&'a str>,
    /// The field a file tool names its file in.
    path_key: Option<&'static str>,
    tool_name: Option<&'a str>,
    summary: Option<&'a str>,
    /// [`CommandLines`] reads the `CommandLine` fields.
    read_command_line: bool,
    /// Flat shape: the fields of the call are the root's own.
    flat: bool,
}

impl Call<'_> {
    fn shapes_a_write(&self, key: &str) -> bool {
        self.tool_name.is_some_and(|tool| is_file_field(tool, key))
    }
}

/// How an undisplayed field is reported.
enum FieldEffect {
    Quiet,
    Show,
    Announce,
    Raise,
}

fn field_effect(call: &Call<'_>, has_command: bool, key: &str, value: &Value) -> FieldEffect {
    let default_value = match key {
        "dangerouslyDisableSandbox"
        | "with_escalated_permissions"
        | "BypassSandbox"
        | "IsDaemon" => value.as_bool() == Some(false),
        "sandbox_permissions" => value.as_str() == Some("use_default"),
        "shell" => value
            .as_str()
            .is_some_and(|shell| STANDARD_SHELLS.contains(&shell)),
        _ => false,
    };
    let scalar = !value.is_object() && !value.is_array();
    let number_or_flag = match value {
        Value::Bool(_) | Value::Number(_) => true,
        Value::String(s) => s.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    };
    let bound = SCALAR_KEYS.contains(&key) && number_or_flag;
    // The agent's own claim that the command needs no approval.
    if key == "SafeToAutoRun" && number_or_flag {
        return FieldEffect::Announce;
    }
    let text = TEXT_KEYS.contains(&key);
    let summary_text =
        text && call.summary.is_some() && value.as_str().map(str::trim) == call.summary;
    // Said, but the request itself is unchanged: descriptive text and a proposed lasting permission.
    if !summary_text && call.tool.is_some() && (text && scalar || key == "prefix_rule") {
        return FieldEffect::Announce;
    }
    // Nothing of a read-only tool is quiet or harmless as such once the call carries a command.
    let option = call
        .tool
        .filter(|tool| !(tool.read_only && has_command))
        .is_some_and(|tool| {
            tool.options.contains(&key) && !value.is_object()
                || tool.switches.contains(&key) && number_or_flag
        });
    if default_value || bound || summary_text || option {
        return FieldEffect::Quiet;
    }
    // Beside a command, or as anything but one string, another path is never harmless.
    if PATH_KEYS.contains(&key) && (has_command || !value.is_string()) {
        return FieldEffect::Raise;
    }
    let escalates = matches!(
        key,
        "dangerouslyDisableSandbox" | "with_escalated_permissions" | "sandbox_permissions"
    );
    let written = BULK_KEYS.contains(&key);
    if !has_command && scalar && !escalates && !written {
        if !is_secret_key(key) {
            if is_shown_option(key, value) {
                return FieldEffect::Show;
            }
        } else if !value.is_string() {
            return FieldEffect::Announce;
        }
    }
    // Beside a path or in the flat shape, and no command, one unshown string is rated instead of
    // raising by itself. A known field of a file tool never runs, whatever its name says.
    let harmless = !has_command
        && (call.target_path.is_some() || call.flat)
        && if call.shapes_a_write(key) {
            true
        } else if value.is_string() {
            !names_runner(key)
        } else {
            written
        };
    if harmless {
        FieldEffect::Announce
    } else {
        FieldEffect::Raise
    }
}

pub(crate) fn names_command(key: &str) -> bool {
    let folded = key.to_ascii_lowercase();
    folded.contains("command") || folded.contains("cmd")
}

/// Whether a key names something that runs, or the rights it runs with.
fn names_runner(key: &str) -> bool {
    let folded = key.to_ascii_lowercase();
    ARG_KEYS.contains(&key)
        || names_command(key)
        || ["shell", "sandbox", "permission"]
            .iter()
            .any(|part| folded.contains(part))
        || fold_key(key) == "entrypoint"
        || key_words(key).iter().any(|word| {
            matches!(
                word.as_str(),
                "code" | "sql" | "sudo" | "expression" | "function" | "fn" | "program" | "entrypoint"
            ) || word.starts_with("exec")
                || word.starts_with("eval")
                // Not `description`, which only contains it.
                || word.ends_with("script")
                || word.ends_with("scripts")
        })
}

/// Whether a key holds what is written or said, not what is read or run.
fn is_prose(key: &str) -> bool {
    TEXT_KEYS.contains(&key)
        || BULK_KEYS.contains(&key)
        || key_words(key)
            .last()
            .is_some_and(|word| PROSE_WORDS.contains(&word.as_str()))
}

/// Queues a value to be rated as a path, unless it is prose.
fn rate_as_path(key: &str, text: &str, omissions: &mut Omissions) {
    if !is_prose(key) {
        omissions.shown_values.push(text.to_owned());
    }
}

fn is_filter_key(key: &str) -> bool {
    FILTER_KEYS.contains(&fold_key(key).as_str())
}

/// The globs of a filter: split at commas and whitespace outside braces.
fn split_globs(filter: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0usize;
    filter
        .split(move |c: char| {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && (c == ',' || c.is_whitespace())
        })
        .filter(|glob| !glob.is_empty())
}

/// The paths of a glob, its one brace group written out. `None` for a glob with nested, unclosed or
/// several groups, or one over the caps.
fn expand_braces(glob: &str) -> Option<Vec<String>> {
    if !glob.contains(['{', '}']) {
        return Some(vec![glob.to_owned()]);
    }
    if glob.len() > MAX_BRACE_GLOB_BYTES {
        return None;
    }
    let (prefix, rest) = glob.split_once('{')?;
    let (inner, suffix) = rest.split_once('}')?;
    if prefix.contains('}')
        || inner.contains('{')
        || suffix.contains(['{', '}'])
        || inner.split(',').count() > MAX_BRACE_ALTERNATIVES
    {
        return None;
    }
    Some(
        inner
            .split(',')
            .map(|alternative| format!("{prefix}{}{suffix}", alternative.trim()))
            .collect(),
    )
}

/// Whether a whole input is also rated as a command: one of its keys names something to run. The
/// text of any other tool, such as a prompt or a search, is prose.
fn names_something_to_run(input: &Value) -> bool {
    input.as_object().is_some_and(|map| {
        map.keys()
            .any(|key| names_command(key) || key.eq_ignore_ascii_case("sql"))
    })
}

/// Whether a scalar field of a call without a command is shown as `key=value`: a search term, a
/// file filter, a number or flag, or a short plain string whose key does not name anything guarded.
fn is_shown_option(key: &str, value: &Value) -> bool {
    if SEARCH_KEYS.contains(&key) || is_filter_key(key) || fold_key(key) == "exclude" {
        return true;
    }
    let short = |s: &str| s.len() <= MAX_ANNOUNCED_NAME_BYTES;
    let Some(text) = value.as_str() else {
        return short(key);
    };
    if is_prose(key) {
        return false;
    }
    let folded = key.to_ascii_lowercase();
    let guarded = ARG_KEYS.contains(&key)
        || names_command(key)
        || GUARDED_KEY_PARTS.iter().any(|part| folded.contains(part));
    let number = text.bytes().all(|b| b.is_ascii_digit());
    let plain = || text.chars().all(is_plain);
    short(key) && short(text) && (number || !guarded && plain())
}

/// Appends argument fields to the command and records every tool input field left undisplayed.
fn note_omissions(
    root: &Map<String, Value>,
    input_map: Option<&Map<String, Value>>,
    command: Option<ExtractedCommand>,
    command_from_root: bool,
    call: &Call<'_>,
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
                let Some(tail) = arg_tail(value) else {
                    if is_root {
                        omissions.hide(key);
                    }
                    continue;
                };
                // Before the duplicate check: a nested item reads like its literal placeholder.
                if has_nested_items(value) {
                    omissions.hide(format!("{key} (nested)"));
                }
                if tails.contains(&tail) {
                    continue;
                }
                if is_root && !command_from_root {
                    omissions.hide(key);
                    continue;
                }
                tails.push(tail);
            }
        }
    }

    let root_path_keys = PATH_KEYS.get(..ROOT_PATH_KEY_COUNT).unwrap_or_default();
    for key in root_path_keys {
        if let Some(path) = root.get(*key).and_then(Value::as_str)
            && !path.trim().is_empty()
            && Some(path.trim()) != call.target_path
        {
            omissions.hide(*key);
        }
    }

    let mut folders: Vec<(&str, &Value)> = Vec::new();
    // The first path keys of the root are done above.
    let bare = call.flat && !has_command && call.target_path.is_none();
    let flat_fields = (command_from_root && has_command || call.flat)
        .then_some(root)
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            let key = key.as_str();
            !ENVELOPE_KEYS.contains(&key)
                && !INPUT_KEYS.contains(&key)
                && !root_path_keys.contains(&key)
                // Only here, so that no level moves where these were already read.
                && !(bare && EVENT_KEYS.contains(&key))
        });
    // A fixed order: the map's own depends on the `serde_json` features the build turns on.
    let mut fields: Vec<(&String, &Value)> =
        input_map.into_iter().flatten().chain(flat_fields).collect();
    fields.sort_by_key(|&(key, _)| key);
    for (key, value) in fields {
        let key = key.as_str();
        // `CommandLines` rates it as a command and announces it if not shown.
        if call.read_command_line && is_command_line_key(key) {
            if !has_command && let Some(text) = value.as_str() {
                rate_as_path(key, text, omissions);
            }
            continue;
        }
        if is_dir_key(key) && !is_blank(value) {
            folders.push((key, value));
            continue;
        }
        let displayed =
            (has_command && COMMAND_KEYS.contains(&key) && command_value(value).is_some())
                || (has_command && ARG_KEYS.contains(&key) && !value.is_object())
                || ((PATH_KEYS.contains(&key) || call.path_key == Some(key))
                    && value
                        .as_str()
                        .is_some_and(|p| Some(p.trim()) == call.target_path));
        // An empty string written to a file empties it.
        let empties = !has_command && value.is_string() && is_prose(key);
        if displayed || is_blank(value) && !empties {
            continue;
        }
        if is_blank(value) {
            omissions.blank.insert(key.to_owned());
            // Outside the bulk keys a blank value is only said, so that it never moves the level.
            if !BULK_KEYS.contains(&key) {
                omissions.hidden.push(key.to_owned());
                continue;
            }
        }
        let effect = field_effect(call, has_command, key, value);
        // For a tool that is not a known one, its descriptive text is an argument like any other.
        omissions.summary_is_argument |= call.tool.is_none()
            && TEXT_KEYS.contains(&key)
            && value.as_str().map(str::trim) == call.summary;
        // What is announced instead of shown is still rated.
        // What a file tool writes, or says about it, is no path.
        if matches!(effect, FieldEffect::Announce | FieldEffect::Raise)
            && (!has_command || is_secret_key(key))
            && !call.shapes_a_write(key)
            && let Some(text) = value.as_str()
        {
            rate_as_path(key, text, omissions);
        }
        match effect {
            FieldEffect::Quiet => {}
            // It would be shown as JSON, which hides a split secret from the redactor.
            FieldEffect::Show if !value.is_string() && holds_escapes(value) => {
                omissions.hide(key);
            }
            FieldEffect::Show => {
                let read = SEARCH_KEYS.contains(&key) || is_filter_key(key);
                let value = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                omissions.shown.push(format!("{key}={value}"));
                if !read && fold_key(key) != "exclude" && !call.shapes_a_write(key) {
                    rate_as_path(key, &value, omissions);
                }
            }
            FieldEffect::Announce => omissions.hidden.push(key.to_owned()),
            FieldEffect::Raise => omissions.hide(key),
        }
    }

    // Folders that are all the request's own add nothing; two different ones are ambiguous.
    let own_dir = root.get("cwd").and_then(Value::as_str);
    if folders
        .iter()
        .any(|(_, value)| own_dir.is_none() || value.as_str() != own_dir)
    {
        for (key, value) in folders {
            note_dir(key, value, omissions);
        }
    }
    // Arguments can also talk the classifier down, so each command is rated without them too.
    if !tails.is_empty() {
        let alone = command.iter().map(|cmd| (true, cmd.clone()));
        let others = omissions
            .conflicting
            .iter()
            .map(|(_, cmd)| (false, cmd.clone()));
        omissions.rated.extend(alone.chain(others));
    }

    let with_tails = |cmd: ExtractedCommand| tails.iter().fold(cmd, ExtractedCommand::with_tail);
    // Each conflicting command takes its own copy of the arguments.
    let tail_bytes: usize = tails.iter().map(ArgTail::byte_len).sum();
    let mut copied = 0usize;
    for (key, cmd) in std::mem::take(&mut omissions.conflicting) {
        copied = copied.saturating_add(tail_bytes);
        if copied <= MAX_COPIED_BYTES {
            omissions.conflicting.push((key, with_tails(cmd)));
        } else {
            omissions.not_checked = true;
            omissions.hide(key);
        }
    }
    let command = command.map(with_tails);
    if !tails.is_empty() {
        let own = command.iter().map(|cmd| (true, cmd));
        let others = omissions.conflicting.iter().map(|(_, cmd)| (false, cmd));
        let spaced: Vec<(bool, ExtractedCommand)> = own
            .chain(others)
            .filter_map(|(own, cmd)| cmd.spaced().map(|spaced| (own, spaced)))
            .collect();
        omissions.rated.extend(spaced);
    }
    command
}

/// A key without case, `_` or `-`.
fn fold_key(key: &str) -> String {
    key.chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(crate) fn is_dir_key(key: &str) -> bool {
    DIR_KEYS.contains(&fold_key(key).as_str())
}

/// The words of a key, lowercased: split at punctuation and where lower case turns to upper.
fn key_words(key: &str) -> Vec<String> {
    let mut words = String::with_capacity(key.len());
    let mut after_lower = false;
    for c in key.chars() {
        if after_lower && c.is_ascii_uppercase() {
            words.push('_');
        }
        after_lower = c.is_ascii_lowercase();
        words.push(c.to_ascii_lowercase());
    }
    words
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a key names a secret. A last word `key` counts after another word: `key` alone is mostly
/// an ordinary option, such as a key press or an issue key.
fn is_secret_key(key: &str) -> bool {
    let folded = fold_key(key);
    let words = key_words(key);
    SECRET_KEY_PARTS.iter().any(|part| folded.contains(part))
        || words
            .iter()
            .any(|word| SECRET_KEY_WORDS.contains(&word.as_str()))
        || words.len() > 1 && words.last().is_some_and(|word| word == "key")
}

/// Queues a working folder for display, or hides one that is not a string or is too long.
fn note_dir(key: &str, value: &Value, omissions: &mut Omissions) {
    match value
        .as_str()
        .filter(|dir| dir.len() <= MAX_SHOWN_DIR_BYTES)
    {
        Some(dir) if omissions.dirs.iter().any(|(_, seen)| seen == dir) => {}
        Some(dir) if omissions.dirs.len() < MAX_SHOWN_DIRS => {
            omissions.dirs.push((key.to_owned(), dir.to_owned()));
        }
        _ => omissions.hide(key),
    }
}

/// Characters a folder or field name may show in the notice line: none of them quotes or assigns.
fn is_plain(c: char) -> bool {
    !is_unsafe_invisible_or_control(c)
        && (c.is_alphanumeric()
            || matches!(c, '\u{0300}'..='\u{036f}')
            || matches!(c, '/' | '\\' | ':' | '.' | '_' | '-' | '~' | ' '))
}

/// Whether `text`, without whitespace or case, starts with one of `openers`.
fn opens_with(text: &str, openers: &[&str]) -> bool {
    let head: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .take(12)
        .collect();
    openers.iter().any(|opener| head.starts_with(opener))
}

/// Escapes `[target:` at the start of any line of text. `skip_first` leaves the first line, for text
/// that starts with Termoth's own target prefix or does not start a line.
fn escape_target_lines(text: &str, skip_first: bool, redactor: &Redactor) -> String {
    let lines: Vec<String> = text
        .split('\n')
        .enumerate()
        .map(|(index, line)| {
            let imitates = !(skip_first && index == 0)
                && line
                    .trim_start()
                    .strip_prefix('[')
                    .is_some_and(|rest| opens_with(rest, &["target:"]));
            if imitates {
                line.replacen('[', "\\[", 1)
            } else {
                line.to_owned()
            }
        })
        .collect();
    let escaped = lines.join("\n");
    if escaped == text {
        escaped
    } else {
        redact_text(redactor, &escaped)
    }
}

/// Escapes notice openers in untrusted text with a leading backslash, whatever their spacing.
fn escape_notice_openers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (idx, ch) in text.char_indices() {
        if ch == '[' && opens_with(text.get(idx + 1..).unwrap_or_default(), &NOTICE_OPENERS) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Escapes notice openers. The backslash can complete a secret the daemon would redact, so a
/// changed text is redacted again here, before the cut.
fn escape_untrusted(text: &str, redactor: &Redactor) -> String {
    let escaped = escape_notice_openers(text);
    if escaped == text {
        escaped
    } else {
        redact_text(redactor, &escaped)
    }
}

/// Whether any object of the payload repeats a key, of which parsing keeps only the last value.
pub(crate) struct RepeatedKeys(pub(crate) bool);

impl<'de> Deserialize<'de> for RepeatedKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(RepeatedKeysVisitor)
    }
}

struct RepeatedKeysVisitor;

impl<'de> Visitor<'de> for RepeatedKeysVisitor {
    type Value = RepeatedKeys;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<RepeatedKeys, E> {
        Ok(RepeatedKeys(false))
    }

    fn visit_i64<E>(self, _: i64) -> Result<RepeatedKeys, E> {
        Ok(RepeatedKeys(false))
    }

    fn visit_u64<E>(self, _: u64) -> Result<RepeatedKeys, E> {
        Ok(RepeatedKeys(false))
    }

    fn visit_f64<E>(self, _: f64) -> Result<RepeatedKeys, E> {
        Ok(RepeatedKeys(false))
    }

    fn visit_str<E>(self, _: &str) -> Result<RepeatedKeys, E> {
        Ok(RepeatedKeys(false))
    }

    fn visit_unit<E>(self) -> Result<RepeatedKeys, E> {
        Ok(RepeatedKeys(false))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<RepeatedKeys, A::Error> {
        let mut repeated = false;
        while let Some(item) = seq.next_element::<RepeatedKeys>()? {
            repeated |= item.0;
        }
        Ok(RepeatedKeys(repeated))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RepeatedKeys, A::Error> {
        let mut seen = HashSet::new();
        let mut repeated = false;
        while let Some(key) = map.next_key::<String>()? {
            repeated |= !seen.insert(key);
            repeated |= map.next_value::<RepeatedKeys>()?.0;
        }
        Ok(RepeatedKeys(repeated))
    }
}

pub(crate) fn first_non_empty_str(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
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

fn has_text_item(items: &[Value]) -> bool {
    items
        .iter()
        .any(|item| item.as_str().is_some_and(|s| !s.trim().is_empty()))
}

fn extract_argv_command(items: &[Value]) -> Option<ExtractedCommand> {
    has_text_item(items).then(|| ExtractedCommand::Argv(items.iter().map(argv_item).collect()))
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
            let joined = ExtractedCommand::ShellString(format!("{s} {}", format_posix_argv(args)));
            let joined = classify_extracted_command(&joined, classifier);
            let argv = ExtractedCommand::Argv(shell_argv(s, args));
            let argv = classify_extracted_command(&argv, classifier);
            if argv.level > joined.level {
                argv
            } else {
                joined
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

/// Whether sanitizing `text` for display removes printable characters, as an escape sequence with a
/// body does. Colour codes made of digits and `:` are exempt unless a `#` follows, and so are
/// invisible characters removed one by one. A `;` ends a shell command, so it is not exempt.
fn strips_printable_text(text: &str) -> bool {
    fn printable(text: &str) -> impl Iterator<Item = char> {
        text.chars().filter(|&c| {
            !is_unsafe_invisible_or_control(c) && !matches!(c, '\u{2028}' | '\u{2029}')
        })
    }
    let seven_bit = text.replace('\u{9b}', "\u{1b}[");
    let mut pieces = seven_bit.split("\u{1b}[");
    let mut uncoloured = pieces.next().unwrap_or_default().to_owned();
    for piece in pieces {
        let code_end = piece.trim_start_matches(|c: char| c.is_ascii_digit() || c == ':');
        match code_end.strip_prefix('m') {
            Some(rest)
                if !rest
                    .trim_start_matches(is_unsafe_invisible_or_control)
                    .starts_with('#') =>
            {
                uncoloured.push_str(rest);
            }
            _ => {
                uncoloured.push('[');
                uncoloured.push_str(piece);
            }
        }
    }
    let stripped = strip_terminal_escapes_and_invisibles(text, false);
    !printable(&stripped).eq(printable(&uncoloured))
}

/// The summary, one line except for the line breaks of a command, what its text is and, when it had
/// to be dropped, the part left out of it.
fn build_summary(
    agent: HookAgent,
    event: &HookEventKind,
    extracted: &ExtractedPayload,
    redacted_cmd_display: Option<&str>,
    redactor: &Redactor,
) -> (String, HookDetailKind, Option<&'static str>) {
    let command_kind = if extracted.command_unconfirmed {
        HookDetailKind::Unknown
    } else {
        HookDetailKind::Command
    };
    let prose = prose_fields(extracted, redactor);
    let url = prose
        .as_ref()
        .filter(|_| extracted.tool_name.as_deref() == Some("WebFetch"))
        .and_then(|fields| fields.first())
        .map(|field| field.shown.as_ref());
    let (head, subject, kind) = match (
        extracted.tool_name.as_deref(),
        extracted.explicit_summary.as_deref(),
        redacted_cmd_display,
        extracted.target_path.as_deref(),
    ) {
        (Some(tool), Some(desc), _, _) => {
            (Some(format!("{tool}:")), desc, HookDetailKind::Description)
        }
        (Some(tool), None, None, Some(path)) => {
            (Some(tool.to_owned()), path, HookDetailKind::Unknown)
        }
        (Some(tool), None, Some(cmd), _) => (Some(format!("{tool}:")), cmd, command_kind),
        (None, Some(desc), _, _) => (None, desc, HookDetailKind::Description),
        (None, None, Some(cmd), _) => (None, cmd, command_kind),
        (None, None, None, Some(path)) => (
            Some(event.as_str().to_owned()),
            path,
            HookDetailKind::Unknown,
        ),
        (Some(tool), None, None, None) => match url {
            Some(url) => (Some(tool.to_owned()), url, HookDetailKind::Unknown),
            None => (
                Some(event.as_str().to_owned()),
                tool,
                HookDetailKind::Unknown,
            ),
        },
        (None, None, None, None) => (
            Some(agent.as_str().to_owned()),
            event.as_str(),
            HookDetailKind::Unknown,
        ),
    };
    let line = |part: &str| redact_sanitize_and_bound_line(part, redactor, usize::MAX);
    // A command keeps its line breaks, so that it never reads as one command.
    let mut subject = if extracted.explicit_summary.is_none() && redacted_cmd_display.is_some() {
        redact_text(redactor, subject).trim().to_owned()
    } else {
        line(subject)
    };
    if extracted.explicit_summary.is_none() && redacted_cmd_display.is_none() {
        subject = quote_before_options(subject, extracted);
    }
    let Some(head) = head.map(|head| line(&head)) else {
        return (subject, kind, None);
    };
    if subject.is_empty() {
        (head, kind, None)
    } else if joins_cleanly(redactor, &[&head, &subject], " ") {
        (format!("{head} {subject}"), kind, None)
    } else {
        (subject, kind, Some("tool name"))
    }
}

/// Quotes a redacted path with spaces when options follow it, so that they stay apart.
fn quote_before_options(path: String, extracted: &ExtractedPayload) -> String {
    if extracted.target_path.is_none()
        || extracted.omissions.shown.is_empty()
        || !path.contains(' ')
    {
        return path;
    }
    let mut quoted = String::new();
    append_posix_quoted_arg(&mut quoted, &path);
    quoted
}

/// A field of a tool input that is shown as text rather than as JSON.
struct Prose<'a> {
    label: &'static str,
    /// As received, which is what is checked for hidden and stripped characters.
    raw: &'a str,
    shown: Cow<'a, str>,
    /// `shown` writes out a space or control character of `raw`.
    escaped: bool,
}

/// The fields of a `WebFetch` or a plan whose input holds nothing else.
fn prose_fields<'a>(
    extracted: &'a ExtractedPayload,
    redactor: &Redactor,
) -> Option<Vec<Prose<'a>>> {
    let (first, second, label) = match extracted.tool_name.as_deref()? {
        "WebFetch" => ("url", "prompt", "prompt: "),
        "ExitPlanMode" => ("plan", "planFilePath", "plan file: "),
        _ => return None,
    };
    let input = extracted.fallback_input.as_ref()?.as_object()?;
    let raw = input.get(first)?.as_str()?;
    let (shown, escaped) = if first == "url" {
        let shown = visible_url(raw, redactor);
        let escaped = matches!(shown, Cow::Owned(_));
        (shown, escaped)
    } else {
        (mark_label_lines(raw, false), false)
    };
    let mut fields = vec![Prose {
        label: "",
        raw,
        shown,
        escaped,
    }];
    if let Some(value) = input.get(second) {
        let raw = value.as_str()?;
        fields.push(Prose {
            label,
            raw,
            shown: mark_label_lines(raw, true),
            escaped: false,
        });
    }
    if input.len() != fields.len() {
        return None;
    }
    let lines: Vec<String> = fields
        .iter()
        .map(|field| format!("{}{}", field.label, field.shown))
        .collect();
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    joins_cleanly(redactor, &lines, "\n").then_some(fields)
}

/// `text` with a backslash before each line that reads like the label of a field, so that it never
/// looks like one. `skip_first` leaves the first line, which follows Termoth's own label.
fn mark_label_lines(text: &str, skip_first: bool) -> Cow<'_, str> {
    let breaks = |ch| matches!(ch, '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let mut out = String::with_capacity(text.len());
    let mut marked = false;
    for (index, line) in text.split_inclusive(breaks).enumerate() {
        let seen = strip_terminal_escapes_and_invisibles(line, true);
        if !(skip_first && index == 0) && opens_with(&seen, &["prompt:", "planfile:"]) {
            out.push('\\');
            marked = true;
        }
        out.push_str(line);
    }
    if marked {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(text)
    }
}

/// `url` with every space and character that cannot be seen written as its escape. When the normal
/// redaction of the value as received hides any of it, what is written out is that redaction.
fn visible_url<'a>(url: &'a str, redactor: &Redactor) -> Cow<'a, str> {
    let breaks = |ch: char| ch.is_whitespace() || is_unsafe_invisible_or_control(ch);
    let trimmed = url.trim();
    if !trimmed.contains(breaks) {
        return Cow::Borrowed(trimmed);
    }
    let (redacted, hidden) = redactor.redact_and_sanitize_with_count(url, false, usize::MAX);
    let shown = if hidden > 0 { redacted.trim() } else { trimmed };
    let mut out = String::new();
    for ch in shown.chars() {
        if breaks(ch) {
            out.extend(ch.escape_unicode());
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// The command text in two parts: what leads it, with its name if it can be left out, and the rest.
fn command_parts(
    extracted: &ExtractedPayload,
    redacted_cmd_display: Option<&str>,
    redactor: &Redactor,
) -> (Option<(String, &'static str)>, String) {
    let line = |part: &str| redact_sanitize_and_bound_line(part, redactor, usize::MAX);
    match (redacted_cmd_display, extracted.target_path.as_deref()) {
        (Some(cmd), Some(path)) => {
            let safe_path = redact_and_sanitize_target_bracket(path, redactor);
            let prefix = format!("[target: {safe_path}]");
            (Some((prefix, "target path")), redact_trimmed(cmd, redactor))
        }
        (Some(cmd), None) => (None, redact_trimmed(cmd, redactor)),
        (None, Some(path)) => {
            let tool = extracted.tool_name.as_deref();
            (tool.map(|tool| (line(tool), "tool name")), line(path))
        }
        (None, None) => {
            let input = prose_fields(extracted, redactor)
                .map(|fields| {
                    let lines: Vec<String> = fields
                        .iter()
                        .map(|field| format!("{}{}", field.label, field.shown))
                        .collect();
                    lines.join("\n")
                })
                .or_else(|| {
                    extracted
                        .fallback_input
                        .as_ref()
                        .map(|input| redact_strings(redactor, input).to_string())
                });
            let fallback = input
                .as_deref()
                .or(extracted.explicit_summary.as_deref())
                .or(extracted.tool_name.as_deref())
                .unwrap_or_default();
            (None, redact_trimmed(fallback, redactor))
        }
    }
}

/// The command text with both parts, as long as the protocol carries it.
fn whole_command_text(
    extracted: &ExtractedPayload,
    redacted_cmd_display: Option<&str>,
    redactor: &Redactor,
) -> String {
    let text = match command_parts(extracted, redacted_cmd_display, redactor) {
        (Some((head, _)), rest) if rest.is_empty() => head,
        (Some((head, _)), rest) => format!("{head} {rest}"),
        (None, rest) => rest,
    };
    truncate_utf8_bytes(&text, MAX_PROTOCOL_TEXT_BYTES)
}

/// The command text and, when it had to be dropped, the part left out of it.
fn build_redacted_command(
    extracted: &ExtractedPayload,
    redacted_cmd_display: Option<&str>,
    redactor: &Redactor,
) -> (String, Option<&'static str>) {
    let (head, mut rest) = command_parts(extracted, redacted_cmd_display, redactor);
    if redacted_cmd_display.is_none() {
        rest = quote_before_options(rest, extracted);
    }
    let escaped = |text: String| escape_target_lines(&text, false, redactor);
    let Some((head, name)) = head else {
        return (escaped(rest), None);
    };
    // Only a command with a path is led by Termoth's own target prefix.
    let own_prefix = redacted_cmd_display.is_some();
    let text = if rest.is_empty() {
        head
    } else if joins_cleanly(redactor, &[&head, &rest], " ") {
        format!("{head} {rest}")
    } else {
        return (escaped(rest), Some(name));
    };
    (escape_target_lines(&text, own_prefix, redactor), None)
}

/// Builds the notice line: conflicts, working folder and what is not shown. Empty when none apply.
///
/// It is always the first line of the command text and the start of the summary.
fn announcement(
    omissions: &Omissions,
    cut: bool,
    dir_bytes: usize,
    redactor: &Redactor,
) -> Vec<String> {
    let label = |name: &str| {
        let safe: String = redactor
            .redact_and_sanitize(name, true, usize::MAX)
            .chars()
            .map(|c| {
                if is_plain(c) || matches!(c, '(' | ')') {
                    c
                } else {
                    '?'
                }
            })
            .collect();
        let safe = collapse_single_line_whitespace(&safe);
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
    parts.extend(omissions.dirs.iter().map(|(_, dir)| {
        if dir.len() > dir_bytes {
            let tail = suffix_utf8_bytes(dir, dir_bytes);
            // A cut can leave a `]` that would close the notice early.
            if brackets_balanced(tail) {
                format!("[in: ...{tail}]")
            } else {
                format!("[in: ...{}]", tail.replace(['[', ']'], "?"))
            }
        } else {
            format!("[in: {dir}]")
        }
    }));
    // A `CommandLine` goes first, then hidden characters, and blank fields last, so that a cut list
    // keeps the names that matter most.
    let mut ordered: Vec<&String> = omissions.hidden.iter().collect();
    ordered.sort_by_key(|&name| (!is_command_line_key(name), omissions.blank.contains(name)));
    let mut names: Vec<String> = ordered
        .iter()
        .map(|name| {
            let name = label(name);
            if name.eq_ignore_ascii_case(HIDDEN_CHARACTERS) {
                format!("{name} (field)")
            } else {
                name
            }
        })
        .collect();
    if omissions.hidden_characters {
        let after = ordered.partition_point(|name| is_command_line_key(name));
        names.insert(after, HIDDEN_CHARACTERS.to_owned());
    }
    for (set, text) in [
        (omissions.not_checked, NOT_CHECKED),
        (omissions.hidden_command_text, HIDDEN_COMMAND_TEXT),
        (omissions.altered_text, ALTERED_TEXT),
    ] {
        if set {
            let after = ordered.partition_point(|name| is_command_line_key(name));
            names.insert(after, text.to_owned());
        }
    }
    let more = names.len().saturating_sub(MAX_ANNOUNCED_NAMES);
    names.truncate(MAX_ANNOUNCED_NAMES);
    if more > 0 {
        names.push(format!("+{more} more"));
    }
    if cut {
        names.push("rest of text".to_owned());
    }
    if !names.is_empty() {
        parts.push(format!("[not shown: {}]", names.join(", ")));
    }
    parts
}

/// A notice line, its parts, and the part of its text that fits after it.
struct Fitted {
    parts: Vec<String>,
    notice: String,
    kept: String,
    cut: bool,
}

fn fit(omissions: &Omissions, text: &str, dir_bytes: usize, redactor: &Redactor) -> Fitted {
    let mut parts = announcement(omissions, false, dir_bytes, redactor);
    let cut = text.len() > room_after(&parts.join(" "));
    if cut {
        parts = announcement(omissions, true, dir_bytes, redactor);
    }
    let notice = parts.join(" ");
    let kept = truncate_utf8_bytes(text, room_after(&notice));
    Fitted {
        parts,
        notice,
        kept,
        cut,
    }
}

/// A folder the notice line may name: it cannot quote, assign, or close or forge a notice.
fn is_shown_dir(dir: &str, redactor: &Redactor) -> bool {
    dir.chars().all(|c| is_plain(c) || "@()+[]&,#".contains(c))
        && brackets_balanced(dir)
        && escape_notice_openers(dir) == dir
        && redactor.redact_and_sanitize(dir, true, usize::MAX) == dir
}

fn brackets_balanced(text: &str) -> bool {
    text.chars().try_fold(0usize, |depth, c| match c {
        '[' => Some(depth + 1),
        ']' => depth.checked_sub(1),
        _ => Some(depth),
    }) == Some(0)
}

/// The two approval texts as sent to the daemon.
struct ApprovalTexts {
    command: String,
    summary: String,
    command_cut: bool,
}

/// Lays out the command and summary behind the notice line.
fn compose_texts(
    omissions: &mut Omissions,
    mut command: String,
    summary: &str,
    command_runs: bool,
    redactor: &Redactor,
) -> ApprovalTexts {
    for (key, dir) in std::mem::take(&mut omissions.dirs) {
        if is_shown_dir(&dir, redactor) {
            omissions.dirs.push((key, dir));
        } else {
            omissions.hide(key);
        }
    }

    let mut unshown = Vec::new();
    let mut shown = 0usize;
    for (key, cmd) in &omissions.conflicting {
        let display = cmd.format_redacted_display(redactor);
        let display = escape_target_lines(display.trim(), true, redactor);
        let line = format!("{key}: {}", escape_untrusted(&display, redactor));
        // The second separator stops a match left open by the text above from taking the label.
        let separator = ["\n", "\n| "]
            .into_iter()
            .filter(|_| shown < MAX_SHOWN_CONFLICTS)
            .find(|separator| joins_cleanly(redactor, &[&command, &line], separator));
        if let Some(separator) = separator {
            command.push_str(separator);
            command.push_str(&line);
            shown += 1;
        } else {
            unshown.push(*key);
        }
    }
    for key in unshown {
        omissions.hide(key);
    }
    // Read on the whole text to be shown, before any cut.
    omissions.hidden_command_text |= command_runs && holds_marker(&command)
        || omissions.summary_is_argument && holds_marker(summary);

    let mut body = fit(omissions, &command, MAX_SHOWN_DIR_BYTES, redactor);
    let mut line = fit(omissions, summary, MAX_SUMMARY_DIR_BYTES, redactor);
    let clean = |fitted: &Fitted, separator: &str| {
        let parts: Vec<&str> = fitted.parts.iter().map(String::as_str).collect();
        parts.is_empty()
            || joins_cleanly(redactor, &parts, " ")
                && joins_cleanly(redactor, &[&fitted.notice, &fitted.kept], separator)
    };
    if !clean(&body, "\n") || !clean(&line, " ") {
        // Name nothing taken from the request.
        let had_fields = !omissions.hidden.is_empty();
        omissions.hidden.clear();
        if !omissions.dirs.is_empty() {
            omissions.dirs.clear();
            omissions.hide("folder");
        }
        if had_fields {
            omissions.hide("other fields");
        }
        body = fit(omissions, &command, MAX_SHOWN_DIR_BYTES, redactor);
        line = fit(omissions, summary, MAX_SUMMARY_DIR_BYTES, redactor);
    }

    ApprovalTexts {
        command: if body.notice.is_empty() {
            body.kept
        } else {
            format!("{}\n{}", body.notice, body.kept)
        },
        summary: if line.notice.is_empty() {
            line.kept
        } else {
            format!("{} {}", line.notice, line.kept)
        },
        command_cut: body.cut,
    }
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
