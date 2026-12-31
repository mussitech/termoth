use std::borrow::Cow;
use std::cmp::Reverse;
use std::fmt;
use std::ops::Range;

use aho_corasick::{AhoCorasick, MatchKind as AcMatchKind};
use regex_automata::meta::{Builder as MetaBuilder, Config as MetaConfig, Regex as MetaRegex};
use regex_automata::{Input, MatchKind as RegexMatchKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::RedactError;

/// Explicit NFA compile memory ceiling (8 MiB) so untrusted custom rules cannot exhaust RAM.
const MAX_NFA_SIZE_BYTES: usize = 8 * 1024 * 1024;

/// Explicit full-DFA compile memory ceiling (64 KiB) to bound automaton construction.
const MAX_DFA_SIZE_BYTES: usize = 64 * 1024;

const ENV_SECRET_TRIGGER_PATTERN: &str = r"(?i)(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=";

enum BuiltinTriggerSpec {
    Literals {
        patterns: &'static [&'static str],
        case_insensitive: bool,
    },
    Regex(&'static str),
}

struct BuiltinRule {
    kind: &'static str,
    pattern: &'static str,
    collapsed_pattern: &'static str,
    prefilter_hints: &'static [&'static str],
    collapsed_triggers: BuiltinTriggerSpec,
    min_tail_before_end: usize,
}

/// Ordered built-in secret detection rules.
///
/// Order matters under `LeftmostFirst`: more specific prefixes (such as `sk-ant-`
/// and `sk_live_`) are placed ahead of broader prefixes (`sk-`), and complete PEM
/// blocks precede truncated PEM private keys.
const BUILTIN_RULES: &[BuiltinRule] = &[
    BuiltinRule {
        kind: "pem_private_key",
        pattern: r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        collapsed_pattern: r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        prefilter_hints: &["-----BEGIN "],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["-----BEGIN "],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "pem_private_key",
        pattern: r"(?m)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?:[ \t]*\r?\n)*[ \t]*[A-Za-z0-9+/=]{16,}[ \t]*(?:\r?\n[ \t]*[A-Za-z0-9+/=]+[ \t]*\r?$)*",
        collapsed_pattern: r"(?m)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?:[ \t]*\r?\n)*[ \t]*[A-Za-z0-9+/=]{16,}[ \t]*(?:\r?\n[ \t]*[A-Za-z0-9+/=]+[ \t]*\r?$)*",
        prefilter_hints: &[],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["-----BEGIN "],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "aws_key",
        pattern: r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        collapsed_pattern: r"(?:AKIA|ASIA)[0-9A-Z]{16}",
        prefilter_hints: &["AKIA", "ASIA"],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["AKIA", "ASIA"],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "anthropic_key",
        pattern: r"\bsk-ant-[A-Za-z0-9_-]{20,}\b",
        collapsed_pattern: r"sk-ant-[A-Za-z0-9_-]{20,}",
        prefilter_hints: &["sk-ant-"],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["sk-ant-"],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "stripe_key",
        pattern: r"\b(?:sk|rk)_live_[A-Za-z0-9]{16,}\b",
        collapsed_pattern: r"(?:sk|rk)_live_[A-Za-z0-9]{16,}",
        prefilter_hints: &["sk_live_", "rk_live_"],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["sk_live_", "rk_live_"],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "openai_key",
        pattern: r"\bsk-(?:proj-|svcacct-)?[A-Za-z0-9_-]{20,}\b",
        collapsed_pattern: r"sk-(?:proj-|svcacct-)?[A-Za-z0-9_-]{20,}",
        prefilter_hints: &["sk-"],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["sk-proj-", "sk-"],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "github_token",
        pattern: r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{22,})\b",
        collapsed_pattern: r"(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{22,})",
        prefilter_hints: &["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "slack_token",
        pattern: r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b",
        collapsed_pattern: r"xox[baprs]-[A-Za-z0-9-]{10,}",
        prefilter_hints: &["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "jwt",
        pattern: r"\beyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\b",
        collapsed_pattern: r"eyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}",
        prefilter_hints: &["eyJ"],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["eyJ"],
            case_insensitive: false,
        },
        min_tail_before_end: 7,
    },
    BuiltinRule {
        kind: "bearer_token",
        pattern: r#"(?i)\bAuthorization["']?\s*:\s*["']?Bearer\s+(?P<secret>[A-Za-z0-9._~+/=-]{8,})"#,
        collapsed_pattern: r"(?i)bearer\s*(?P<secret>[A-Za-z0-9._\-~+/=]{8,})",
        prefilter_hints: &["bearer"],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["bearer"],
            case_insensitive: true,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "db_password",
        pattern: r#"(?i)\b(?:postgres(?:ql)?|mysql|mariadb|mongodb(?:\+srv)?|rediss?)://[^:@/\s"'?]*:(?P<secret>[^/\s"'?]+)@"#,
        collapsed_pattern: r#"(?i)(?:postgres(?:ql)?|mysql|mariadb|mongodb(?:\+srv)?|rediss?)://[^:@/\s"'?]*:(?P<secret>[^/\s"'?]+)@"#,
        prefilter_hints: &[
            "postgres://",
            "postgresql://",
            "mysql://",
            "mariadb://",
            "mongodb://",
            "mongodb+srv://",
            "redis://",
            "rediss://",
        ],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &[
                "postgres://",
                "postgresql://",
                "mysql://",
                "mariadb://",
                "mongodb://",
                "mongodb+srv://",
                "redis://",
                "rediss://",
            ],
            case_insensitive: true,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "env_secret",
        pattern: r#"(?i)\b[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*"(?P<secret>(?:\\[^\r\n]|[^"\\\r\n]){4,})""#,
        collapsed_pattern: r#"(?i)[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*"(?P<secret>(?:\\[^\r\n]|[^"\\\r\n]){4,})""#,
        prefilter_hints: &[
            "api_key",
            "apikey",
            "secret",
            "access_key",
            "private_key",
            "token",
            "password",
            "passwd",
        ],
        collapsed_triggers: BuiltinTriggerSpec::Regex(ENV_SECRET_TRIGGER_PATTERN),
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "env_secret",
        pattern: r"(?i)\b[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*'(?P<secret>(?:\\[^\r\n]|[^'\\\r\n]){4,})'",
        collapsed_pattern: r"(?i)[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*'(?P<secret>(?:\\[^\r\n]|[^'\\\r\n]){4,})'",
        prefilter_hints: &[],
        collapsed_triggers: BuiltinTriggerSpec::Regex(ENV_SECRET_TRIGGER_PATTERN),
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "env_secret",
        pattern: r#"(?i)\b[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*(?P<secret>[^\s"']{4,})"#,
        collapsed_pattern: r#"(?i)[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*(?P<secret>[^\s"']{4,})"#,
        prefilter_hints: &[],
        collapsed_triggers: BuiltinTriggerSpec::Regex(ENV_SECRET_TRIGGER_PATTERN),
        min_tail_before_end: 1,
    },
];

/// A caller-supplied secret detection rule.
///
/// If the pattern defines a named capture group `(?P<secret>...)`, only that span
/// is replaced; otherwise the entire matched span is replaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRule {
    /// Tag identifier emitted inside `[REDACTED:<kind>:<sha256-4>]`.
    pub kind: String,
    /// Regular expression compatible with `regex-automata` linear-time engines.
    pub pattern: String,
    /// Optional case-insensitive literal hints enabling the Aho-Corasick fast-skip prefilter.
    pub prefilter_hints: Vec<String>,
}

impl CustomRule {
    /// Creates a custom redaction rule without prefilter hints.
    pub fn new(kind: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            pattern: pattern.into(),
            prefilter_hints: Vec::new(),
        }
    }

    /// Attaches case-insensitive literal prefilter hints that must occur for this rule to match.
    pub fn with_prefilter_hints(
        mut self,
        hints: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.prefilter_hints = hints.into_iter().map(Into::into).collect();
        self
    }
}

/// Metadata for a single redacted match.
///
/// Intentionally omits the raw secret bytes so findings are safe to log or serialize.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionFinding {
    /// Secret category tag (for example `aws_key`, `jwt`, or a custom rule kind).
    pub kind: String,
    /// First 4 lowercase hex characters of the SHA-256 digest of the matched secret.
    pub hash_prefix: String,
    /// Original byte range in the input string that was replaced.
    pub byte_range: Range<usize>,
}

/// Result of redacting an input string, including zero-copy output when clean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionReport<'a> {
    pub text: Cow<'a, str>,
    pub findings: Vec<RedactionFinding>,
}

impl RedactionReport<'_> {
    /// Returns `true` if at least one secret was redacted.
    pub fn has_redactions(&self) -> bool {
        !self.findings.is_empty()
    }
}

enum RuleTriggerFinder {
    Literals(AhoCorasick),
    Regex(MetaRegex),
    None,
}

impl RuleTriggerFinder {
    fn collect_triggers(&self, input: &str) -> Vec<usize> {
        let mut triggers = Vec::new();
        match self {
            Self::Literals(ac) => {
                if let Ok(iter) = ac.try_find_overlapping_iter(input) {
                    for m in iter {
                        triggers.push(m.start());
                    }
                }
            }
            Self::Regex(re) => {
                for m in re.find_iter(input) {
                    triggers.push(m.start());
                }
            }
            Self::None => return triggers,
        }
        if !triggers.is_sorted() {
            triggers.sort_unstable();
        }
        triggers.dedup();
        triggers
    }

    const fn has_triggers(&self) -> bool {
        !matches!(self, Self::None)
    }
}

struct CompiledCollapsedRule {
    kind: String,
    regex: MetaRegex,
    triggers: RuleTriggerFinder,
    min_tail_before_end: usize,
}

fn find_last_trigger(
    triggers: &[usize],
    m_start: usize,
    last_reprobe: usize,
    m_end: usize,
    min_tail_before_end: usize,
) -> Option<usize> {
    let max_t = m_end.checked_sub(min_tail_before_end)?;
    let upper = triggers.partition_point(|&t| t <= max_t);
    let candidate = *triggers.get(upper.checked_sub(1)?)?;
    (candidate > m_start && candidate > last_reprobe).then_some(candidate)
}

fn next_char_boundary(input: &str, idx: usize) -> usize {
    let mut next = idx.saturating_add(1).min(input.len());
    while next < input.len() && !input.is_char_boundary(next) {
        next += 1;
    }
    next
}

/// Linear-time, ReDoS-immune secret redactor backed by `regex-automata` and `aho-corasick`.
pub struct Redactor {
    prefilter: Option<AhoCorasick>,
    regex: MetaRegex,
    collapsed_rules: Vec<CompiledCollapsedRule>,
    rule_kinds: Vec<String>,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redactor")
            .field("rule_count", &self.rule_kinds.len())
            .field("prefilter_enabled", &self.prefilter.is_some())
            .finish_non_exhaustive()
    }
}

impl Redactor {
    /// Builds a redactor with all built-in secret rules and the Aho-Corasick fast prefilter.
    pub fn new() -> Result<Self, RedactError> {
        Self::with_custom_rules(std::iter::empty::<CustomRule>())
    }

    /// Builds a redactor combining all built-in rules with caller-supplied custom rules.
    pub fn with_custom_rules(
        custom_rules: impl IntoIterator<Item = CustomRule>,
    ) -> Result<Self, RedactError> {
        let mut patterns = Vec::with_capacity(BUILTIN_RULES.len());
        let mut rule_kinds = Vec::with_capacity(BUILTIN_RULES.len());
        let mut hints: Vec<String> = Vec::new();
        let mut custom_collapsed: Vec<(String, String)> = Vec::new();

        for rule in BUILTIN_RULES {
            patterns.push(rule.pattern.to_owned());
            rule_kinds.push(rule.kind.to_owned());
            hints.extend(rule.prefilter_hints.iter().map(|s| (*s).to_owned()));
        }

        let mut can_use_prefilter = true;
        for custom in custom_rules {
            if !is_valid_kind(&custom.kind) {
                return Err(RedactError::InvalidRuleKind(custom.kind));
            }
            if custom.prefilter_hints.is_empty()
                || custom.prefilter_hints.iter().any(String::is_empty)
            {
                can_use_prefilter = false;
            } else {
                hints.extend(custom.prefilter_hints);
            }
            custom_collapsed.push((custom.kind.clone(), custom.pattern.clone()));
            patterns.push(custom.pattern);
            rule_kinds.push(custom.kind);
        }

        let prefilter = if can_use_prefilter {
            let ac = AhoCorasick::builder()
                .ascii_case_insensitive(true)
                .match_kind(AcMatchKind::LeftmostFirst)
                .build(hints.iter().map(String::as_str))?;
            Some(ac)
        } else {
            None
        };

        let meta_config = || {
            MetaConfig::new()
                .match_kind(RegexMatchKind::LeftmostFirst)
                .nfa_size_limit(Some(MAX_NFA_SIZE_BYTES))
                .dfa_size_limit(Some(MAX_DFA_SIZE_BYTES))
        };

        let regex = MetaBuilder::new()
            .configure(meta_config())
            .build_many(&patterns)?;

        let mut collapsed_rules = Vec::with_capacity(BUILTIN_RULES.len() + custom_collapsed.len());
        for rule in BUILTIN_RULES {
            let compiled = MetaBuilder::new()
                .configure(meta_config())
                .build(rule.collapsed_pattern)?;
            let triggers = match rule.collapsed_triggers {
                BuiltinTriggerSpec::Literals {
                    patterns: lit_pats,
                    case_insensitive,
                } => {
                    let ac = AhoCorasick::builder()
                        .ascii_case_insensitive(case_insensitive)
                        .match_kind(AcMatchKind::Standard)
                        .build(lit_pats)?;
                    RuleTriggerFinder::Literals(ac)
                }
                BuiltinTriggerSpec::Regex(pat) => {
                    let re = MetaBuilder::new().configure(meta_config()).build(pat)?;
                    RuleTriggerFinder::Regex(re)
                }
            };
            collapsed_rules.push(CompiledCollapsedRule {
                kind: rule.kind.to_owned(),
                regex: compiled,
                triggers,
                min_tail_before_end: rule.min_tail_before_end,
            });
        }
        for (kind, pattern) in custom_collapsed {
            let compiled = MetaBuilder::new()
                .configure(meta_config())
                .build(&pattern)?;
            collapsed_rules.push(CompiledCollapsedRule {
                kind,
                regex: compiled,
                triggers: RuleTriggerFinder::None,
                min_tail_before_end: 1,
            });
        }

        Ok(Self {
            prefilter,
            regex,
            collapsed_rules,
            rule_kinds,
        })
    }

    /// Redacts secrets in `input`, returning a borrowed slice when no secret is present.
    pub fn redact<'a>(&self, input: &'a str) -> Cow<'a, str> {
        self.redact_with_report(input).text
    }

    /// Redacts secrets in `input` and returns safe finding metadata alongside the output.
    pub fn redact_with_report<'a>(&self, input: &'a str) -> RedactionReport<'a> {
        if input.is_empty()
            || self
                .prefilter
                .as_ref()
                .is_some_and(|ac| !ac.is_match(input))
        {
            return RedactionReport {
                text: Cow::Borrowed(input),
                findings: Vec::new(),
            };
        }

        let mut out = String::new();
        let mut findings = Vec::new();
        let mut cursor = 0usize;

        for caps in self.regex.captures_iter(input) {
            let Some(pid) = caps.pattern() else {
                continue;
            };
            let Some(kind) = self.rule_kinds.get(pid.as_usize()) else {
                continue;
            };
            let Some(span) = caps
                .get_group_by_name("secret")
                .or_else(|| caps.get_group(0))
            else {
                continue;
            };

            let range = span.range();
            if range.start < cursor || range.is_empty() {
                continue;
            }
            let Some(secret_text) = input.get(range.start..range.end) else {
                continue;
            };
            if is_already_redacted(secret_text) {
                continue;
            }

            if findings.is_empty() {
                out.reserve(input.len());
            }
            if let Some(prefix) = input.get(cursor..range.start) {
                out.push_str(prefix);
            }

            let hash_prefix = sha256_prefix4(secret_text.as_bytes());
            out.push_str("[REDACTED:");
            out.push_str(kind);
            out.push(':');
            out.push_str(&hash_prefix);
            out.push(']');

            let end = range.end;
            findings.push(RedactionFinding {
                kind: kind.clone(),
                hash_prefix,
                byte_range: range,
            });
            cursor = end;
        }

        if findings.is_empty() {
            return RedactionReport {
                text: Cow::Borrowed(input),
                findings,
            };
        }

        if let Some(tail) = input.get(cursor..) {
            out.push_str(tail);
        }

        RedactionReport {
            text: Cow::Owned(out),
            findings,
        }
    }

    /// Redacts secrets in control-collapsed display text where `\n`/`\r`/`\t` separators have
    /// been removed. Each rule runs independently from byte `0` so a greedy match in one rule
    /// cannot consume the keyword prefix of a following secret rule, then overlapping spans are
    /// merged in linear time `O(R * n)`.
    pub fn redact_collapsed_with_report<'a>(&self, input: &'a str) -> RedactionReport<'a> {
        if input.is_empty()
            || self
                .prefilter
                .as_ref()
                .is_some_and(|ac| !ac.is_match(input))
        {
            return RedactionReport {
                text: Cow::Borrowed(input),
                findings: Vec::new(),
            };
        }

        let mut raw_spans: Vec<(usize, usize, usize, &str)> = Vec::new();
        for (rule_index, rule) in self.collapsed_rules.iter().enumerate() {
            let triggers = rule.triggers.collect_triggers(input);
            if rule.triggers.has_triggers() && triggers.is_empty() {
                continue;
            }

            let mut cursor = 0usize;
            let mut high_water = 0usize;
            let mut last_reprobe = 0usize;
            let mut caps = rule.regex.create_captures();

            while cursor < input.len() {
                let search = Input::new(input).span(cursor..input.len());
                rule.regex.captures(search, &mut caps);
                let Some(whole) = caps.get_match() else {
                    break;
                };
                let m_start = whole.start();
                let m_end = whole.end();

                if let Some(span) = caps
                    .get_group_by_name("secret")
                    .or_else(|| caps.get_group(0))
                {
                    let range = span.range();
                    if !range.is_empty()
                        && let Some(secret_text) = input.get(range.start..range.end)
                        && !is_already_redacted(secret_text)
                    {
                        raw_spans.push((range.start, range.end, rule_index, rule.kind.as_str()));
                    }
                }

                if m_end <= high_water {
                    cursor = high_water;
                    continue;
                }
                high_water = m_end;

                if let Some(reprobe_start) = find_last_trigger(
                    &triggers,
                    m_start,
                    last_reprobe,
                    m_end,
                    rule.min_tail_before_end,
                ) {
                    last_reprobe = reprobe_start;
                    cursor = reprobe_start;
                } else {
                    cursor = m_end.max(next_char_boundary(input, cursor));
                }
            }
        }

        if raw_spans.is_empty() {
            return RedactionReport {
                text: Cow::Borrowed(input),
                findings: Vec::new(),
            };
        }

        raw_spans.sort_by_key(|&(start, end, rule_index, _)| (start, Reverse(end), rule_index));

        let mut merged: Vec<(usize, usize, usize, &str)> = Vec::with_capacity(raw_spans.len());
        for (start, end, rule_index, kind) in raw_spans {
            if let Some(last) = merged.last_mut()
                && start < last.1
            {
                last.1 = last.1.max(end);
                if rule_index < last.2 {
                    last.2 = rule_index;
                    last.3 = kind;
                }
            } else {
                merged.push((start, end, rule_index, kind));
            }
        }

        let mut out = String::with_capacity(input.len());
        let mut findings = Vec::with_capacity(merged.len());
        let mut cursor = 0usize;

        for (start, end, _rule_index, kind) in merged {
            if start < cursor || end > input.len() || start >= end {
                continue;
            }
            let Some(secret_text) = input.get(start..end) else {
                continue;
            };
            if let Some(prefix) = input.get(cursor..start) {
                out.push_str(prefix);
            }

            let hash_prefix = sha256_prefix4(secret_text.as_bytes());
            out.push_str("[REDACTED:");
            out.push_str(kind);
            out.push(':');
            out.push_str(&hash_prefix);
            out.push(']');

            findings.push(RedactionFinding {
                kind: kind.to_owned(),
                hash_prefix,
                byte_range: start..end,
            });
            cursor = end;
        }

        if let Some(tail) = input.get(cursor..) {
            out.push_str(tail);
        }

        RedactionReport {
            text: Cow::Owned(out),
            findings,
        }
    }
}

/// Computes the first 4 lowercase hex characters of `SHA-256(bytes)`.
pub fn sha256_prefix4(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    hex::encode([digest[0], digest[1]])
}

/// Strictly validates an exact `[REDACTED:<kind>:<4-lowercase-hex>]` marker.
///
/// Any extra text, nested brackets, invalid kind, or non-4-hex hash returns `false`
/// so crafted values like `[REDACTED:fake:0000]AKIA...]` are never skipped.
fn is_already_redacted(value: &str) -> bool {
    let Some(inner) = value
        .strip_prefix("[REDACTED:")
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    let Some((kind, hash)) = inner.split_once(':') else {
        return false;
    };
    is_valid_kind(kind)
        && hash.len() == 4
        && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
