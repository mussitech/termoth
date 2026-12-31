use std::fmt;

use regex_automata::MatchKind as RegexMatchKind;
use regex_automata::meta::{Builder as MetaBuilder, Config as MetaConfig, Regex as MetaRegex};
use serde::{Deserialize, Serialize};

use crate::RedactError;

/// Explicit NFA compile memory ceiling (8 MiB) for command risk automata.
const MAX_NFA_SIZE_BYTES: usize = 8 * 1024 * 1024;

/// Explicit full-DFA compile memory ceiling (64 KiB) for command risk automata.
const MAX_DFA_SIZE_BYTES: usize = 64 * 1024;

/// Maximum recursive expansion depth for `sh -c "..."` / `bash -c "..."` subcommands.
const MAX_SUBCOMMAND_DEPTH: u8 = 2;

/// Severity level for a command or filesystem write target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RiskLevel {
    /// Routine operation with no elevated risk indicators.
    Normal,
    /// Potentially disruptive or sensitive operation warranting extra visibility.
    Elevated,
    /// Destructive, irreversible, or credential-exposing operation requiring explicit approval.
    Critical,
}

/// Classification category for a risk finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RiskCategory {
    RecursiveDelete,
    ForceGitPush,
    DestructiveSql,
    InsecurePermissions,
    SensitivePathAccess,
    ProductionDeploy,
    RawDiskWrite,
    ShellPipeExecution,
}

/// A single matched risk rule and human-readable explanation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskFinding {
    pub level: RiskLevel,
    pub category: RiskCategory,
    pub reason: String,
}

/// Aggregated risk verdict for a command or path write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskAssessment {
    pub level: RiskLevel,
    pub findings: Vec<RiskFinding>,
}

impl RiskAssessment {
    /// Returns `true` when no elevated or critical risk was detected.
    pub fn is_safe(&self) -> bool {
        self.level == RiskLevel::Normal
    }

    /// Returns `true` when the assessment warrants interactive confirmation.
    pub fn requires_approval(&self) -> bool {
        self.level >= RiskLevel::Elevated
    }

    /// Returns the reason for the highest-severity finding, if any.
    pub fn primary_reason(&self) -> Option<&str> {
        self.findings
            .iter()
            .max_by_key(|finding| finding.level)
            .map(|finding| finding.reason.as_str())
    }
}

struct RegexRiskRule {
    level: RiskLevel,
    category: RiskCategory,
    reason: &'static str,
    pattern: &'static str,
}

const SQL_RISK_RULES: &[RegexRiskRule] = &[
    RegexRiskRule {
        level: RiskLevel::Critical,
        category: RiskCategory::DestructiveSql,
        reason: "Destructive SQL DDL/DML statement (DROP TABLE/DATABASE/SCHEMA or TRUNCATE)",
        pattern: r#"(?i)\b(?:DROP\s+(?:TABLE|DATABASE|SCHEMA)|TRUNCATE\s+(?:TABLE\s+|ONLY\s+)?[a-z_"`][a-z0-9_."`]*)"#,
    },
    RegexRiskRule {
        level: RiskLevel::Elevated,
        category: RiskCategory::DestructiveSql,
        reason: "Unfiltered SQL DELETE FROM without a WHERE clause",
        pattern: r#"(?i)\bDELETE\s+FROM\s+[a-z0-9_."`]+(?:\s*;|\s*["']?\s*$)"#,
    },
];

const SHELL_PIPE_RULES: &[RegexRiskRule] = &[
    RegexRiskRule {
        level: RiskLevel::Elevated,
        category: RiskCategory::ShellPipeExecution,
        reason: "Piping remote download directly into a shell interpreter",
        pattern: r"(?i)\b(?:curl|wget)\b[^\r\n]*\|\s*(?:sudo\b[^|\r\n]*\s+|env\s+|command\s+)?(?:/[^\s|]*/)?(?:(?:ba|z|da|a|k|fi|t?c)?sh|pwsh|powershell)\b",
    },
    RegexRiskRule {
        level: RiskLevel::Elevated,
        category: RiskCategory::ShellPipeExecution,
        reason: "Executing remote download via shell process substitution",
        pattern: r"(?i)(?:\b(?:sudo\b[^\r\n]*\s+)?(?:/[^\s|]*/)?(?:(?:ba|z|da|a|k|fi|t?c)?sh|source)\b|(?:^|[;\n|&]\s*)\.)\s+[^\r\n]*<\(\s*(?:curl|wget)\b",
    },
];

const REASON_RECURSIVE_DELETE: &str =
    "Recursive forced deletion (rm -rf / Remove-Item -Recurse -Force)";
const REASON_FORCE_GIT_PUSH: &str = "Force git push can overwrite remote commit history";
const REASON_FORCE_LEASE_GIT_PUSH: &str =
    "Force-with-lease git push rewrites remote branch history";
const REASON_HARD_GIT_RESET: &str = "Hard git reset discards uncommitted local changes";
const REASON_INSECURE_PERMISSIONS: &str =
    "World-writable permission grant (chmod 777 / 666 / a+rwx)";
const REASON_RAW_DISK_WRITE: &str = "Raw block device formatting or direct disk overwrite";
const REASON_PRODUCTION_DEPLOY: &str = "Production infrastructure or deployment command";

/// Linear-time classifier for destructive shell commands and sensitive write paths.
///
/// # Security Model
///
/// `RiskClassifier` is a **defense-in-depth UI risk escalation** heuristic designed to
/// surface interactive approval prompts before high-impact commands or credential writes.
/// It is **not** an OS sandbox, security boundary, or command execution filter: aliases,
/// shell variable expansion, encoded scripts, or binary payloads can bypass syntactic
/// inspection and must be constrained by OS-level permissions and sandboxing.
pub struct RiskClassifier {
    sql_regex: MetaRegex,
    shell_pipe_regex: MetaRegex,
}

impl fmt::Debug for RiskClassifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RiskClassifier")
            .field("sql_rule_count", &SQL_RISK_RULES.len())
            .field("shell_pipe_rule_count", &SHELL_PIPE_RULES.len())
            .finish_non_exhaustive()
    }
}

impl RiskClassifier {
    /// Builds the default destructive command and sensitive path classifier.
    pub fn new() -> Result<Self, RedactError> {
        let config = MetaConfig::new()
            .match_kind(RegexMatchKind::LeftmostFirst)
            .nfa_size_limit(Some(MAX_NFA_SIZE_BYTES))
            .dfa_size_limit(Some(MAX_DFA_SIZE_BYTES));

        let sql_patterns: Vec<&str> = SQL_RISK_RULES.iter().map(|rule| rule.pattern).collect();
        let sql_regex = MetaBuilder::new()
            .configure(config.clone())
            .build_many(&sql_patterns)?;

        let pipe_patterns: Vec<&str> = SHELL_PIPE_RULES.iter().map(|rule| rule.pattern).collect();
        let shell_pipe_regex = MetaBuilder::new()
            .configure(config)
            .build_many(&pipe_patterns)?;

        Ok(Self {
            sql_regex,
            shell_pipe_regex,
        })
    }

    /// Evaluates a shell command string and returns all matched risk findings.
    pub fn classify_command(&self, command: &str) -> RiskAssessment {
        if command.trim().is_empty() {
            return RiskAssessment {
                level: RiskLevel::Normal,
                findings: Vec::new(),
            };
        }

        let mut findings = Vec::new();
        let mut highest = RiskLevel::Normal;
        self.evaluate_command_recursive(command, 0, &mut findings, &mut highest);

        RiskAssessment {
            level: highest,
            findings,
        }
    }

    /// Evaluates a target filesystem path for write sensitivity (supports Unix and Windows paths).
    ///
    /// Normalizes path separators, strips NTFS Alternate Data Streams (`:...`), collapses
    /// duplicate slashes, resolves lexical `.` / `..` segments, and trims trailing slashes
    /// and Windows trailing dots before matching sensitive targets.
    pub fn classify_path_write(&self, path: &str) -> RiskAssessment {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return RiskAssessment {
                level: RiskLevel::Normal,
                findings: Vec::new(),
            };
        }

        let normalized = normalize_path(trimmed);
        if normalized.path.is_empty() {
            return RiskAssessment {
                level: RiskLevel::Normal,
                findings: Vec::new(),
            };
        }

        let mut findings = Vec::new();
        let mut highest = RiskLevel::Normal;

        if is_sensitive_env_file(&normalized.file_name) {
            push_finding(
                &mut findings,
                &mut highest,
                RiskLevel::Critical,
                RiskCategory::SensitivePathAccess,
                "Write targets .env secret file",
            );
        }

        if is_ssh_path(&normalized.path, &normalized.file_name) {
            push_finding(
                &mut findings,
                &mut highest,
                RiskLevel::Critical,
                RiskCategory::SensitivePathAccess,
                "Write targets SSH key or SSH configuration path",
            );
        }

        if is_cloud_or_credential_store(&normalized.path, &normalized.file_name) {
            push_finding(
                &mut findings,
                &mut highest,
                RiskLevel::Critical,
                RiskCategory::SensitivePathAccess,
                "Write targets cloud or credential store path",
            );
        }

        if is_key_material_extension(&normalized.file_name) {
            push_finding(
                &mut findings,
                &mut highest,
                RiskLevel::Elevated,
                RiskCategory::SensitivePathAccess,
                "Write targets private key or keystore file",
            );
        }

        RiskAssessment {
            level: highest,
            findings,
        }
    }

    fn evaluate_command_recursive(
        &self,
        command: &str,
        depth: u8,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) {
        let preprocessed = preprocess_command(command);
        if preprocessed.trim().is_empty() {
            return;
        }

        // Cross-segment pipe / process-substitution checks run on the full preprocessed command.
        for matched in self.shell_pipe_regex.find_iter(&preprocessed) {
            if let Some(rule) = SHELL_PIPE_RULES.get(matched.pattern().as_usize()) {
                push_finding(findings, highest, rule.level, rule.category, rule.reason);
            }
        }

        for segment in split_command_segments(&preprocessed) {
            self.evaluate_segment(segment, depth, findings, highest);
        }
    }

    fn evaluate_segment(
        &self,
        segment: &str,
        depth: u8,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) {
        let tokens = tokenize_segment(segment);
        if tokens.is_empty() {
            return;
        }

        // Inspect all output redirection targets independently of the command verb.
        let mut cmd_tokens: Vec<SegmentToken<'_>> = Vec::with_capacity(tokens.len());
        let mut idx = 0usize;
        while let Some(&tok) = tokens.get(idx) {
            if tok.is_redirect {
                idx += 1;
                if let Some(&target) = tokens.get(idx)
                    && !target.is_redirect
                {
                    idx += 1;
                    if !target.text.starts_with('&') && target.text != "-" {
                        if is_raw_block_device(target.text) {
                            push_finding(
                                findings,
                                highest,
                                RiskLevel::Critical,
                                RiskCategory::RawDiskWrite,
                                REASON_RAW_DISK_WRITE,
                            );
                        } else {
                            self.merge_path_assessment(target.text, findings, highest);
                        }
                    }
                }
                continue;
            }
            cmd_tokens.push(tok);
            idx += 1;
        }

        let Some((verb_idx, verb)) = resolve_command_verb(&cmd_tokens) else {
            return;
        };
        let args = cmd_tokens.get(verb_idx + 1..).unwrap_or_default();

        // Skip SQL regexes only on non-executing git metadata subcommands (commit/tag/log/notes)
        // so messages like `git commit -m "drop table migration"` do not false-trigger.
        let is_git_metadata_cmd = verb == "git"
            && find_git_subcommand(args).is_some_and(|(sub, _)| {
                matches!(
                    sub.to_ascii_lowercase().as_str(),
                    "commit" | "tag" | "log" | "shortlog" | "notes"
                )
            });
        if !is_git_metadata_cmd {
            for matched in self.sql_regex.find_iter(segment) {
                if let Some(rule) = SQL_RISK_RULES.get(matched.pattern().as_usize()) {
                    push_finding(findings, highest, rule.level, rule.category, rule.reason);
                }
            }
        }

        match verb.as_str() {
            "rm" => {
                if has_rm_recursive_and_force(args) {
                    push_finding(
                        findings,
                        highest,
                        RiskLevel::Critical,
                        RiskCategory::RecursiveDelete,
                        REASON_RECURSIVE_DELETE,
                    );
                }
                for arg in non_flag_args(args, &[]) {
                    self.merge_path_assessment(arg, findings, highest);
                }
            }
            "remove-item" => {
                if has_powershell_remove_recurse_and_force(args) {
                    push_finding(
                        findings,
                        highest,
                        RiskLevel::Critical,
                        RiskCategory::RecursiveDelete,
                        REASON_RECURSIVE_DELETE,
                    );
                }
                for arg in non_flag_args(args, &[]) {
                    self.merge_path_assessment(arg, findings, highest);
                }
            }
            "git" => {
                if let Some((sub, sub_args)) = find_git_subcommand(args) {
                    match sub.to_ascii_lowercase().as_str() {
                        "push" => match classify_git_push(sub_args) {
                            GitPushRisk::Force => push_finding(
                                findings,
                                highest,
                                RiskLevel::Critical,
                                RiskCategory::ForceGitPush,
                                REASON_FORCE_GIT_PUSH,
                            ),
                            GitPushRisk::ForceWithLease => push_finding(
                                findings,
                                highest,
                                RiskLevel::Elevated,
                                RiskCategory::ForceGitPush,
                                REASON_FORCE_LEASE_GIT_PUSH,
                            ),
                            GitPushRisk::Normal => {}
                        },
                        "reset" => {
                            if has_flag_before_double_dash(sub_args, "--hard") {
                                push_finding(
                                    findings,
                                    highest,
                                    RiskLevel::Elevated,
                                    RiskCategory::ForceGitPush,
                                    REASON_HARD_GIT_RESET,
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
            "chmod" => {
                let mut pos = non_flag_args(args, &["--reference"]);
                if !has_chmod_reference_flag(args)
                    && let Some(mode) = pos.next()
                    && is_insecure_chmod_mode(mode)
                {
                    push_finding(
                        findings,
                        highest,
                        RiskLevel::Critical,
                        RiskCategory::InsecurePermissions,
                        REASON_INSECURE_PERMISSIONS,
                    );
                }
                for target in pos {
                    self.merge_path_assessment(target, findings, highest);
                }
            }
            v if v == "wipefs" || v == "mkfs" || v.starts_with("mkfs.") => {
                push_finding(
                    findings,
                    highest,
                    RiskLevel::Critical,
                    RiskCategory::RawDiskWrite,
                    REASON_RAW_DISK_WRITE,
                );
            }
            "dd" => {
                for tok in args {
                    if let Some(target) = strip_prefix_ascii_ci(tok.text, "of=") {
                        if is_dd_raw_device_target(target) {
                            push_finding(
                                findings,
                                highest,
                                RiskLevel::Critical,
                                RiskCategory::RawDiskWrite,
                                REASON_RAW_DISK_WRITE,
                            );
                        } else {
                            self.merge_path_assessment(target, findings, highest);
                        }
                    }
                }
            }
            "tee" | "cp" | "mv" | "chown" | "install" | "ln" => {
                let skip_flags: &[&str] = match verb.as_str() {
                    "install" => &["-m", "-o", "-g", "-t", "-S"],
                    "cp" | "mv" | "ln" => &["-t", "-S"],
                    _ => &[],
                };
                for target in non_flag_args(args, skip_flags) {
                    if is_raw_block_device(target) {
                        push_finding(
                            findings,
                            highest,
                            RiskLevel::Critical,
                            RiskCategory::RawDiskWrite,
                            REASON_RAW_DISK_WRITE,
                        );
                    } else {
                        self.merge_path_assessment(target, findings, highest);
                    }
                }
            }
            "sed" | "perl" => {
                if has_in_place_flag(args) {
                    for target in non_flag_args(args, &["-e", "-f", "--expression", "--file"]) {
                        self.merge_path_assessment(target, findings, highest);
                    }
                }
            }
            "truncate" => {
                for target in non_flag_args(args, &["-s", "--size", "-r", "--reference"]) {
                    self.merge_path_assessment(target, findings, highest);
                }
            }
            "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "pwsh" | "powershell" => {
                if depth < MAX_SUBCOMMAND_DEPTH
                    && let Some(inner) = extract_shell_inline_script(args)
                {
                    self.evaluate_command_recursive(inner, depth + 1, findings, highest);
                }
            }
            _ => {}
        }

        if is_production_deploy_command(&verb, args) {
            push_finding(
                findings,
                highest,
                RiskLevel::Critical,
                RiskCategory::ProductionDeploy,
                REASON_PRODUCTION_DEPLOY,
            );
        }
    }

    fn merge_path_assessment(
        &self,
        path: &str,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) {
        let assessment = self.classify_path_write(path);
        for finding in assessment.findings {
            push_finding(
                findings,
                highest,
                finding.level,
                finding.category,
                &finding.reason,
            );
        }
    }
}

fn push_finding(
    findings: &mut Vec<RiskFinding>,
    highest: &mut RiskLevel,
    level: RiskLevel,
    category: RiskCategory,
    reason: &str,
) {
    if findings
        .iter()
        .any(|f| f.category == category && f.level == level && f.reason == reason)
    {
        return;
    }
    if level > *highest {
        *highest = level;
    }
    findings.push(RiskFinding {
        level,
        category,
        reason: reason.to_owned(),
    });
}

#[derive(Debug, Clone, Copy)]
struct SegmentToken<'a> {
    text: &'a str,
    was_quoted: bool,
    is_redirect: bool,
}

/// Joins `\<newline>` shell line continuations and strips simple single/double quote wrappers
/// around whitespace-free command/argument tokens (such as `'rm'`, `"git"`, `"/dev/sda"`).
fn preprocess_command(command: &str) -> String {
    let joined = join_line_continuations(command);
    strip_simple_token_quotes(&joined)
}

fn join_line_continuations(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while let Some(&b) = bytes.get(i) {
        if b == b'\\' {
            if bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'\r') && bytes.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
        }
        if let Some(ch) = input.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn strip_simple_token_quotes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while let Some(&b) = bytes.get(i) {
        if b == b'\'' || b == b'"' {
            let quote = b;
            let mut j = i + 1;
            let mut closed = false;
            let mut has_space_or_meta = false;

            while let Some(&c) = bytes.get(j) {
                if quote == b'"'
                    && c == b'\\'
                    && let Some(&next) = bytes.get(j + 1)
                    && next.is_ascii()
                {
                    if next.is_ascii_whitespace() {
                        has_space_or_meta = true;
                    }
                    j += 2;
                    continue;
                }
                if c == quote {
                    closed = true;
                    break;
                }
                if c.is_ascii_whitespace()
                    || matches!(c, b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')')
                {
                    has_space_or_meta = true;
                }
                j += 1;
            }

            if closed && !has_space_or_meta {
                if let Some(inner) = input.get(i + 1..j) {
                    out.push_str(inner);
                }
                i = j + 1;
                continue;
            }

            if closed {
                if let Some(segment) = input.get(i..=j) {
                    out.push_str(segment);
                }
                i = j + 1;
                continue;
            }
        }

        if let Some(ch) = input.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn push_segment<'a>(segments: &mut Vec<&'a str>, cmd: &'a str, start: usize, end: usize) {
    if let Some(seg) = cmd.get(start..end).map(str::trim)
        && !seg.is_empty()
    {
        segments.push(seg);
    }
}

/// Splits a preprocessed command into simple command segments on top-level shell separators
/// (`;`, `\n`, `&&`, `||`, `|`, background `&`, `$(`, `)`, and backticks), respecting quotes.
fn split_command_segments(cmd: &str) -> Vec<&str> {
    let bytes = cmd.as_bytes();
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while let Some(&b) = bytes.get(i) {
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' && bytes.get(i + 1).is_some_and(u8::is_ascii) {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }

        match b {
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b';' | b'\n' | b'\r' | b')' | b'`' => {
                push_segment(&mut segments, cmd, start, i);
                i += 1;
                start = i;
            }
            b'$' if bytes.get(i + 1) == Some(&b'(') => {
                push_segment(&mut segments, cmd, start, i);
                i += 2;
                start = i;
            }
            b'|' => {
                let prev_is_gt = i > 0 && bytes.get(i - 1) == Some(&b'>');
                if prev_is_gt {
                    i += 1;
                    continue;
                }
                push_segment(&mut segments, cmd, start, i);
                i += if bytes.get(i + 1) == Some(&b'|') {
                    2
                } else {
                    1
                };
                start = i;
            }
            b'&' => {
                if bytes.get(i + 1) == Some(&b'&') {
                    push_segment(&mut segments, cmd, start, i);
                    i += 2;
                    start = i;
                    continue;
                }
                let prev_is_gt = i > 0 && bytes.get(i - 1) == Some(&b'>');
                let next_is_gt = bytes.get(i + 1) == Some(&b'>');
                if prev_is_gt || next_is_gt {
                    i += 1;
                    continue;
                }
                push_segment(&mut segments, cmd, start, i);
                i += 1;
                start = i;
            }
            _ => {
                i += 1;
            }
        }
    }

    push_segment(&mut segments, cmd, start, cmd.len());
    segments
}

fn match_redirect_operator(bytes: &[u8], i: usize) -> Option<usize> {
    match bytes.get(i) {
        Some(&b'>') => {
            if matches!(bytes.get(i + 1), Some(b'>' | b'|')) {
                Some(i + 2)
            } else {
                Some(i + 1)
            }
        }
        Some(&b) if b == b'&' || b.is_ascii_digit() => {
            if bytes.get(i + 1) == Some(&b'>') {
                if matches!(bytes.get(i + 2), Some(b'>' | b'|')) {
                    Some(i + 3)
                } else {
                    Some(i + 2)
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

fn tokenize_segment(segment: &str) -> Vec<SegmentToken<'_>> {
    let bytes = segment.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        while let Some(&b) = bytes.get(i) {
            if b.is_ascii_whitespace() {
                i += 1;
            } else {
                break;
            }
        }
        let Some(&b) = bytes.get(i) else {
            break;
        };

        if let Some(next_i) = match_redirect_operator(bytes, i) {
            if let Some(op) = segment.get(i..next_i) {
                tokens.push(SegmentToken {
                    text: op,
                    was_quoted: false,
                    is_redirect: true,
                });
            }
            i = next_i;
            continue;
        }

        if b == b'\'' || b == b'"' {
            let quote = b;
            let start = i + 1;
            i += 1;
            while let Some(&c) = bytes.get(i) {
                if quote == b'"' && c == b'\\' && bytes.get(i + 1).is_some_and(u8::is_ascii) {
                    i += 2;
                    continue;
                }
                if c == quote {
                    break;
                }
                i += 1;
            }
            let end = i;
            if bytes.get(i) == Some(&quote) {
                i += 1;
            }
            if let Some(inner) = segment.get(start..end) {
                tokens.push(SegmentToken {
                    text: inner,
                    was_quoted: true,
                    is_redirect: false,
                });
            }
            continue;
        }

        let start = i;
        while let Some(&c) = bytes.get(i) {
            if c.is_ascii_whitespace() || c == b'>' {
                break;
            }
            if c == b'\'' || c == b'"' {
                let quote = c;
                i += 1;
                while let Some(&q) = bytes.get(i) {
                    if quote == b'"' && q == b'\\' && bytes.get(i + 1).is_some_and(u8::is_ascii) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    if q == quote {
                        break;
                    }
                }
                continue;
            }
            i += 1;
        }
        if let Some(word) = segment.get(start..i)
            && !word.is_empty()
        {
            tokens.push(SegmentToken {
                text: word,
                was_quoted: false,
                is_redirect: false,
            });
        }
    }

    tokens
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _value)) = token.split_once('=') else {
        return false;
    };
    name.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn command_basename(token: &str) -> String {
    // Strip shell alias-bypass leading backslash (e.g. `\rm`), without breaking UNC/Windows paths.
    let unescaped = if !token.contains('/') && !token.contains(':') && !token.starts_with(r"\\") {
        token.strip_prefix('\\').unwrap_or(token)
    } else {
        token
    };
    let last = unescaped.rsplit(['/', '\\']).next().unwrap_or(unescaped);
    let lower = last.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

fn skip_wrapper_flags(
    tokens: &[SegmentToken<'_>],
    mut idx: usize,
    value_flags: &[&str],
    skip_env: bool,
) -> usize {
    while let Some(tok) = tokens.get(idx) {
        if tok.text == "--" {
            return idx + 1;
        }
        if value_flags.contains(&tok.text) {
            idx += 2;
        } else if tok.text.starts_with('-')
            || (skip_env && !tok.was_quoted && is_env_assignment(tok.text))
        {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

fn resolve_command_verb(tokens: &[SegmentToken<'_>]) -> Option<(usize, String)> {
    let mut idx = 0usize;
    while let Some(tok) = tokens.get(idx) {
        if !tok.was_quoted && is_env_assignment(tok.text) {
            idx += 1;
            continue;
        }
        let base = command_basename(tok.text);
        match base.as_str() {
            "sudo" | "doas" => {
                idx = skip_wrapper_flags(
                    tokens,
                    idx + 1,
                    &["-u", "-g", "-h", "-p", "-C", "-r", "-t"],
                    false,
                );
            }
            "env" => {
                idx = skip_wrapper_flags(tokens, idx + 1, &["-u", "-C", "-S"], true);
            }
            "command" | "nohup" | "time" => {
                idx = skip_wrapper_flags(tokens, idx + 1, &[], false);
            }
            "nice" => {
                idx = skip_wrapper_flags(tokens, idx + 1, &["-n"], false);
            }
            "xargs" => {
                idx = skip_wrapper_flags(
                    tokens,
                    idx + 1,
                    &["-I", "-L", "-n", "-P", "-d", "-E", "-s", "-a"],
                    false,
                );
            }
            _ => return Some((idx, base)),
        }
    }
    None
}

fn non_flag_args<'a>(
    args: &[SegmentToken<'a>],
    value_flags: &[&str],
) -> std::vec::IntoIter<&'a str> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut after_double_dash = false;

    while let Some(tok) = args.get(i) {
        if !after_double_dash {
            if tok.text == "--" {
                after_double_dash = true;
                i += 1;
                continue;
            }
            if value_flags.contains(&tok.text) {
                i += 2;
                continue;
            }
            if tok.text.starts_with('-') && tok.text.len() > 1 {
                i += 1;
                continue;
            }
        }
        out.push(tok.text);
        i += 1;
    }

    out.into_iter()
}

fn has_rm_recursive_and_force(args: &[SegmentToken<'_>]) -> bool {
    let mut has_recursive = false;
    let mut has_force = false;

    for tok in args {
        if tok.text == "--" {
            break;
        }
        if tok.text.eq_ignore_ascii_case("--recursive") {
            has_recursive = true;
        } else if tok.text.eq_ignore_ascii_case("--force") {
            has_force = true;
        } else if let Some(short) = tok.text.strip_prefix('-')
            && !short.starts_with('-')
        {
            if short.bytes().any(|b| b == b'r' || b == b'R') {
                has_recursive = true;
            }
            if short.bytes().any(|b| b == b'f') {
                has_force = true;
            }
        }
    }

    has_recursive && has_force
}

fn has_powershell_remove_recurse_and_force(args: &[SegmentToken<'_>]) -> bool {
    let mut has_recurse = false;
    let mut has_force = false;

    for tok in args {
        if tok.text.eq_ignore_ascii_case("-recurse") {
            has_recurse = true;
        } else if tok.text.eq_ignore_ascii_case("-force") {
            has_force = true;
        }
    }

    has_recurse && has_force
}

const GIT_GLOBAL_VALUE_FLAGS: &[&str] = &[
    "-c",
    "-C",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
    "--exec-path",
    "--super-prefix",
];

fn find_git_subcommand<'a, 'b>(
    args: &'b [SegmentToken<'a>],
) -> Option<(&'a str, &'b [SegmentToken<'a>])> {
    let mut i = 0usize;
    while let Some(tok) = args.get(i) {
        if tok.text == "--" {
            return None;
        }
        if GIT_GLOBAL_VALUE_FLAGS.contains(&tok.text) {
            i += 2;
            continue;
        }
        if tok.text.starts_with('-') {
            i += 1;
            continue;
        }
        let rest = args.get(i + 1..).unwrap_or_default();
        return Some((tok.text, rest));
    }
    None
}

enum GitPushRisk {
    Normal,
    ForceWithLease,
    Force,
}

const GIT_PUSH_VALUE_FLAGS: &[&str] =
    &["-o", "--push-option", "--repo", "--receive-pack", "--exec"];

fn classify_git_push(args: &[SegmentToken<'_>]) -> GitPushRisk {
    let mut has_force = false;
    let mut has_force_with_lease = false;
    let mut after_double_dash = false;
    let mut i = 0usize;

    while let Some(tok) = args.get(i) {
        if !after_double_dash {
            if tok.text == "--" {
                after_double_dash = true;
                i += 1;
                continue;
            }
            if GIT_PUSH_VALUE_FLAGS.contains(&tok.text) {
                i += 2;
                continue;
            }
            if tok.text.starts_with("--") {
                let lower = tok.text.to_ascii_lowercase();
                if lower == "--force" {
                    has_force = true;
                } else if let Some(val) = lower.strip_prefix("--force=")
                    && !matches!(val, "false" | "no" | "0" | "off")
                {
                    has_force = true;
                } else if lower == "--force-with-lease" || lower.starts_with("--force-with-lease=")
                {
                    has_force_with_lease = true;
                }
                i += 1;
                continue;
            }
            if let Some(short) = tok.text.strip_prefix('-') {
                if !short.is_empty() && short.bytes().any(|b| b == b'f') {
                    has_force = true;
                }
                i += 1;
                continue;
            }
        }

        // Positional refspec starting with `+` (e.g. `git push origin +main` or `+HEAD:main`).
        if tok.text.starts_with('+') && tok.text.len() > 1 {
            has_force = true;
        }
        i += 1;
    }

    if has_force {
        GitPushRisk::Force
    } else if has_force_with_lease {
        GitPushRisk::ForceWithLease
    } else {
        GitPushRisk::Normal
    }
}

fn has_flag_before_double_dash(args: &[SegmentToken<'_>], flag: &str) -> bool {
    for tok in args {
        if tok.text == "--" {
            break;
        }
        if tok.text.eq_ignore_ascii_case(flag) {
            return true;
        }
    }
    false
}

fn has_chmod_reference_flag(args: &[SegmentToken<'_>]) -> bool {
    for tok in args {
        if tok.text == "--" {
            break;
        }
        if tok.text == "--reference" || tok.text.starts_with("--reference=") {
            return true;
        }
    }
    false
}

fn is_insecure_chmod_mode(mode: &str) -> bool {
    // Octal modes: 3 or 4 octal digits where the `other` write bit (0o002) is set
    // (catches 777, 0777, 4777, 2777, 1777, 666, 0666, 4666, etc.).
    if (3..=4).contains(&mode.len())
        && mode.bytes().all(|b| matches!(b, b'0'..=b'7'))
        && let Some(&last) = mode.as_bytes().last()
        && ((last - b'0') & 0b010) != 0
    {
        return true;
    }

    // Symbolic modes: e.g. `a+rwx`, `a+w`, `o+w`, `o=rw`, `ugo+w`.
    for clause in mode.split(',') {
        let lower = clause.to_ascii_lowercase();
        let op_pos = lower.find(['+', '=']);
        if let Some(pos) = op_pos {
            let who = lower.get(..pos).unwrap_or_default();
            let perms = lower.get(pos + 1..).unwrap_or_default();
            if (who.contains('a') || who.contains('o')) && perms.contains('w') {
                return true;
            }
        }
    }

    false
}

fn has_in_place_flag(args: &[SegmentToken<'_>]) -> bool {
    for tok in args {
        if tok.text == "--" {
            break;
        }
        let lower = tok.text.to_ascii_lowercase();
        if lower == "--in-place" || lower.starts_with("--in-place=") {
            return true;
        }
        if let Some(short) = tok.text.strip_prefix('-')
            && !short.starts_with('-')
            && short.bytes().any(|b| b == b'i')
        {
            return true;
        }
    }
    false
}

fn extract_shell_inline_script<'a>(args: &[SegmentToken<'a>]) -> Option<&'a str> {
    let mut i = 0usize;
    while let Some(tok) = args.get(i) {
        if tok.text == "--" {
            break;
        }
        let is_c_flag = tok.text.eq_ignore_ascii_case("-command")
            || tok
                .text
                .strip_prefix('-')
                .is_some_and(|short| !short.starts_with('-') && short.bytes().any(|b| b == b'c'));
        if is_c_flag {
            return args.get(i + 1).map(|next| next.text);
        }
        i += 1;
    }
    None
}

fn strip_prefix_ascii_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        value.get(prefix.len()..)
    } else {
        None
    }
}

fn is_windows_physical_drive(path: &str) -> bool {
    let lower = path.trim().replace('\\', "/").to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("//./")
        .or_else(|| lower.strip_prefix("//?/"))
    else {
        return false;
    };
    let normalized = normalize_path(rest);
    normalized
        .path
        .trim_start_matches('/')
        .starts_with("physicaldrive")
}

fn has_windows_drive_prefix(path: &str) -> bool {
    let lower = path.trim().replace('\\', "/").to_ascii_lowercase();
    let rest = lower
        .strip_prefix("//?/")
        .or_else(|| lower.strip_prefix("//./"))
        .unwrap_or(&lower);
    matches!(rest.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
}

fn normalize_unix_dev_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if has_windows_drive_prefix(trimmed) {
        return None;
    }
    // On POSIX, `//./...` is a rooted path with a `.` segment (`/`), whereas
    // `normalize_path` strips `//./` as a Windows device prefix.
    let normalized = if let Some(rest) = trimmed.strip_prefix("//./") {
        normalize_path(&format!("/{rest}"))
    } else {
        normalize_path(trimmed)
    };
    normalized
        .path
        .starts_with("/dev/")
        .then_some(normalized.path)
}

fn is_safe_pseudo_dev(lower_path: &str) -> bool {
    matches!(
        lower_path,
        "/dev/null"
            | "/dev/zero"
            | "/dev/full"
            | "/dev/random"
            | "/dev/urandom"
            | "/dev/stdout"
            | "/dev/stderr"
            | "/dev/stdin"
            | "/dev/tty"
    ) || lower_path.starts_with("/dev/fd/")
        || lower_path.starts_with("/dev/pts/")
        || lower_path.starts_with("/dev/shm/")
}

fn is_raw_block_device(path: &str) -> bool {
    if is_windows_physical_drive(path) {
        return true;
    }
    let Some(normalized) = normalize_unix_dev_path(path) else {
        return false;
    };
    if is_safe_pseudo_dev(&normalized) {
        return false;
    }
    let Some(dev_name) = normalized.strip_prefix("/dev/") else {
        return false;
    };
    [
        "sd", "hd", "vd", "xvd", "nvme", "mmcblk", "disk", "rdisk", "loop", "md", "dm-", "mapper/",
        "block/", "sr", "nbd", "zvol/",
    ]
    .into_iter()
    .any(|prefix| dev_name.starts_with(prefix))
}

fn is_dd_raw_device_target(path: &str) -> bool {
    if is_windows_physical_drive(path) {
        return true;
    }
    let Some(normalized) = normalize_unix_dev_path(path) else {
        return false;
    };
    !is_safe_pseudo_dev(&normalized)
}

fn has_prod_word(value: &str) -> bool {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case("prod") || part.eq_ignore_ascii_case("production"))
}

fn is_deploy_word(value: &str) -> bool {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case("deploy"))
}

fn is_production_deploy_command(verb: &str, args: &[SegmentToken<'_>]) -> bool {
    match verb {
        "terraform" | "tofu" => non_flag_args(args, &[]).next().is_some_and(|sub| {
            sub.eq_ignore_ascii_case("apply") || sub.eq_ignore_ascii_case("destroy")
        }),
        "kubectl" => {
            let has_mutating_subcmd = non_flag_args(
                args,
                &[
                    "-n",
                    "--namespace",
                    "--context",
                    "--kubeconfig",
                    "--cluster",
                    "--user",
                    "-f",
                    "--filename",
                ],
            )
            .next()
            .is_some_and(|sub| {
                sub.eq_ignore_ascii_case("apply") || sub.eq_ignore_ascii_case("delete")
            });
            has_mutating_subcmd && args.iter().any(|tok| has_prod_word(tok.text))
        }
        "helm" => {
            let has_mutating_subcmd = non_flag_args(
                args,
                &["-n", "--namespace", "--kube-context", "--kubeconfig"],
            )
            .next()
            .is_some_and(|sub| {
                sub.eq_ignore_ascii_case("upgrade") || sub.eq_ignore_ascii_case("uninstall")
            });
            has_mutating_subcmd && args.iter().any(|tok| has_prod_word(tok.text))
        }
        "fly" | "flyctl" => non_flag_args(args, &[])
            .next()
            .is_some_and(|sub| sub.eq_ignore_ascii_case("deploy")),
        "vercel" => args.iter().enumerate().any(|(idx, tok)| {
            tok.text.eq_ignore_ascii_case("--prod")
                || tok.text.eq_ignore_ascii_case("--target=production")
                || (tok.text.eq_ignore_ascii_case("--target")
                    && args
                        .get(idx + 1)
                        .is_some_and(|next| next.text.eq_ignore_ascii_case("production")))
        }),
        "wrangler" => non_flag_args(args, &[]).next().is_some_and(|sub| {
            sub.eq_ignore_ascii_case("deploy") || sub.eq_ignore_ascii_case("publish")
        }),
        "npm" | "pnpm" | "yarn" | "bun" | "npx" | "make" | "just" | "rake" | "task" | "mise"
        | "deno" | "uv" | "poetry" | "gradle" | "gradlew" | "mvn" => {
            let mut saw_deploy = false;
            let mut saw_prod = false;
            for tok in args {
                let d = is_deploy_word(tok.text);
                let p = has_prod_word(tok.text);
                if d && p {
                    return true;
                }
                saw_deploy |= d;
                saw_prod |= p;
            }
            saw_deploy && saw_prod
        }
        v if is_deploy_word(v) => {
            has_prod_word(v) || args.iter().any(|tok| has_prod_word(tok.text))
        }
        _ => false,
    }
}

struct NormalizedPath {
    /// Lexical forward-slash lowercased path without Windows drive prefix.
    path: String,
    /// Normalized final segment (filename), empty if path resolved to root.
    file_name: String,
}

/// Normalizes Unix and Windows filesystem paths before sensitive-target matching:
/// - converts `\` to `/` and ASCII-lowercases
/// - strips Windows extended-length device prefixes (`\\?\`, `\\.\`) and drive prefix (`C:`)
/// - collapses duplicate slashes (`//`) and resolves lexical `.` and `..` segments
/// - strips NTFS Alternate Data Stream suffixes (`:...`) per segment
/// - trims trailing `/` and Windows trailing `.` / space tricks (e.g. `id_rsa.`)
fn normalize_path(raw: &str) -> NormalizedPath {
    let mut s = raw.trim().replace('\\', "/").to_ascii_lowercase();
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_owned();
    } else if let Some(rest) = s.strip_prefix("//./") {
        s = rest.to_owned();
    }

    let rest = match s.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => s.get(2..).unwrap_or_default(),
        _ => s.as_str(),
    };

    let is_rooted = rest.starts_with('/');
    let mut segments: Vec<&str> = Vec::new();

    for raw_seg in rest.split('/') {
        if raw_seg.is_empty() || raw_seg == "." {
            continue;
        }
        if raw_seg == ".." {
            if segments.last().is_some_and(|&prev| prev != "..") {
                segments.pop();
            } else if !is_rooted {
                segments.push("..");
            }
            continue;
        }

        // Strip NTFS Alternate Data Stream suffix (`filename:$DATA` -> `filename`).
        let without_ads = raw_seg
            .split_once(':')
            .map_or(raw_seg, |(base, _stream)| base);
        // Strip Windows trailing dots and spaces (`id_rsa.` -> `id_rsa`, `.env.` -> `.env`).
        let cleaned = without_ads.trim_end_matches(['.', ' ']);
        if cleaned.is_empty() {
            continue;
        }
        segments.push(cleaned);
    }

    let file_name = segments.last().copied().unwrap_or_default().to_owned();
    let joined = segments.join("/");
    let path = if is_rooted {
        format!("/{joined}")
    } else {
        joined
    };

    NormalizedPath { path, file_name }
}

fn is_sensitive_env_file(file_name: &str) -> bool {
    if file_name == ".env" {
        return true;
    }
    file_name.starts_with(".env.")
        && !matches!(
            file_name,
            ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
        )
}

fn is_ssh_path(normalized: &str, file_name: &str) -> bool {
    normalized.contains("/.ssh/")
        || normalized.starts_with(".ssh/")
        || normalized.ends_with("/.ssh")
        || normalized == ".ssh"
        || matches!(
            file_name,
            "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa" | "authorized_keys"
        )
}

fn is_cloud_or_credential_store(normalized: &str, file_name: &str) -> bool {
    normalized.contains("/.aws/credentials")
        || normalized.starts_with(".aws/credentials")
        || normalized.ends_with("/.aws/config")
        || normalized == ".aws/config"
        || normalized.contains("/.config/gcloud/")
        || normalized.starts_with(".config/gcloud/")
        || normalized.ends_with("/.config/gcloud")
        || normalized == ".config/gcloud"
        || normalized.contains("/.azure/")
        || normalized.starts_with(".azure/")
        || normalized.ends_with("/.azure")
        || normalized == ".azure"
        || normalized.ends_with("/.kube/config")
        || normalized == ".kube/config"
        || normalized.contains("/.gnupg/")
        || normalized.starts_with(".gnupg/")
        || normalized.ends_with("/.gnupg")
        || normalized == ".gnupg"
        || normalized.ends_with("/.docker/config.json")
        || normalized == ".docker/config.json"
        || matches!(file_name, ".netrc" | ".npmrc" | ".pypirc")
}

fn is_key_material_extension(file_name: &str) -> bool {
    file_name.ends_with(".pem")
        || file_name.ends_with(".key")
        || file_name.ends_with(".p12")
        || file_name.ends_with(".pfx")
        || file_name.ends_with(".jks")
}
