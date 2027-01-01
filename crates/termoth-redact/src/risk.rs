use std::borrow::Cow;
use std::cmp::Reverse;
use std::fmt;

use regex_automata::MatchKind as RegexMatchKind;
use regex_automata::meta::{Builder as MetaBuilder, Config as MetaConfig, Regex as MetaRegex};
use serde::{Deserialize, Serialize};

use crate::RedactError;

/// Explicit NFA compile memory ceiling (8 MiB) for command risk automata.
const MAX_NFA_SIZE_BYTES: usize = 8 * 1024 * 1024;

/// Explicit full-DFA compile memory ceiling (64 KiB) for command risk automata.
const MAX_DFA_SIZE_BYTES: usize = 64 * 1024;

/// Maximum recursive expansion depth for `sh -c "..."` / `env -S "..."` / `eval` subcommands.
const MAX_SUBCOMMAND_DEPTH: u8 = 3;

/// Maximum encoded byte length accepted when decoding PowerShell `-EncodedCommand` Base64
/// payloads.
const MAX_ENCODED_COMMAND_BYTES: usize = 256 * 1024;

/// Maximum recursive subcommand/wrapper evaluations per classify call. The reading of the whole text
/// has this many, and the line readings share as many again.
const MAX_TOTAL_EXPANSIONS: usize = 32;

/// Maximum cumulative bytes of recursive expansions per classify call, counted like
/// [`MAX_TOTAL_EXPANSIONS`]. Also bounds the re-reading of the middle of continued commands.
const MAX_TOTAL_EXPANSION_BYTES: usize = 512 * 1024;

/// Maximum bytes inspected from any single expanded subcommand or token sequence.
const MAX_SINGLE_EXPANSION_BYTES: usize = 256 * 1024;

/// Per-token structural memory accounting floor for expanded `SegmentToken` sequences.
const SEGMENT_TOKEN_COST_BYTES: usize = 32;

/// Maximum physical lines read together as one backslash-continued command.
const MAX_CONTINUED_LINES: usize = 64;

const REASON_NOT_FULLY_READ: &str = "Command was not fully read";

/// Added to every other `Elevated` reason of a cut reading, as only one reason may be shown.
const NOTE_NOT_FULLY_READ: &str = " (command was not fully read)";

/// Programs that run the SQL they are given. Naming one makes a line reading take bare words as SQL.
const SQL_CLIENTS: &[&str] = &[
    "bq",
    "clickhouse",
    "cockroach",
    "duckdb",
    "mariadb",
    "mysql",
    "psql",
    "snowsql",
    "sqlcmd",
    "sqlite",
    "sqlite3",
    "sqlplus",
];

/// Commands the classifier knows, or that write through a redirect: a capitalised one is no prose.
const KNOWN_COMMANDS: &[&str] = &[
    "ash",
    "bash",
    "cat",
    "chmod",
    "chown",
    "cmd",
    "cp",
    "dash",
    "dd",
    "echo",
    "fish",
    "git",
    "install",
    "ksh",
    "ln",
    "mv",
    "perl",
    "powershell",
    "printf",
    "pwsh",
    "rm",
    "sed",
    "sh",
    "tee",
    "truncate",
    "zsh",
];

/// Maximum number of tokens retained in a single expanded token sequence.
const MAX_EXPANDED_TOKENS: usize = 4_096;

/// Maximum lexical quote/substitution nesting depth in `split_command_segments`.
const MAX_LEX_NESTING: usize = 32;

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
    /// A limit stopped the reading before the end.
    IncompleteReading,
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

        self.assess(|budget, findings, highest| {
            self.evaluate_command_recursive(command, 0, budget, findings, highest);
        })
    }

    /// Evaluates a pre-tokenized command `argv` slice (such as an `execve` array) and returns all
    /// matched risk findings while preserving exact argument boundaries.
    pub fn classify_argv<S: AsRef<str>>(&self, argv: &[S]) -> RiskAssessment {
        let tokens: Vec<SegmentToken<'_>> = argv
            .iter()
            .map(|arg| SegmentToken {
                text: Cow::Borrowed(arg.as_ref()),
                was_quoted: true,
                is_redirect: false,
                maybe_prose: false,
            })
            .collect();
        if !tokens.iter().any(|tok| !tok.text.trim().is_empty()) {
            return RiskAssessment {
                level: RiskLevel::Normal,
                findings: Vec::new(),
            };
        }

        self.assess(|budget, findings, highest| {
            self.evaluate_tokens(&tokens, None, 0, budget, findings, highest);
        })
    }

    /// Runs `evaluate`. A reading cut short by a limit is at least `Elevated`.
    fn assess(
        &self,
        evaluate: impl FnOnce(&mut ExpansionBudget, &mut Vec<RiskFinding>, &mut RiskLevel),
    ) -> RiskAssessment {
        let mut findings = Vec::new();
        let mut highest = RiskLevel::Normal;
        let mut budget = ExpansionBudget::new();
        evaluate(&mut budget, &mut findings, &mut highest);
        push_line_findings(&mut budget, &mut findings, &mut highest);

        if budget.stopped && highest < RiskLevel::Critical {
            for finding in &mut findings {
                if finding.level == RiskLevel::Elevated {
                    finding.reason.push_str(NOTE_NOT_FULLY_READ);
                }
            }
            // First, so that the reason of a danger is preferred over this one.
            findings.insert(
                0,
                RiskFinding {
                    level: RiskLevel::Elevated,
                    category: RiskCategory::IncompleteReading,
                    reason: REASON_NOT_FULLY_READ.to_owned(),
                },
            );
            highest = RiskLevel::Elevated;
        }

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
        budget: &mut ExpansionBudget,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) {
        if command.trim().is_empty() {
            return;
        }
        let command_slice = if depth > 0 {
            let Some(granted) = budget.reserve(command.len()) else {
                return;
            };
            truncate_utf8_prefix(command, granted)
        } else {
            command
        };

        self.read_command(command_slice, false, depth, budget, findings, highest);
        self.evaluate_extra_readings(command_slice, depth, budget, findings, highest);
    }

    /// Reads again what the reading of the whole text can miss. There, a comment, apostrophe,
    /// heredoc or `$'...'` earlier on can hide what follows, so every physical line is also read on
    /// its own, from a clean quote state, alone and with the lines a trailing backslash joins to it.
    ///
    /// A line may as well be prose or an argument, so what only these readings find is at most
    /// `Elevated` and its reason names the line, numbered as shown: leading blank lines dropped and
    /// a lone CR ending a line. Redaction that folds several lines into one is not known here.
    /// Findings only accumulate, so the level never drops.
    ///
    /// To keep everyday text quiet:
    /// - `->` and `=>` after a capitalised word that is no known command are no redirect, except
    ///   onto a block device;
    /// - a word that is a deploy command only for saying "deploy" is not one when it is a key, or
    ///   is capitalised or a data file and no `./` or `/` path;
    /// - SQL is matched in closed quoted words, in segments whose quotes are all closed, and in any
    ///   segment when the text names a SQL client or the segment starts with the statement.
    ///
    /// Worst case for a text of `n` bytes: the lines alone (`n`), the continued commands from their
    /// first line (`n`) and from later lines ([`MAX_TOTAL_EXPANSION_BYTES`]), each read at most
    /// three times under each of two quote rules, all in linear time. All line readings share one
    /// expansion budget; once it is spent they go on without expanding.
    ///
    /// Accepted: a line of quoted text that is itself a dangerous command is reported. Other gaps
    /// within one line, obfuscation and PowerShell backtick continuation are not covered.
    fn evaluate_extra_readings(
        &self,
        text: &str,
        depth: u8,
        budget: &mut ExpansionBudget,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) {
        let text = text.trim_start();
        let text = if text.contains('\r') {
            Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
        } else {
            Cow::Borrowed(text)
        };
        let multiline = text.contains('\n');
        if !multiline && !text.contains("$'") {
            return;
        }
        let nested = budget.extra;
        if !nested {
            budget.switch_readings();
        }
        budget.sql_client |= names_sql_client(&text);
        let label = if depth == 0 {
            "Line"
        } else {
            "Inline script line"
        };
        for (line, unit) in continued_lines(&text, &mut budget.reread_bytes, &mut budget.stopped) {
            let mut found = Vec::new();
            let mut found_highest = RiskLevel::Normal;
            for ansi in [false, true] {
                let wanted = if ansi { unit.contains("$'") } else { multiline };
                if !wanted {
                    continue;
                }
                for rest in
                    self.read_command(unit, ansi, depth, budget, &mut found, &mut found_highest)
                {
                    self.read_command(&rest, ansi, depth, budget, &mut found, &mut found_highest);
                }
            }
            // A script inside a line reading is named by the line of the outer one.
            if nested {
                for finding in found {
                    push_finding(
                        findings,
                        highest,
                        finding.level,
                        finding.category,
                        &finding.reason,
                    );
                }
            } else {
                budget.keep_line_findings(found, label, line, findings);
            }
        }
        if !nested {
            budget.switch_readings();
        }
    }

    /// Rates `command` as shell text. When it ends inside a quote, returns what follows the first
    /// command separator after that quote and after the first quote of its kind, which may close a
    /// string an earlier line opened.
    fn read_command(
        &self,
        command: &str,
        ansi: bool,
        depth: u8,
        budget: &mut ExpansionBudget,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) -> Vec<String> {
        let preprocessed = preprocess_command(command);
        if preprocessed.trim().is_empty() {
            return Vec::new();
        }

        // Cross-segment pipe / process-substitution checks run on the full preprocessed command.
        for matched in self.shell_pipe_regex.find_iter(&preprocessed) {
            if let Some(rule) = SHELL_PIPE_RULES.get(matched.pattern().as_usize()) {
                push_finding(findings, highest, rule.level, rule.category, rule.reason);
            }
        }

        let (segments, open_quote) =
            split_command_segments(&preprocessed, ansi, &mut budget.stopped);
        let closed = open_quote.is_none();
        for segment in segments {
            self.evaluate_segment(segment, closed, depth, budget, findings, highest);
        }
        let Some(open) = open_quote else {
            return Vec::new();
        };
        let first = preprocessed
            .get(open..)
            .and_then(|tail| tail.chars().next())
            .and_then(|quote| preprocessed.find(quote))
            .filter(|&first| first < open);
        let mut rests: Vec<String> = [first, Some(open)]
            .into_iter()
            .flatten()
            .filter_map(|at| preprocessed.get(at + 1..)?.split_once([';', '&', '|']))
            .map(|(_, rest)| rest.to_owned())
            .collect();
        rests.dedup();
        rests
    }

    fn evaluate_segment(
        &self,
        segment: &str,
        closed: bool,
        depth: u8,
        budget: &mut ExpansionBudget,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) {
        let tokens = tokenize_segment(segment);
        if tokens.is_empty() {
            return;
        }

        // Inspect all output redirection targets independently of the command verb.
        let mut cmd_tokens: Vec<SegmentToken<'_>> = Vec::with_capacity(tokens.len());
        let mut iter = tokens.into_iter().peekable();
        while let Some(tok) = iter.next() {
            if tok.is_redirect {
                let arrow = budget.extra && tok.maybe_prose && opens_like_prose(&cmd_tokens);
                if let Some(target) = iter.next_if(|next| !next.is_redirect) {
                    let target_text = target.text.as_ref();
                    if !target_text.starts_with('&') && target_text != "-" {
                        if is_raw_block_device(target_text) {
                            push_finding(
                                findings,
                                highest,
                                RiskLevel::Critical,
                                RiskCategory::RawDiskWrite,
                                REASON_RAW_DISK_WRITE,
                            );
                        } else if !arrow {
                            self.merge_path_assessment(target_text, findings, highest);
                        }
                    }
                }
                continue;
            }
            cmd_tokens.push(tok);
        }

        // SQL in `$'...'`, among escaped quotes or without quotes is split over several words.
        let statement = ["DELETE ", "DROP ", "TRUNCATE "]
            .iter()
            .any(|verb| segment.starts_with(verb));
        let read_raw = !budget.extra
            || budget.sql_client
            || statement
            || (closed && segment.contains(['\'', '"']));
        let raw = read_raw.then_some((segment, closed));
        self.evaluate_tokens(&cmd_tokens, raw, depth, budget, findings, highest);
    }

    fn evaluate_extra_tokens(
        &self,
        tokens: &[SegmentToken<'_>],
        depth: u8,
        budget: &mut ExpansionBudget,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) {
        if tokens.is_empty() {
            return;
        }
        let capped = tokens.get(..MAX_EXPANDED_TOKENS).unwrap_or(tokens);
        budget.stopped |= capped.len() < tokens.len();
        let total_bytes = capped
            .iter()
            .fold(0usize, |acc, tok| acc.saturating_add(tok.cost_bytes()));
        let Some(granted) = budget.reserve(total_bytes) else {
            return;
        };
        if total_bytes <= granted {
            self.evaluate_tokens(capped, None, depth, budget, findings, highest);
            return;
        }
        let mut bounded: Vec<SegmentToken<'_>> = Vec::new();
        let mut used = 0usize;
        for tok in capped {
            let cost = tok.cost_bytes();
            if used.saturating_add(cost) > granted {
                break;
            }
            used = used.saturating_add(cost);
            bounded.push(tok.clone());
        }
        if !bounded.is_empty() {
            self.evaluate_tokens(&bounded, None, depth, budget, findings, highest);
        }
    }

    fn evaluate_tokens(
        &self,
        cmd_tokens: &[SegmentToken<'_>],
        // The segment as written, and whether no quote was left open around it.
        raw_segment: Option<(&str, bool)>,
        depth: u8,
        budget: &mut ExpansionBudget,
        findings: &mut Vec<RiskFinding>,
        highest: &mut RiskLevel,
    ) {
        let collect_extras = depth < MAX_SUBCOMMAND_DEPTH && budget.can_expand();
        let mut extra_queue = ExtraEvalQueue::new(collect_extras, budget);
        let resolved = resolve_command_verb(cmd_tokens, &mut extra_queue);
        budget.stopped |= extra_queue.stopped;
        if collect_extras {
            for extra in extra_queue.evals {
                if !budget.can_expand() {
                    budget.stopped = true;
                    break;
                }
                match extra {
                    ExtraEvaluation::Command(cmd) => {
                        self.evaluate_command_recursive(&cmd, depth + 1, budget, findings, highest);
                    }
                    ExtraEvaluation::Tokens(extra_tokens) => {
                        self.evaluate_extra_tokens(
                            &extra_tokens,
                            depth + 1,
                            budget,
                            findings,
                            highest,
                        );
                    }
                }
            }
        }

        let Some((verb_idx, verb)) = resolved else {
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
            if let Some((segment, closed)) = raw_segment {
                for matched in self.sql_regex.find_iter(segment) {
                    // Behind an open quote, the `WHERE` of a `DELETE` may be on a later line.
                    if let Some(rule) = SQL_RISK_RULES.get(matched.pattern().as_usize())
                        && (!budget.extra || closed || rule.level == RiskLevel::Critical)
                    {
                        push_finding(findings, highest, rule.level, rule.category, rule.reason);
                    }
                }
            }
            for tok in cmd_tokens
                .iter()
                .filter(|tok| !(budget.extra && tok.maybe_prose))
            {
                for matched in self.sql_regex.find_iter(tok.text.as_ref()) {
                    if let Some(rule) = SQL_RISK_RULES.get(matched.pattern().as_usize()) {
                        push_finding(findings, highest, rule.level, rule.category, rule.reason);
                    }
                }
            }
        }

        match verb.as_str() {
            "rm" => {
                if has_rm_recursive_and_force(args) || has_powershell_remove_recurse_and_force(args)
                {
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
            "remove-item" | "ri" | "del" | "erase" | "rd" => {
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
                        "reset" if has_flag_before_double_dash(sub_args, "--hard") => {
                            push_finding(
                                findings,
                                highest,
                                RiskLevel::Elevated,
                                RiskCategory::ForceGitPush,
                                REASON_HARD_GIT_RESET,
                            );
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
                    if let Some(target) = strip_prefix_ascii_ci(tok.text.as_ref(), "of=") {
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
            "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "fish" | "pwsh" | "powershell"
            | "cmd" => {
                // An encoded command over the decoding cap is not read at all.
                budget.stopped |= matches!(verb.as_str(), "pwsh" | "powershell")
                    && args
                        .iter()
                        .any(|arg| arg.text.len() > MAX_ENCODED_COMMAND_BYTES);
                for inner in extract_shell_inline_scripts(&verb, args, &mut budget.stopped) {
                    if depth < MAX_SUBCOMMAND_DEPTH && budget.can_expand() {
                        self.evaluate_command_recursive(
                            &inner,
                            depth + 1,
                            budget,
                            findings,
                            highest,
                        );
                    } else {
                        budget.stopped = true;
                    }
                }
            }
            _ => {}
        }

        // Only the words that are deploy commands for saying "deploy", never a known tool.
        let not_a_command = budget.extra
            && is_deploy_word(&verb)
            && (args.first().is_some_and(|arg| arg.text == ":")
                || cmd_tokens
                    .get(verb_idx)
                    .is_some_and(|tok| is_key_or_prose(&tok.text, &verb)));
        if !not_a_command && is_production_deploy_command(&verb, args) {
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

/// A danger that only line readings found, at its level before the cap and on its first line.
struct LineFinding {
    finding: RiskFinding,
    label: &'static str,
    line: usize,
}

/// Adds what the line readings found, at most `Elevated` and naming the line. The most serious one,
/// then the one on the earliest line, goes last, which makes it the primary reason.
fn push_line_findings(
    budget: &mut ExpansionBudget,
    findings: &mut Vec<RiskFinding>,
    highest: &mut RiskLevel,
) {
    let more = match budget.flagged_lines.saturating_sub(1) {
        0 => String::new(),
        others => format!(" (and {others} more)"),
    };
    let mut kept = std::mem::take(&mut budget.line_findings);
    kept.sort_by_key(|kept| (kept.finding.level, Reverse(kept.line)));
    for LineFinding {
        finding,
        label,
        line,
    } in kept
    {
        push_finding(
            findings,
            highest,
            finding.level.min(RiskLevel::Elevated),
            finding.category,
            &format!("{label} {line}{more}: {}", finding.reason),
        );
    }
}

fn names_sql_client(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            SQL_CLIENTS
                .iter()
                .any(|client| word.eq_ignore_ascii_case(client))
        })
}

/// Whether the words before an arrow read as prose: the first one, past list markers, is
/// capitalised and is no known command.
fn opens_like_prose(words: &[SegmentToken<'_>]) -> bool {
    words
        .iter()
        .map(|word| word.text.as_ref())
        .find(|word| !matches!(*word, "-" | "*"))
        .is_some_and(|first| {
            first.starts_with(|c: char| c.is_ascii_uppercase())
                && !KNOWN_COMMANDS
                    .iter()
                    .any(|command| first.eq_ignore_ascii_case(command))
        })
}

/// Whether `word`, whose lowercased file name is `verb`, is a JSON or YAML key, prose or a data
/// file rather than a command. A `./` or `/` path is run as written.
fn is_key_or_prose(word: &str, verb: &str) -> bool {
    if verb.contains(':') {
        return true;
    }
    if word.starts_with("./") || word.starts_with('/') {
        return false;
    }
    is_data_file_name(verb)
        || word
            .rsplit(['/', '\\'])
            .next()
            .is_some_and(|name| name.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// Whether a lowercased file name is that of data or documentation, which a shell does not run.
fn is_data_file_name(name: &str) -> bool {
    [".json", ".md", ".toml", ".txt", ".yaml", ".yml"]
        .iter()
        .any(|extension| name.ends_with(extension))
}

struct ExpansionBudget {
    remaining_expansions: usize,
    remaining_bytes: usize,
    /// A limit cut a reading short.
    stopped: bool,
    /// The line readings are running, not the reading of the whole text.
    extra: bool,
    /// Expansions and bytes of the readings that are not running.
    spare_expansions: usize,
    spare_bytes: usize,
    /// Bytes left for reading again from the middle of continued commands.
    reread_bytes: usize,
    /// The text given to some line reading names a SQL client.
    sql_client: bool,
    /// One entry per danger that line readings found.
    line_findings: Vec<LineFinding>,
    /// How many lines had such a danger, and the last of them.
    flagged_lines: usize,
    last_flagged: Option<(&'static str, usize)>,
}

impl ExpansionBudget {
    const fn new() -> Self {
        Self {
            remaining_expansions: MAX_TOTAL_EXPANSIONS,
            remaining_bytes: MAX_TOTAL_EXPANSION_BYTES,
            stopped: false,
            extra: false,
            spare_expansions: MAX_TOTAL_EXPANSIONS,
            spare_bytes: MAX_TOTAL_EXPANSION_BYTES,
            reread_bytes: MAX_TOTAL_EXPANSION_BYTES,
            sql_client: false,
            line_findings: Vec::new(),
            flagged_lines: 0,
            last_flagged: None,
        }
    }

    /// Keeps what one line reading found. A danger that `reported` already has is left out.
    fn keep_line_findings(
        &mut self,
        found: Vec<RiskFinding>,
        label: &'static str,
        line: usize,
        reported: &[RiskFinding],
    ) {
        for finding in found {
            let same = |known: &RiskFinding| {
                known.category == finding.category && known.reason == finding.reason
            };
            if reported.iter().any(same) {
                continue;
            }
            if self.last_flagged != Some((label, line)) {
                self.last_flagged = Some((label, line));
                self.flagged_lines += 1;
            }
            match self
                .line_findings
                .iter_mut()
                .find(|kept| same(&kept.finding))
            {
                Some(kept) if finding.level > kept.finding.level => {
                    *kept = LineFinding {
                        finding,
                        label,
                        line,
                    };
                }
                Some(_) => {}
                None => self.line_findings.push(LineFinding {
                    finding,
                    label,
                    line,
                }),
            }
        }
    }

    /// Changes between the budget of the whole-text reading and the one of the line readings.
    const fn switch_readings(&mut self) {
        std::mem::swap(&mut self.remaining_expansions, &mut self.spare_expansions);
        std::mem::swap(&mut self.remaining_bytes, &mut self.spare_bytes);
        self.extra = !self.extra;
    }

    const fn can_expand(&self) -> bool {
        self.remaining_expansions > 0 && self.remaining_bytes > 0
    }

    const fn remaining_expansions(&self) -> usize {
        self.remaining_expansions
    }

    const fn remaining_bytes(&self) -> usize {
        self.remaining_bytes
    }

    fn reserve(&mut self, requested_bytes: usize) -> Option<usize> {
        if !self.can_expand() {
            self.stopped = true;
            return None;
        }
        let granted = requested_bytes
            .min(MAX_SINGLE_EXPANSION_BYTES)
            .min(self.remaining_bytes);
        self.stopped |= granted < requested_bytes;
        self.remaining_expansions -= 1;
        self.remaining_bytes = self.remaining_bytes.saturating_sub(granted.max(1));
        Some(granted)
    }
}

struct ExtraEvalQueue {
    evals: Vec<ExtraEvaluation>,
    remaining_expansions: usize,
    remaining_bytes: usize,
    queued_bytes: usize,
    sudo_shell_queued: bool,
    stopped: bool,
}

impl ExtraEvalQueue {
    const fn new(collect: bool, budget: &ExpansionBudget) -> Self {
        if collect {
            Self {
                evals: Vec::new(),
                remaining_expansions: budget.remaining_expansions(),
                remaining_bytes: budget.remaining_bytes(),
                queued_bytes: 0,
                sudo_shell_queued: false,
                stopped: false,
            }
        } else {
            Self {
                evals: Vec::new(),
                remaining_expansions: 0,
                remaining_bytes: 0,
                queued_bytes: 0,
                sudo_shell_queued: false,
                stopped: false,
            }
        }
    }

    /// Asked only when there is something to queue, so a refusal means it goes unread.
    fn can_queue(&mut self) -> bool {
        let room = self.evals.len() < self.remaining_expansions
            && self.queued_bytes < self.remaining_bytes;
        self.stopped |= !room;
        room
    }

    fn max_next_bytes(&self) -> usize {
        MAX_SINGLE_EXPANSION_BYTES.min(self.remaining_bytes.saturating_sub(self.queued_bytes))
    }

    fn push_command(&mut self, cmd: String) -> bool {
        if !self.can_queue() || cmd.trim().is_empty() {
            return false;
        }
        let cost = cmd.len().max(1);
        self.queued_bytes = self.queued_bytes.saturating_add(cost);
        self.evals.push(ExtraEvaluation::Command(cmd));
        true
    }

    fn push_tokens(&mut self, tokens: Vec<SegmentToken<'static>>, total_bytes: usize) -> bool {
        if !self.can_queue() || tokens.is_empty() {
            return false;
        }
        let min_token_cost = tokens.len().saturating_mul(SEGMENT_TOKEN_COST_BYTES);
        let cost = total_bytes.max(min_token_cost).max(1);
        self.queued_bytes = self.queued_bytes.saturating_add(cost);
        self.evals.push(ExtraEvaluation::Tokens(tokens));
        true
    }
}

enum ExtraEvaluation {
    Command(String),
    Tokens(Vec<SegmentToken<'static>>),
}

#[derive(Debug, Clone)]
struct SegmentToken<'a> {
    text: Cow<'a, str>,
    was_quoted: bool,
    is_redirect: bool,
    /// A line reading takes this for prose: a word whose quote never closes, or the `>` of `->` and
    /// `=>`.
    maybe_prose: bool,
}

impl SegmentToken<'_> {
    fn cost_bytes(&self) -> usize {
        self.text.len().saturating_add(SEGMENT_TOKEN_COST_BYTES)
    }

    fn into_owned(self) -> SegmentToken<'static> {
        SegmentToken {
            text: Cow::Owned(self.text.into_owned()),
            was_quoted: self.was_quoted,
            is_redirect: self.is_redirect,
            maybe_prose: self.maybe_prose,
        }
    }
}

fn truncate_utf8_prefix(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input.get(..end).unwrap_or_default()
}

/// Each physical line of `text` alone and, when a trailing backslash continues it, together with
/// the lines it continues onto, each with its line number counted from 1. Joins that start in the
/// middle of a continued command are charged to `reread_bytes`. A join left incomplete sets `cut`,
/// unless the reading of the whole text had nothing before it that could hide it.
fn continued_lines<'a>(
    text: &'a str,
    reread_bytes: &mut usize,
    cut: &mut bool,
) -> Vec<(usize, &'a str)> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let continues = |line: &str| line.ends_with("\\\n") || line.ends_with("\\\r\n");
    let mut units = Vec::with_capacity(lines.len());
    let mut start = 0usize;
    let mut mid_command = false;
    // A quote or a comment earlier on may have hidden lines from the reading of the whole text.
    let mut hideable = text.contains("$'");
    for (first, line) in lines.iter().enumerate() {
        let may_be_hidden = hideable || line.trim_start().starts_with('#');
        hideable |= line.contains(['\'', '"', '#']);
        let mut end = start;
        for (count, next) in lines.iter().skip(first).enumerate() {
            if count == MAX_CONTINUED_LINES {
                *cut |= may_be_hidden;
                break;
            }
            end += next.len();
            if !continues(next) {
                break;
            }
        }
        let numbered = |unit: &'a str| (first + 1, unit);
        units.extend(text.get(start..start + line.len()).map(numbered));
        let joined = end - start;
        if joined > line.len() {
            if !mid_command {
                units.extend(text.get(start..end).map(numbered));
            } else if let Some(left) = reread_bytes.checked_sub(joined) {
                *reread_bytes = left;
                units.extend(text.get(start..end).map(numbered));
            } else {
                *cut |= may_be_hidden;
            }
        }
        mid_command = continues(line);
        start += line.len();
    }
    units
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
    let mut no_more_single = false;
    let mut no_more_double = false;

    while let Some(&b) = bytes.get(i) {
        // Preserve POSIX backslash escapes outside quotes so `\'` / `\"` / `\\` are never
        // misinterpreted as opening a quoted span and repeated `\"` completes in one pass.
        if b == b'\\'
            && let Some(&next) = bytes.get(i + 1)
            && next.is_ascii()
        {
            out.push('\\');
            out.push(char::from(next));
            i += 2;
            continue;
        }

        if (b == b'\'' && !no_more_single) || (b == b'"' && !no_more_double) {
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
                    if next.is_ascii_whitespace()
                        || matches!(
                            next,
                            b';' | b'|'
                                | b'&'
                                | b'<'
                                | b'>'
                                | b'('
                                | b')'
                                | b'`'
                                | b'$'
                                | b'\''
                                | b'"'
                                | b'\\'
                        )
                    {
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
                    || matches!(
                        c,
                        b';' | b'|'
                            | b'&'
                            | b'<'
                            | b'>'
                            | b'('
                            | b')'
                            | b'`'
                            | b'$'
                            | b'\''
                            | b'"'
                            | b'\\'
                    )
                {
                    has_space_or_meta = true;
                }
                j += 1;
            }

            if closed && !has_space_or_meta && j > i + 1 {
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

            // No closing quote of this kind exists anywhere in the remainder of the input;
            // never rescan for it again so total work stays strictly O(n).
            if quote == b'\'' {
                no_more_single = true;
            } else {
                no_more_double = true;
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

#[derive(Clone, Copy)]
enum SplitFrame {
    Command {
        seg_start: usize,
        subst_paren_depth: usize,
    },
    SingleQuote {
        at: usize,
        /// `$'...'`, where a backslash escapes.
        escapes: bool,
    },
    DoubleQuote {
        at: usize,
    },
    DoubleBacktick {
        seg_start: usize,
    },
}

/// Splits a preprocessed command into simple command segments on top-level shell separators
/// (`;`, `\n`, `&&`, `||`, `|`, background `&`, `$(`, `)`, and backticks), respecting quotes and
/// extracting nested `$(...)` / `` `...` `` command substitutions inside double quotes in a single
/// linear pass. Also returns where the outermost quote left open starts, and sets `cut` when
/// nesting reaches its limit. `ansi` honors the escapes of `$'...'`.
fn split_command_segments<'a>(
    cmd: &'a str,
    ansi: bool,
    cut: &mut bool,
) -> (Vec<&'a str>, Option<usize>) {
    let bytes = cmd.as_bytes();
    let mut segments = Vec::new();
    let mut stack = vec![SplitFrame::Command {
        seg_start: 0,
        subst_paren_depth: 0,
    }];
    let mut i = 0usize;

    while let Some(&b) = bytes.get(i) {
        let Some(&top) = stack.last() else {
            break;
        };

        // At the limit, deeper quotes and substitutions are not followed.
        *cut |= stack.len() >= MAX_LEX_NESTING;

        match top {
            SplitFrame::SingleQuote { escapes, .. } => {
                if escapes && b == b'\\' && bytes.get(i + 1).is_some_and(u8::is_ascii) {
                    i += 2;
                    continue;
                }
                if b == b'\'' {
                    stack.pop();
                }
                i += 1;
            }
            SplitFrame::DoubleQuote { .. } => {
                if b == b'\\' && bytes.get(i + 1).is_some_and(u8::is_ascii) {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    stack.pop();
                    i += 1;
                    continue;
                }
                if b == b'$' && bytes.get(i + 1) == Some(&b'(') && stack.len() < MAX_LEX_NESTING {
                    i += 2;
                    stack.push(SplitFrame::Command {
                        seg_start: i,
                        subst_paren_depth: 1,
                    });
                    continue;
                }
                if b == b'`' && stack.len() < MAX_LEX_NESTING {
                    i += 1;
                    stack.push(SplitFrame::DoubleBacktick { seg_start: i });
                    continue;
                }
                i += 1;
            }
            SplitFrame::DoubleBacktick { seg_start } => {
                if b == b'\\'
                    && let Some(&next) = bytes.get(i + 1)
                    && next.is_ascii()
                {
                    if next == b'`' {
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += 2;
                        if let Some(SplitFrame::DoubleBacktick { seg_start: s }) = stack.last_mut()
                        {
                            *s = i;
                        }
                    } else {
                        i += 2;
                    }
                    continue;
                }
                match b {
                    b'`' => {
                        push_segment(&mut segments, cmd, seg_start, i);
                        stack.pop();
                        i += 1;
                    }
                    b'\'' if stack.len() < MAX_LEX_NESTING => {
                        let escapes = ansi && cmd.get(..i).is_some_and(|head| head.ends_with('$'));
                        stack.push(SplitFrame::SingleQuote { at: i, escapes });
                        i += 1;
                    }
                    b'"' if stack.len() < MAX_LEX_NESTING => {
                        stack.push(SplitFrame::DoubleQuote { at: i });
                        i += 1;
                    }
                    b';' | b'\n' | b'\r' | b')' => {
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += 1;
                        if let Some(SplitFrame::DoubleBacktick { seg_start: s }) = stack.last_mut()
                        {
                            *s = i;
                        }
                    }
                    b'$' if bytes.get(i + 1) == Some(&b'(') => {
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += 2;
                        if let Some(SplitFrame::DoubleBacktick { seg_start: s }) = stack.last_mut()
                        {
                            *s = i;
                        }
                    }
                    b'|' => {
                        let prev_is_gt = i > 0 && bytes.get(i - 1) == Some(&b'>');
                        if prev_is_gt {
                            i += 1;
                            continue;
                        }
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += if bytes.get(i + 1) == Some(&b'|') {
                            2
                        } else {
                            1
                        };
                        if let Some(SplitFrame::DoubleBacktick { seg_start: s }) = stack.last_mut()
                        {
                            *s = i;
                        }
                    }
                    b'&' => {
                        if bytes.get(i + 1) == Some(&b'&') {
                            push_segment(&mut segments, cmd, seg_start, i);
                            i += 2;
                            if let Some(SplitFrame::DoubleBacktick { seg_start: s }) =
                                stack.last_mut()
                            {
                                *s = i;
                            }
                            continue;
                        }
                        let prev_is_gt = i > 0 && bytes.get(i - 1) == Some(&b'>');
                        let next_is_gt = bytes.get(i + 1) == Some(&b'>');
                        if prev_is_gt || next_is_gt {
                            i += 1;
                            continue;
                        }
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += 1;
                        if let Some(SplitFrame::DoubleBacktick { seg_start: s }) = stack.last_mut()
                        {
                            *s = i;
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            SplitFrame::Command {
                seg_start,
                subst_paren_depth,
            } => {
                if b == b'\\'
                    && bytes
                        .get(i + 1)
                        .is_some_and(|&n| matches!(n, b'\'' | b'"' | b'\\'))
                {
                    i += 2;
                    continue;
                }
                match b {
                    b'\'' if stack.len() < MAX_LEX_NESTING => {
                        let escapes = ansi && cmd.get(..i).is_some_and(|head| head.ends_with('$'));
                        stack.push(SplitFrame::SingleQuote { at: i, escapes });
                        i += 1;
                    }
                    b'"' if stack.len() < MAX_LEX_NESTING => {
                        stack.push(SplitFrame::DoubleQuote { at: i });
                        i += 1;
                    }
                    b'(' if subst_paren_depth > 0 => {
                        if let Some(SplitFrame::Command {
                            subst_paren_depth: depth,
                            ..
                        }) = stack.last_mut()
                        {
                            *depth = depth.saturating_add(1);
                        }
                        i += 1;
                    }
                    b')' => {
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += 1;
                        if subst_paren_depth == 1 {
                            stack.pop();
                        } else if let Some(SplitFrame::Command {
                            seg_start: s,
                            subst_paren_depth: depth,
                        }) = stack.last_mut()
                        {
                            *s = i;
                            *depth = depth.saturating_sub(1);
                        }
                    }
                    b';' | b'\n' | b'\r' | b'`' => {
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += 1;
                        if let Some(SplitFrame::Command { seg_start: s, .. }) = stack.last_mut() {
                            *s = i;
                        }
                    }
                    b'$' if bytes.get(i + 1) == Some(&b'(') => {
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += 2;
                        if let Some(SplitFrame::Command {
                            seg_start: s,
                            subst_paren_depth: depth,
                        }) = stack.last_mut()
                        {
                            *s = i;
                            if *depth > 0 {
                                *depth = depth.saturating_add(1);
                            }
                        }
                    }
                    b'|' => {
                        let prev_is_gt = i > 0 && bytes.get(i - 1) == Some(&b'>');
                        if prev_is_gt {
                            i += 1;
                            continue;
                        }
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += if bytes.get(i + 1) == Some(&b'|') {
                            2
                        } else {
                            1
                        };
                        if let Some(SplitFrame::Command { seg_start: s, .. }) = stack.last_mut() {
                            *s = i;
                        }
                    }
                    b'&' => {
                        if bytes.get(i + 1) == Some(&b'&') {
                            push_segment(&mut segments, cmd, seg_start, i);
                            i += 2;
                            if let Some(SplitFrame::Command { seg_start: s, .. }) = stack.last_mut()
                            {
                                *s = i;
                            }
                            continue;
                        }
                        let prev_is_gt = i > 0 && bytes.get(i - 1) == Some(&b'>');
                        let next_is_gt = bytes.get(i + 1) == Some(&b'>');
                        if prev_is_gt || next_is_gt {
                            i += 1;
                            continue;
                        }
                        push_segment(&mut segments, cmd, seg_start, i);
                        i += 1;
                        if let Some(SplitFrame::Command { seg_start: s, .. }) = stack.last_mut() {
                            *s = i;
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
        }
    }

    let mut open_quote = None;
    while let Some(frame) = stack.pop() {
        match frame {
            SplitFrame::Command { seg_start, .. } | SplitFrame::DoubleBacktick { seg_start } => {
                push_segment(&mut segments, cmd, seg_start, cmd.len());
            }
            SplitFrame::SingleQuote { at, .. } | SplitFrame::DoubleQuote { at } => {
                open_quote = Some(at);
            }
        }
    }
    (segments, open_quote)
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

fn starts_windows_device_prefix(bytes: &[u8], i: usize) -> bool {
    i.checked_sub(1).and_then(|prev| bytes.get(prev)) != Some(&b'\\')
        && bytes.get(i) == Some(&b'\\')
        && bytes.get(i + 1) == Some(&b'\\')
        && matches!(bytes.get(i + 2), Some(b'?' | b'.'))
        && matches!(bytes.get(i + 3), Some(b'\\' | b'/'))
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
                    text: Cow::Borrowed(op),
                    was_quoted: false,
                    is_redirect: true,
                    maybe_prose: b == b'>'
                        && matches!(
                            i.checked_sub(1).and_then(|prev| bytes.get(prev)),
                            Some(b'-' | b'=')
                        ),
                });
            }
            i = next_i;
            continue;
        }

        let started_with_quote = b == b'\'' || b == b'"';
        let start = i;
        let mut owned: Option<String> = None;
        let mut unclosed = false;

        while let Some(&c) = bytes.get(i) {
            if c.is_ascii_whitespace() || c == b'>' {
                break;
            }
            if c == b'\'' {
                let buf = owned
                    .get_or_insert_with(|| segment.get(start..i).unwrap_or_default().to_owned());
                let inner_start = i + 1;
                i += 1;
                while let Some(&q) = bytes.get(i) {
                    if q == b'\'' {
                        break;
                    }
                    i += 1;
                }
                if let Some(inner) = segment.get(inner_start..i) {
                    buf.push_str(inner);
                }
                if bytes.get(i) == Some(&b'\'') {
                    i += 1;
                } else {
                    unclosed = true;
                }
                continue;
            }
            if c == b'"' {
                let buf = owned
                    .get_or_insert_with(|| segment.get(start..i).unwrap_or_default().to_owned());
                i += 1;
                let mut closed = false;
                while let Some(&q) = bytes.get(i) {
                    if q == b'\\'
                        && let Some(&next) = bytes.get(i + 1)
                        && matches!(next, b'"' | b'\\' | b'$' | b'`')
                    {
                        // Preserve Windows device prefixes (`\\?\...`, `\\.\...`) so raw physical
                        // drive targets inside double quotes remain intact.
                        if next == b'\\' && starts_windows_device_prefix(bytes, i) {
                            buf.push_str(r"\\");
                            i += 2;
                            continue;
                        }
                        buf.push(char::from(next));
                        i += 2;
                        continue;
                    }
                    if q == b'"' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if let Some(ch) = segment.get(i..).and_then(|s| s.chars().next()) {
                        buf.push(ch);
                        i += ch.len_utf8();
                    } else {
                        break;
                    }
                }
                unclosed |= !closed;
                continue;
            }
            if c == b'\\'
                && let Some(&next) = bytes.get(i + 1)
                && matches!(next, b'\'' | b'"' | b' ' | b'\\')
            {
                // Preserve Windows device prefixes (`\\?\...`, `\\.\...`) so raw physical drive
                // targets remain intact while POSIX `\\"` decodes `\\` to a single `\` and leaves
                // the following quote as a real opener.
                if next == b'\\' && starts_windows_device_prefix(bytes, i) {
                    if let Some(buf) = owned.as_mut() {
                        buf.push_str(r"\\");
                    }
                    i += 2;
                    continue;
                }
                let buf = owned
                    .get_or_insert_with(|| segment.get(start..i).unwrap_or_default().to_owned());
                buf.push(char::from(next));
                i += 2;
                continue;
            }
            if let Some(ch) = segment.get(i..).and_then(|s| s.chars().next()) {
                if let Some(buf) = owned.as_mut() {
                    buf.push(ch);
                }
                i += ch.len_utf8();
            } else {
                break;
            }
        }

        if let Some(buf) = owned {
            tokens.push(SegmentToken {
                text: Cow::Owned(buf),
                was_quoted: started_with_quote,
                is_redirect: false,
                maybe_prose: unclosed,
            });
        } else if let Some(word) = segment.get(start..i)
            && !word.is_empty()
        {
            tokens.push(SegmentToken {
                text: Cow::Borrowed(word),
                was_quoted: false,
                is_redirect: false,
                maybe_prose: false,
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

const SUDO_SHORT_VALUE_FLAGS: &[u8] = b"ughpCrtDRTUca";
const SUDO_VALUE_LONG_OPTIONS: &[&str] = &[
    "user",
    "group",
    "host",
    "prompt",
    "close-from",
    "role",
    "type",
    "chdir",
    "chroot",
    "command-timeout",
    "other-user",
];
const SUDO_ALL_LONG_OPTIONS: &[&str] = &[
    "user",
    "group",
    "host",
    "prompt",
    "close-from",
    "role",
    "type",
    "chdir",
    "chroot",
    "command-timeout",
    "other-user",
    "shell",
    "login",
    "askpass",
    "background",
    "bell",
    "edit",
    "help",
    "keep-timestamp",
    "list",
    "non-interactive",
    "preserve-env",
    "preserve-groups",
    "remove-timestamp",
    "reset-timestamp",
    "set-home",
    "stdin",
    "validate",
    "version",
];
const DOAS_SHORT_VALUE_FLAGS: &[u8] = b"uCa";
const XARGS_SHORT_VALUE_FLAGS: &[u8] = b"ILnPdEsaJ";
const XARGS_VALUE_LONG_OPTIONS: &[&str] = &[
    "replace",
    "max-lines",
    "max-args",
    "max-procs",
    "delimiter",
    "eof",
    "max-chars",
    "arg-file",
    "process-slot-var",
];
const XARGS_ALL_LONG_OPTIONS: &[&str] = &[
    "replace",
    "max-lines",
    "max-args",
    "max-procs",
    "delimiter",
    "eof",
    "max-chars",
    "arg-file",
    "process-slot-var",
    "null",
    "interactive",
    "no-run-if-empty",
    "exit",
    "verbose",
    "open-tty",
    "show-limits",
    "help",
    "version",
];
const NICE_VALUE_LONG_OPTIONS: &[&str] = &["adjustment"];
const NICE_ALL_LONG_OPTIONS: &[&str] = &["adjustment", "help", "version"];
const ENV_VALUE_LONG_OPTIONS: &[&str] = &[
    "unset",
    "chdir",
    "block-signal",
    "default-signal",
    "ignore-signal",
    "argv0",
];
const ENV_ALL_LONG_OPTIONS: &[&str] = &[
    "split-string",
    "unset",
    "chdir",
    "block-signal",
    "default-signal",
    "ignore-signal",
    "argv0",
    "ignore-environment",
    "null",
    "debug",
    "list-signal-handling",
    "help",
    "version",
];
const FISH_VALUE_LONG_OPTIONS: &[&str] = &[
    "debug",
    "debug-output",
    "features",
    "profile",
    "profile-startup",
];
const FISH_ALL_LONG_OPTIONS: &[&str] = &[
    "command",
    "init-command",
    "debug",
    "debug-output",
    "features",
    "profile",
    "profile-startup",
    "interactive",
    "login",
    "no-execute",
    "private",
    "no-config",
    "help",
    "version",
    "print-rusage-self",
    "print-debug-categories",
    "check",
];

/// Resolves GNU `getopt_long`-style `--option` / `--opt` unambiguous prefixes (with optional
/// `=value` payload) against a table of known long option names (without leading `--`).
fn match_gnu_long_option<'a>(
    text: &'a str,
    all_options: &[&'static str],
) -> Option<(&'static str, Option<&'a str>)> {
    let body = text.strip_prefix("--")?;
    if body.is_empty() {
        return None;
    }
    let (name, inline_val) = match body.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (body, None),
    };
    if name.is_empty() {
        return None;
    }
    let mut unique_match: Option<&'static str> = None;
    for &opt in all_options {
        if opt == name {
            return Some((opt, inline_val));
        }
        if opt.starts_with(name) {
            if unique_match.is_some() {
                return None;
            }
            unique_match = Some(opt);
        }
    }
    unique_match.map(|opt| (opt, inline_val))
}

fn skip_wrapper_flags(
    tokens: &[SegmentToken<'_>],
    mut idx: usize,
    short_value_flags: &[u8],
    long_value_options: &[&'static str],
    all_long_options: &[&'static str],
    skip_env: bool,
) -> usize {
    while let Some(tok) = tokens.get(idx) {
        let text = tok.text.as_ref();
        if text == "--" {
            idx += 1;
            if skip_env {
                while let Some(env_tok) = tokens.get(idx)
                    && is_env_assignment(env_tok.text.as_ref())
                {
                    idx += 1;
                }
            }
            return idx;
        }
        if text.starts_with("--") {
            if let Some((opt, inline_val)) = match_gnu_long_option(text, all_long_options)
                && long_value_options.contains(&opt)
                && inline_val.is_none()
            {
                idx += 2;
            } else {
                idx += 1;
            }
            continue;
        }
        if let Some(short) = text.strip_prefix('-')
            && !short.is_empty()
        {
            let mut advance = 1usize;
            for (byte_idx, b) in short.bytes().enumerate() {
                if short_value_flags.contains(&b) {
                    let attached = short.get(byte_idx + 1..).unwrap_or_default();
                    advance = if attached.is_empty() { 2 } else { 1 };
                    break;
                }
            }
            idx += advance;
            continue;
        }
        if skip_env && is_env_assignment(text) {
            idx += 1;
            continue;
        }
        break;
    }
    idx
}

fn skip_sudo_flags(
    tokens: &[SegmentToken<'_>],
    mut idx: usize,
    extra_queue: &mut ExtraEvalQueue,
) -> usize {
    let mut shell_mode = false;

    while let Some(tok) = tokens.get(idx) {
        let text = tok.text.as_ref();
        if text == "--" {
            idx += 1;
            while let Some(env_tok) = tokens.get(idx)
                && is_env_assignment(env_tok.text.as_ref())
            {
                idx += 1;
            }
            break;
        }
        if text.starts_with("--") {
            if let Some((opt, inline_val)) = match_gnu_long_option(text, SUDO_ALL_LONG_OPTIONS) {
                if matches!(opt, "shell" | "login") {
                    shell_mode = true;
                    idx += 1;
                } else if SUDO_VALUE_LONG_OPTIONS.contains(&opt) && inline_val.is_none() {
                    idx += 2;
                } else {
                    idx += 1;
                }
            } else {
                idx += 1;
            }
            continue;
        }
        if let Some(short) = text.strip_prefix('-')
            && !short.is_empty()
        {
            let mut advance = 1usize;
            for (byte_idx, b) in short.bytes().enumerate() {
                if SUDO_SHORT_VALUE_FLAGS.contains(&b) {
                    let attached = short.get(byte_idx + 1..).unwrap_or_default();
                    advance = if attached.is_empty() { 2 } else { 1 };
                    break;
                }
                if b == b's' || b == b'i' {
                    shell_mode = true;
                }
            }
            idx += advance;
            continue;
        }
        if is_env_assignment(text) {
            idx += 1;
            continue;
        }
        break;
    }

    if shell_mode
        && !extra_queue.sudo_shell_queued
        && extra_queue.can_queue()
        && let Some(rest) = tokens.get(idx..)
        && !rest.is_empty()
    {
        let max_bytes = extra_queue.max_next_bytes();
        let joined = join_tokens_bounded(rest, max_bytes, &mut extra_queue.stopped);
        if extra_queue.push_command(joined) {
            extra_queue.sudo_shell_queued = true;
        }
    }

    idx
}

fn is_complete_env_flag_prefix(tokens: &[SegmentToken<'_>]) -> bool {
    let mut idx = 0usize;
    while let Some(tok) = tokens.get(idx) {
        let text = tok.text.as_ref();
        if text == "--" {
            return false;
        }
        if text == "-" {
            idx += 1;
            continue;
        }
        if let Some((opt, inline_val)) = match_gnu_long_option(text, ENV_ALL_LONG_OPTIONS) {
            if opt == "split-string" {
                return false;
            }
            if ENV_VALUE_LONG_OPTIONS.contains(&opt) && inline_val.is_none() {
                idx += 2;
            } else {
                idx += 1;
            }
            continue;
        }
        if text.starts_with("--") {
            idx += 1;
            continue;
        }
        if let Some(short) = text.strip_prefix('-')
            && !short.is_empty()
        {
            let mut advance = 1usize;
            for (byte_idx, b) in short.bytes().enumerate() {
                match b {
                    b'S' => return false,
                    b'u' | b'C' | b'a' | b'P' => {
                        let attached = short.get(byte_idx + 1..).unwrap_or_default();
                        advance = if attached.is_empty() { 2 } else { 1 };
                        break;
                    }
                    _ => {}
                }
            }
            idx += advance;
            continue;
        }
        if is_env_assignment(text) {
            idx += 1;
            continue;
        }
        return false;
    }
    idx == tokens.len()
}

fn push_env_split_tokens(
    split_str: &str,
    trailing: Option<&[SegmentToken<'_>]>,
    seen_splits: &mut Vec<String>,
    extra_queue: &mut ExtraEvalQueue,
) {
    if !extra_queue.can_queue() {
        return;
    }
    let trimmed = split_str.trim();
    if trimmed.is_empty() {
        return;
    }
    let max_bytes = extra_queue.max_next_bytes();
    if max_bytes <= SEGMENT_TOKEN_COST_BYTES {
        extra_queue.stopped = true;
        return;
    }
    let bounded = truncate_utf8_prefix(trimmed, max_bytes);
    extra_queue.stopped |= bounded.len() < trimmed.len();
    if bounded.is_empty() || seen_splits.iter().any(|existing| existing == bounded) {
        return;
    }

    let split_tokens = tokenize_segment(bounded);
    if split_tokens.is_empty() {
        return;
    }

    let starts_with_flag = split_tokens
        .first()
        .is_some_and(|tok| tok.text.starts_with('-'));

    // When the split string only contains complete non-splitting `env` flags (e.g. `-i` or
    // `-u FOO`), the outer `skip_env_flags` loop already continues into `trailing`, so skipping
    // duplicate re-queuing avoids wasting expansion budget or `seen_splits` slots on `-S -i` /
    // `-S -u Fk` floods.
    if starts_with_flag && is_complete_env_flag_prefix(&split_tokens) {
        return;
    }
    let env_prefix_cost = 3 + SEGMENT_TOKEN_COST_BYTES;
    if starts_with_flag && max_bytes <= env_prefix_cost.saturating_add(SEGMENT_TOKEN_COST_BYTES) {
        extra_queue.stopped = true;
        return;
    }

    let mut combined: Vec<SegmentToken<'static>> = Vec::new();
    let mut total_bytes = 0usize;

    if starts_with_flag {
        combined.push(SegmentToken {
            text: Cow::Owned("env".to_owned()),
            was_quoted: false,
            is_redirect: false,
            maybe_prose: false,
        });
        total_bytes = total_bytes.saturating_add(env_prefix_cost);
    }

    let mut truncated = false;
    for tok in split_tokens {
        if combined.len() >= MAX_EXPANDED_TOKENS {
            truncated = true;
            break;
        }
        let tok_cost = tok.cost_bytes();
        if total_bytes.saturating_add(tok_cost) > max_bytes {
            let avail =
                max_bytes.saturating_sub(total_bytes.saturating_add(SEGMENT_TOKEN_COST_BYTES));
            if avail > 0 {
                let prefix = truncate_utf8_prefix(tok.text.as_ref(), avail);
                if !prefix.is_empty() {
                    total_bytes = total_bytes
                        .saturating_add(prefix.len().saturating_add(SEGMENT_TOKEN_COST_BYTES));
                    combined.push(SegmentToken {
                        text: Cow::Owned(prefix.to_owned()),
                        was_quoted: tok.was_quoted,
                        is_redirect: tok.is_redirect,
                        maybe_prose: tok.maybe_prose,
                    });
                }
            }
            truncated = true;
            break;
        }
        total_bytes = total_bytes.saturating_add(tok_cost);
        combined.push(tok.into_owned());
    }

    if !truncated && let Some(rest) = trailing {
        for tok in rest {
            if combined.len() >= MAX_EXPANDED_TOKENS {
                truncated = true;
                break;
            }
            let tok_cost = tok.cost_bytes();
            if total_bytes.saturating_add(tok_cost) > max_bytes {
                // Keep the accumulated command prefix instead of dropping it on trailing padding.
                truncated = true;
                break;
            }
            total_bytes = total_bytes.saturating_add(tok_cost);
            combined.push(tok.clone().into_owned());
        }
    }

    extra_queue.stopped |= truncated;
    let charge_bytes = bounded.len().max(total_bytes);
    if extra_queue.push_tokens(combined, charge_bytes) && seen_splits.len() < MAX_TOTAL_EXPANSIONS {
        seen_splits.push(bounded.to_owned());
    }
}

fn skip_env_flags(
    tokens: &[SegmentToken<'_>],
    mut idx: usize,
    extra_queue: &mut ExtraEvalQueue,
) -> usize {
    let mut seen_splits = Vec::new();

    while let Some(tok) = tokens.get(idx) {
        let text = tok.text.as_ref();
        if text == "--" {
            idx += 1;
            while let Some(env_tok) = tokens.get(idx)
                && is_env_assignment(env_tok.text.as_ref())
            {
                idx += 1;
            }
            return idx;
        }
        if text == "-" {
            idx += 1;
            continue;
        }
        if let Some((opt, inline_val)) = match_gnu_long_option(text, ENV_ALL_LONG_OPTIONS) {
            if opt == "split-string" {
                if let Some(val) = inline_val {
                    if extra_queue.can_queue() {
                        let unwrapped = maybe_unwrap_shell_quotes(val, tok.was_quoted);
                        push_env_split_tokens(
                            unwrapped,
                            tokens.get(idx + 1..),
                            &mut seen_splits,
                            extra_queue,
                        );
                    }
                    idx += 1;
                } else {
                    if extra_queue.can_queue()
                        && let Some(next) = tokens.get(idx + 1)
                    {
                        push_env_split_tokens(
                            next.text.as_ref(),
                            tokens.get(idx + 2..),
                            &mut seen_splits,
                            extra_queue,
                        );
                    }
                    idx += 2;
                }
                continue;
            }
            if ENV_VALUE_LONG_OPTIONS.contains(&opt) && inline_val.is_none() {
                idx += 2;
            } else {
                idx += 1;
            }
            continue;
        }
        if text.starts_with("--") {
            idx += 1;
            continue;
        }
        if let Some(short) = text.strip_prefix('-')
            && !short.is_empty()
        {
            let mut advance = 1usize;
            for (byte_idx, b) in short.bytes().enumerate() {
                match b {
                    b'S' => {
                        let attached = short.get(byte_idx + 1..).unwrap_or_default();
                        if !attached.is_empty() {
                            if extra_queue.can_queue() {
                                let unwrapped = maybe_unwrap_shell_quotes(attached, tok.was_quoted);
                                push_env_split_tokens(
                                    unwrapped,
                                    tokens.get(idx + 1..),
                                    &mut seen_splits,
                                    extra_queue,
                                );
                            }
                            advance = 1;
                        } else {
                            if extra_queue.can_queue()
                                && let Some(next) = tokens.get(idx + 1)
                            {
                                push_env_split_tokens(
                                    next.text.as_ref(),
                                    tokens.get(idx + 2..),
                                    &mut seen_splits,
                                    extra_queue,
                                );
                            }
                            advance = 2;
                        }
                        break;
                    }
                    b'u' | b'C' | b'a' | b'P' => {
                        let attached = short.get(byte_idx + 1..).unwrap_or_default();
                        advance = if attached.is_empty() { 2 } else { 1 };
                        break;
                    }
                    _ => {}
                }
            }
            idx += advance;
            continue;
        }
        if is_env_assignment(text) {
            idx += 1;
            continue;
        }
        break;
    }
    idx
}

fn resolve_command_verb(
    tokens: &[SegmentToken<'_>],
    extra_queue: &mut ExtraEvalQueue,
) -> Option<(usize, String)> {
    let mut idx = 0usize;
    while let Some(tok) = tokens.get(idx) {
        let text = tok.text.as_ref();
        if matches!(text, "(" | "{" | "!" | "&") {
            idx += 1;
            continue;
        }
        if !tok.was_quoted
            && (is_env_assignment(text)
                || matches!(
                    text,
                    "then" | "do" | "else" | "elif" | "if" | "while" | "until"
                ))
        {
            idx += 1;
            continue;
        }
        let candidate = if !tok.was_quoted {
            text.trim_start_matches(['(', '{', '!', '&'])
        } else {
            text
        };
        if candidate.is_empty() || (!tok.was_quoted && is_env_assignment(candidate)) {
            idx += 1;
            continue;
        }
        let base = command_basename(candidate);
        match base.as_str() {
            "sudo" => {
                idx = skip_sudo_flags(tokens, idx + 1, extra_queue);
            }
            "doas" => {
                idx = skip_wrapper_flags(tokens, idx + 1, DOAS_SHORT_VALUE_FLAGS, &[], &[], false);
            }
            "env" => {
                idx = skip_env_flags(tokens, idx + 1, extra_queue);
            }
            "exec" => {
                idx = skip_wrapper_flags(tokens, idx + 1, b"a", &[], &[], false);
            }
            "command" | "nohup" | "time" => {
                idx = skip_wrapper_flags(tokens, idx + 1, b"", &[], &[], false);
            }
            "nice" => {
                idx = skip_wrapper_flags(
                    tokens,
                    idx + 1,
                    b"n",
                    NICE_VALUE_LONG_OPTIONS,
                    NICE_ALL_LONG_OPTIONS,
                    false,
                );
            }
            "xargs" => {
                idx = skip_wrapper_flags(
                    tokens,
                    idx + 1,
                    XARGS_SHORT_VALUE_FLAGS,
                    XARGS_VALUE_LONG_OPTIONS,
                    XARGS_ALL_LONG_OPTIONS,
                    false,
                );
            }
            "eval" => {
                if extra_queue.can_queue() {
                    let arg_start = if tokens
                        .get(idx + 1)
                        .is_some_and(|next| next.text.as_ref() == "--")
                    {
                        idx + 2
                    } else {
                        idx + 1
                    };
                    if let Some(rest) = tokens.get(arg_start..)
                        && !rest.is_empty()
                    {
                        let max_bytes = extra_queue.max_next_bytes();
                        let joined = join_tokens_bounded(rest, max_bytes, &mut extra_queue.stopped);
                        extra_queue.push_command(joined);
                    }
                }
                return Some((idx, base));
            }
            _ => return Some((idx, base)),
        }
    }
    None
}

fn non_flag_args<'a>(
    args: &'a [SegmentToken<'_>],
    value_flags: &[&str],
) -> std::vec::IntoIter<&'a str> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut after_double_dash = false;

    while let Some(tok) = args.get(i) {
        let text = tok.text.as_ref();
        if !after_double_dash {
            if text == "--" {
                after_double_dash = true;
                i += 1;
                continue;
            }
            if value_flags.contains(&text) {
                i += 2;
                continue;
            }
            if text.starts_with('-') && text.len() > 1 {
                i += 1;
                continue;
            }
        }
        out.push(text);
        i += 1;
    }

    out.into_iter()
}

fn has_rm_recursive_and_force(args: &[SegmentToken<'_>]) -> bool {
    let mut has_recursive = false;
    let mut has_force = false;

    for tok in args {
        let text = tok.text.as_ref();
        if text == "--" {
            break;
        }
        if text.eq_ignore_ascii_case("--recursive") {
            has_recursive = true;
        } else if text.eq_ignore_ascii_case("--force") {
            has_force = true;
        } else if let Some(short) = text.strip_prefix('-')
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

fn is_powershell_switch_enabled(value: Option<&str>) -> bool {
    match value {
        None => true,
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "false" | "$false" | "0"
        ),
    }
}

fn has_powershell_remove_recurse_and_force(args: &[SegmentToken<'_>]) -> bool {
    let mut has_recurse = false;
    let mut has_force = false;

    for tok in args {
        let text = tok.text.as_ref();
        if text == "--" {
            break;
        }
        let Some(flag_body) = text.strip_prefix('-') else {
            continue;
        };
        if flag_body.starts_with('-') {
            continue;
        }
        let (flag_name, inline_val) = match flag_body.split_once(':') {
            Some((name, val)) => (name, Some(val)),
            None => (flag_body, None),
        };
        let lower = flag_name.to_ascii_lowercase();
        if !lower.is_empty()
            && "recurse".starts_with(&lower)
            && is_powershell_switch_enabled(inline_val)
        {
            has_recurse = true;
        } else if lower.len() >= 2
            && "force".starts_with(&lower)
            && is_powershell_switch_enabled(inline_val)
        {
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
    "--attr-source",
];

fn find_git_subcommand<'a, 'b>(
    args: &'b [SegmentToken<'a>],
) -> Option<(&'b str, &'b [SegmentToken<'a>])> {
    let mut i = 0usize;
    while let Some(tok) = args.get(i) {
        let text = tok.text.as_ref();
        if text == "--" {
            return None;
        }
        if GIT_GLOBAL_VALUE_FLAGS.contains(&text) {
            i += 2;
            continue;
        }
        if text.starts_with('-') {
            i += 1;
            continue;
        }
        let rest = args.get(i + 1..).unwrap_or_default();
        return Some((text, rest));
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
        let text = tok.text.as_ref();
        if !after_double_dash {
            if text == "--" {
                after_double_dash = true;
                i += 1;
                continue;
            }
            if GIT_PUSH_VALUE_FLAGS.contains(&text) {
                i += 2;
                continue;
            }
            if text.starts_with("--") {
                let lower = text.to_ascii_lowercase();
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
            if let Some(short) = text.strip_prefix('-') {
                if !short.is_empty() && short.bytes().any(|b| b == b'f') {
                    has_force = true;
                }
                i += 1;
                continue;
            }
        }

        // Positional refspec starting with `+` (e.g. `git push origin +main` or `+HEAD:main`).
        if text.starts_with('+') && text.len() > 1 {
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
        let text = tok.text.as_ref();
        if text == "--" {
            break;
        }
        if text.eq_ignore_ascii_case(flag) {
            return true;
        }
    }
    false
}

fn has_chmod_reference_flag(args: &[SegmentToken<'_>]) -> bool {
    for tok in args {
        let text = tok.text.as_ref();
        if text == "--" {
            break;
        }
        if text == "--reference" || text.starts_with("--reference=") {
            return true;
        }
    }
    false
}

fn is_insecure_chmod_mode(mode: &str) -> bool {
    // Octal modes: 3 or more octal digits (allowing arbitrary leading zeros like `00777`) where
    // the value fits in <= 4 significant octal digits and the `other` write bit (0o002) is set
    // (catches 777, 0777, 00777, 4777, 2777, 1777, 666, 00666, etc.).
    let significant = mode.trim_start_matches('0');
    if mode.len() >= 3
        && significant.len() <= 4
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
        let text = tok.text.as_ref();
        if text == "--" {
            break;
        }
        let lower = text.to_ascii_lowercase();
        if lower == "--in-place" || lower.starts_with("--in-place=") {
            return true;
        }
        if let Some(short) = text.strip_prefix('-')
            && !short.starts_with('-')
            && short.bytes().any(|b| b == b'i')
        {
            return true;
        }
    }
    false
}

fn maybe_unwrap_shell_quotes(value: &str, was_quoted: bool) -> &str {
    if was_quoted {
        return value;
    }
    let bytes = value.as_bytes();
    if bytes.len() < 2 {
        return value;
    }
    let Some(&quote) = bytes.first() else {
        return value;
    };
    if (quote != b'\'' && quote != b'"') || bytes.last() != Some(&quote) {
        return value;
    }
    let mut i = 1usize;
    while i + 1 < bytes.len() {
        let Some(&b) = bytes.get(i) else {
            return value;
        };
        if quote == b'"' && b == b'\\' && bytes.get(i + 1).is_some_and(u8::is_ascii) {
            if i + 2 >= bytes.len() {
                return value;
            }
            i += 2;
            continue;
        }
        if b == quote {
            return value;
        }
        i += 1;
    }
    value.get(1..bytes.len() - 1).unwrap_or(value)
}

fn join_tokens_bounded(tokens: &[SegmentToken<'_>], max_bytes: usize, cut: &mut bool) -> String {
    let mut out = String::new();
    for (idx, tok) in tokens.iter().enumerate() {
        let text = tok.text.as_ref();
        let sep = usize::from(idx > 0);
        if out.len().saturating_add(sep) >= max_bytes {
            *cut = true;
            break;
        }
        if sep > 0 {
            out.push(' ');
        }
        let avail = max_bytes.saturating_sub(out.len());
        if text.len() <= avail {
            out.push_str(text);
        } else {
            out.push_str(truncate_utf8_prefix(text, avail));
            *cut = true;
            break;
        }
    }
    out
}

fn extract_shell_inline_scripts(
    shell: &str,
    args: &[SegmentToken<'_>],
    cut: &mut bool,
) -> Vec<String> {
    let mut scripts = Vec::new();
    match shell {
        "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" => {
            extract_posix_shell_inline_scripts(args, &mut scripts);
        }
        "fish" => extract_fish_inline_scripts(args, &mut scripts),
        "pwsh" | "powershell" => extract_powershell_inline_scripts(args, &mut scripts, cut),
        "cmd" => extract_cmd_inline_scripts(args, &mut scripts, cut),
        _ => {}
    }
    scripts
}

fn is_plain_shell_opt_name(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.starts_with('+')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn extract_posix_shell_inline_scripts(args: &[SegmentToken<'_>], scripts: &mut Vec<String>) {
    let mut saw_c_flag = false;
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        let text = arg.text.as_ref();
        if text == "--" || text == "-" {
            if saw_c_flag
                && let Some(script) = args.get(i + 1)
                && !script.text.trim().is_empty()
            {
                scripts.push(script.text.as_ref().to_owned());
            }
            break;
        }
        if let Some(script) = text.strip_prefix("--command=") {
            let unwrapped = maybe_unwrap_shell_quotes(script, arg.was_quoted);
            if !unwrapped.trim().is_empty() {
                scripts.push(unwrapped.to_owned());
            }
            i += 1;
            continue;
        }
        if text == "--command" {
            if let Some(script) = args.get(i + 1)
                && !script.text.trim().is_empty()
            {
                scripts.push(script.text.as_ref().to_owned());
            }
            break;
        }
        if matches!(text, "--rcfile" | "--init-file") {
            i += 2;
            continue;
        }
        if text.starts_with("--") {
            i += 1;
            continue;
        }
        if (text.starts_with('-') || text.starts_with('+')) && text.len() > 1 {
            let is_minus = text.starts_with('-');
            let short = text.get(1..).unwrap_or_default();
            let mut needs_opt_arg = false;

            for (byte_idx, b) in short.bytes().enumerate() {
                if is_minus && b == b'c' {
                    saw_c_flag = true;
                }
                if b == b'o' || b == b'O' {
                    let attached = short.get(byte_idx + 1..).unwrap_or_default();
                    if attached.is_empty() {
                        needs_opt_arg = true;
                    } else if (!saw_c_flag || attached.len() == 1)
                        && args
                            .get(i + 1)
                            .is_some_and(|next| is_plain_shell_opt_name(next.text.as_ref()))
                        && args.get(i + 2).is_some()
                    {
                        if is_minus && attached.bytes().any(|ab| ab == b'c') {
                            saw_c_flag = true;
                        }
                        needs_opt_arg = true;
                    }
                    break;
                }
            }

            i += 1;
            if needs_opt_arg
                && let Some(next) = args.get(i)
                && !next.text.starts_with('-')
                && !next.text.starts_with('+')
            {
                i += 1;
            }
            continue;
        }
        if saw_c_flag && !text.trim().is_empty() {
            scripts.push(text.to_owned());
        }
        break;
    }
}

fn extract_fish_inline_scripts(args: &[SegmentToken<'_>], scripts: &mut Vec<String>) {
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        let text = arg.text.as_ref();
        if text == "--" {
            break;
        }
        if let Some((opt, inline_val)) = match_gnu_long_option(text, FISH_ALL_LONG_OPTIONS) {
            if matches!(opt, "command" | "init-command") {
                if let Some(script) = inline_val {
                    let unwrapped = maybe_unwrap_shell_quotes(script, arg.was_quoted);
                    if !unwrapped.trim().is_empty() {
                        scripts.push(unwrapped.to_owned());
                    }
                    i += 1;
                } else {
                    if let Some(script) = args.get(i + 1)
                        && !script.text.trim().is_empty()
                    {
                        scripts.push(script.text.as_ref().to_owned());
                    }
                    i += 2;
                }
                continue;
            }
            if FISH_VALUE_LONG_OPTIONS.contains(&opt) && inline_val.is_none() {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(short) = text.strip_prefix('-')
            && !short.starts_with('-')
            && !short.is_empty()
        {
            let mut advance = 1usize;
            for (byte_idx, b) in short.bytes().enumerate() {
                match b {
                    b'c' | b'C' => {
                        let attached = short.get(byte_idx + 1..).unwrap_or_default();
                        if !attached.is_empty() {
                            let unwrapped = maybe_unwrap_shell_quotes(attached, arg.was_quoted);
                            if !unwrapped.trim().is_empty() {
                                scripts.push(unwrapped.to_owned());
                            }
                            advance = 1;
                        } else {
                            if let Some(script) = args.get(i + 1)
                                && !script.text.trim().is_empty()
                            {
                                scripts.push(script.text.as_ref().to_owned());
                            }
                            advance = 2;
                        }
                        break;
                    }
                    b'd' | b'o' | b'f' | b'p' => {
                        let attached = short.get(byte_idx + 1..).unwrap_or_default();
                        advance = if attached.is_empty() { 2 } else { 1 };
                        break;
                    }
                    _ => {}
                }
            }
            i += advance;
            continue;
        }
        if text.starts_with("--") {
            i += 1;
            continue;
        }
        break;
    }
}

fn is_powershell_command_flag(lower: &str) -> bool {
    matches!(
        lower,
        "c" | "cmd" | "com" | "comm" | "comma" | "comman" | "command" | "cwa"
    ) || (lower.len() >= 8 && "commandwithargs".starts_with(lower))
}

fn is_powershell_encoded_command_flag(lower: &str) -> bool {
    matches!(lower, "e" | "ec") || (lower.len() >= 2 && "encodedcommand".starts_with(lower))
}

fn is_powershell_value_flag(lower: &str) -> bool {
    matches!(lower, "ep" | "wd" | "if" | "of" | "w" | "v")
        || (lower.len() >= 2 && "executionpolicy".starts_with(lower))
        || (lower.len() >= 2 && "windowstyle".starts_with(lower))
        || (lower.len() >= 2 && "workingdirectory".starts_with(lower))
        || (lower.len() >= 4 && "configurationname".starts_with(lower))
        || (lower.len() >= 4 && "configurationfile".starts_with(lower))
        || (lower.len() >= 2 && "version".starts_with(lower))
        || (lower.len() >= 2 && "outputformat".starts_with(lower))
        || (lower.len() >= 3 && "inputformat".starts_with(lower))
        || (lower.len() >= 2 && "custompipename".starts_with(lower))
        || (lower.len() >= 2 && "settingsfile".starts_with(lower))
}

fn extract_powershell_inline_scripts(
    args: &[SegmentToken<'_>],
    scripts: &mut Vec<String>,
    cut: &mut bool,
) {
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        let text = arg.text.as_ref();
        if text == "--" {
            break;
        }
        let Some(flag_body) = text
            .strip_prefix("--")
            .or_else(|| text.strip_prefix('-'))
            .or_else(|| text.strip_prefix('/'))
        else {
            break;
        };
        let (flag_name, inline_val) = match flag_body.split_once([':', '=']) {
            Some((name, val)) => (name, Some(maybe_unwrap_shell_quotes(val, arg.was_quoted))),
            None => (flag_body, None),
        };
        let lower = flag_name.to_ascii_lowercase();

        if is_powershell_command_flag(&lower) {
            if let Some(val) = inline_val {
                if !val.trim().is_empty() {
                    scripts.push(val.to_owned());
                }
                if let Some(rest) = args.get(i + 1..)
                    && !rest.is_empty()
                {
                    scripts.push(format!(
                        "{val} {}",
                        join_tokens_bounded(rest, MAX_SINGLE_EXPANSION_BYTES, cut)
                    ));
                }
            } else if let Some(rest) = args.get(i + 1..) {
                if let Some(first) = rest.first()
                    && !first.text.trim().is_empty()
                {
                    scripts.push(first.text.as_ref().to_owned());
                }
                if rest.len() > 1 {
                    scripts.push(join_tokens_bounded(rest, MAX_SINGLE_EXPANSION_BYTES, cut));
                }
            }
            break;
        }

        if is_powershell_encoded_command_flag(&lower) {
            let encoded = inline_val.or_else(|| args.get(i + 1).map(|next| next.text.as_ref()));
            if let Some(raw) = encoded
                && !raw.trim().is_empty()
            {
                scripts.extend(decode_powershell_encoded_command(raw));
            }
            break;
        }

        if matches!(lower.as_str(), "f" | "fi" | "fil" | "file") {
            break;
        }

        if inline_val.is_none() && is_powershell_value_flag(&lower) {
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

fn extract_cmd_inline_scripts(
    args: &[SegmentToken<'_>],
    scripts: &mut Vec<String>,
    cut: &mut bool,
) {
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        let text = arg.text.as_ref();
        if !text.starts_with('/') {
            break;
        }

        let bytes = text.as_bytes();
        let mut pos = 0usize;
        let mut found_exec = false;
        while bytes.get(pos) == Some(&b'/') {
            let Some(&flag_byte) = bytes.get(pos + 1) else {
                break;
            };
            match flag_byte.to_ascii_lowercase() {
                b'c' | b'k' | b'r' => {
                    let inline_head = text.get(pos + 2..).unwrap_or_default();
                    if !inline_head.trim().is_empty() {
                        push_cmd_script_candidate(inline_head, scripts);
                        if let Some(rest) = args.get(i + 1..)
                            && !rest.is_empty()
                        {
                            let joined = join_tokens_bounded(rest, MAX_SINGLE_EXPANSION_BYTES, cut);
                            push_cmd_script_candidate(&format!("{inline_head} {joined}"), scripts);
                        }
                    } else if let Some(rest) = args.get(i + 1..) {
                        if let Some(first) = rest.first() {
                            push_cmd_script_candidate(first.text.as_ref(), scripts);
                        }
                        if rest.len() > 1 {
                            push_cmd_script_candidate(
                                &join_tokens_bounded(rest, MAX_SINGLE_EXPANSION_BYTES, cut),
                                scripts,
                            );
                        }
                    }
                    found_exec = true;
                    break;
                }
                b if b.is_ascii_alphabetic() => {
                    pos += 2;
                    if bytes.get(pos) == Some(&b':') {
                        pos += 1;
                        while let Some(&b2) = bytes.get(pos) {
                            if b2 == b'/' {
                                break;
                            }
                            pos += 1;
                        }
                    }
                }
                _ => break,
            }
        }

        if found_exec {
            break;
        }
        i += 1;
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
    if input.len() > MAX_ENCODED_COMMAND_BYTES {
        return None;
    }
    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() || cleaned.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3 + 3);
    let (chunks, rem) = cleaned.as_chunks::<4>();
    let mut saw_pad = false;
    for &[a_raw, b_raw, c_raw, d_raw] in chunks {
        if saw_pad {
            return None;
        }
        let a = decode_base64_char(a_raw)?;
        let b = decode_base64_char(b_raw)?;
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
    match *rem {
        [] => {}
        [a_raw, b_raw] => {
            if saw_pad {
                return None;
            }
            let a = decode_base64_char(a_raw)?;
            let b = decode_base64_char(b_raw)?;
            out.push((a << 2) | (b >> 4));
        }
        [a_raw, b_raw, c_raw] => {
            if saw_pad {
                return None;
            }
            let a = decode_base64_char(a_raw)?;
            let b = decode_base64_char(b_raw)?;
            let c = decode_base64_char(c_raw)?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        _ => return None,
    }
    Some(out)
}

fn decode_powershell_encoded_command(encoded: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(bytes) = decode_base64(encoded) else {
        return out;
    };
    let (pairs, trailing) = bytes.as_chunks::<2>();
    if !pairs.is_empty() && trailing.is_empty() {
        let units: Vec<u16> = pairs.iter().copied().map(u16::from_le_bytes).collect();
        if let Ok(utf16) = String::from_utf16(&units) {
            let cleaned = utf16.trim_start_matches('\u{feff}').replace('\0', "");
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
    }
    if let Ok(utf8) = std::str::from_utf8(&bytes) {
        let cleaned = utf8.trim_start_matches('\u{feff}').replace('\0', "");
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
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
            has_mutating_subcmd && args.iter().any(|tok| has_prod_word(tok.text.as_ref()))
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
            has_mutating_subcmd && args.iter().any(|tok| has_prod_word(tok.text.as_ref()))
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
                let d = is_deploy_word(tok.text.as_ref());
                let p = has_prod_word(tok.text.as_ref());
                if d && p {
                    return true;
                }
                saw_deploy |= d;
                saw_prod |= p;
            }
            saw_deploy && saw_prod
        }
        v if is_deploy_word(v) => {
            has_prod_word(v) || args.iter().any(|tok| has_prod_word(tok.text.as_ref()))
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
