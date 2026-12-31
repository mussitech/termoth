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
const TRUNCATED_PEM_PATTERN: &str = r#"(?m)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?:[ \t]*(?:\r\n|\n|\r))*[ \t]*[A-Za-z0-9+/=]{16,}[ \t]*(?:(?:\r\n|\n|\r)(?:[ \t]*[A-Za-z0-9+/=]+[ \t]*(?:\r\n|\n|\r))*[ \t]*[A-Za-z0-9+/=]+[ \t]*(?:\r|$|["']))?"#;
const JWT_MIN_SEG_LEN: usize = 6;
const JWT_MIN_HEADER_LEN: usize = 3 + JWT_MIN_SEG_LEN;

enum BuiltinTriggerSpec {
    Literals {
        patterns: &'static [&'static str],
        case_insensitive: bool,
    },
    Regex(&'static str),
}

enum BuiltinCollapsedKind {
    AwsKey,
    Jwt,
    Regex(&'static str),
}

struct BuiltinRule {
    kind: &'static str,
    pattern: &'static str,
    collapsed: BuiltinCollapsedKind,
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
        collapsed: BuiltinCollapsedKind::Regex(
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        ),
        prefilter_hints: &["-----BEGIN "],
        collapsed_triggers: BuiltinTriggerSpec::Literals {
            patterns: &["-----BEGIN "],
            case_insensitive: false,
        },
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "pem_private_key",
        pattern: TRUNCATED_PEM_PATTERN,
        collapsed: BuiltinCollapsedKind::Regex(TRUNCATED_PEM_PATTERN),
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
        collapsed: BuiltinCollapsedKind::AwsKey,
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
        collapsed: BuiltinCollapsedKind::Regex(r"sk-ant-[A-Za-z0-9_-]{20,}"),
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
        collapsed: BuiltinCollapsedKind::Regex(r"(?:sk|rk)_live_[A-Za-z0-9]{16,}"),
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
        collapsed: BuiltinCollapsedKind::Regex(r"sk-(?:proj-|svcacct-)?[A-Za-z0-9_-]{20,}"),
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
        collapsed: BuiltinCollapsedKind::Regex(
            r"(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{22,})",
        ),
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
        collapsed: BuiltinCollapsedKind::Regex(r"xox[baprs]-[A-Za-z0-9-]{10,}"),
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
        collapsed: BuiltinCollapsedKind::Jwt,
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
        collapsed: BuiltinCollapsedKind::Regex(r"(?i)bearer\s*(?P<secret>[A-Za-z0-9._\-~+/=]{8,})"),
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
        collapsed: BuiltinCollapsedKind::Regex(
            r#"(?i)(?:postgres(?:ql)?|mysql|mariadb|mongodb(?:\+srv)?|rediss?)://[^:@/\s"'?]*:(?P<secret>[^/\s"'?]+)@"#,
        ),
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
        collapsed: BuiltinCollapsedKind::Regex(
            r#"(?i)[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*"(?P<secret>(?:\\[^\r\n]|[^"\\\r\n]){4,})""#,
        ),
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
        collapsed: BuiltinCollapsedKind::Regex(
            r"(?i)[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*'(?P<secret>(?:\\[^\r\n]|[^'\\\r\n]){4,})'",
        ),
        prefilter_hints: &[],
        collapsed_triggers: BuiltinTriggerSpec::Regex(ENV_SECRET_TRIGGER_PATTERN),
        min_tail_before_end: 1,
    },
    BuiltinRule {
        kind: "env_secret",
        pattern: r#"(?i)\b[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*(?P<secret>[^\s"']{4,})"#,
        collapsed: BuiltinCollapsedKind::Regex(
            r#"(?i)[A-Z0-9_]*(?:API_KEY|APIKEY|SECRET(?:_KEY|_ACCESS_KEY)?|ACCESS_KEY|PRIVATE_KEY|TOKEN|PASSWORD|PASSWD)\s*=\s*(?P<secret>[^\s"']{4,})"#,
        ),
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

enum CollapsedScanStrategy {
    AwsKey,
    Jwt,
    Regex(MetaRegex),
}

struct CompiledCollapsedRule {
    kind: String,
    strategy: CollapsedScanStrategy,
    triggers: RuleTriggerFinder,
    min_tail_before_end: usize,
}

fn is_jwt_seg_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn scan_collapsed_aws_keys<'a>(
    input: &str,
    triggers: &[usize],
    rule_index: usize,
    kind: &'a str,
    out: &mut Vec<(usize, usize, usize, &'a str)>,
) {
    let bytes = input.as_bytes();
    for &t in triggers {
        let Some(end) = t.checked_add(20) else {
            continue;
        };
        let Some(tail) = bytes.get(t + 4..end) else {
            continue;
        };
        if tail
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            out.push((t, end, rule_index, kind));
        }
    }
}

fn scan_collapsed_jwts<'a>(
    input: &str,
    rule_index: usize,
    kind: &'a str,
    out: &mut Vec<(usize, usize, usize, &'a str)>,
) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut segments: Vec<(usize, usize)> = Vec::new();

    while pos < len {
        while pos < len && !bytes.get(pos).copied().is_some_and(is_jwt_seg_byte) {
            pos += 1;
        }
        if pos >= len {
            break;
        }

        segments.clear();
        loop {
            let seg_start = pos;
            while pos < len && bytes.get(pos).copied().is_some_and(is_jwt_seg_byte) {
                pos += 1;
            }
            segments.push((seg_start, pos));

            if bytes.get(pos) == Some(&b'.')
                && bytes.get(pos + 1).copied().is_some_and(is_jwt_seg_byte)
            {
                pos += 1;
            } else {
                break;
            }
        }

        if segments.len() >= 3 {
            for win in segments.windows(3) {
                let &[(s0, e0), (s1, e1), (s2, e2)] = win else {
                    continue;
                };
                if e1.saturating_sub(s1) < JWT_MIN_SEG_LEN
                    || e2.saturating_sub(s2) < JWT_MIN_SEG_LEN
                {
                    continue;
                }
                if let Some(seg0) = input.get(s0..e0)
                    && let Some(rel) = seg0.find("eyJ")
                {
                    let start = s0.saturating_add(rel);
                    if e0.saturating_sub(start) >= JWT_MIN_HEADER_LEN {
                        out.push((start, e2, rule_index, kind));
                    }
                }
            }
        }
    }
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
            let strategy = match rule.collapsed {
                BuiltinCollapsedKind::AwsKey => CollapsedScanStrategy::AwsKey,
                BuiltinCollapsedKind::Jwt => CollapsedScanStrategy::Jwt,
                BuiltinCollapsedKind::Regex(pat) => CollapsedScanStrategy::Regex(
                    MetaBuilder::new().configure(meta_config()).build(pat)?,
                ),
            };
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
                strategy,
                triggers,
                min_tail_before_end: rule.min_tail_before_end,
            });
        }
        for (kind, pattern) in custom_collapsed {
            let stripped = strip_word_boundaries(&pattern);
            let compiled = if !stripped.is_empty() && stripped != pattern {
                match MetaBuilder::new().configure(meta_config()).build(&stripped) {
                    Ok(re) => re,
                    Err(_) => MetaBuilder::new()
                        .configure(meta_config())
                        .build(&pattern)?,
                }
            } else {
                MetaBuilder::new()
                    .configure(meta_config())
                    .build(&pattern)?
            };
            collapsed_rules.push(CompiledCollapsedRule {
                kind,
                strategy: CollapsedScanStrategy::Regex(compiled),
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

            let regex = match &rule.strategy {
                CollapsedScanStrategy::AwsKey => {
                    scan_collapsed_aws_keys(
                        input,
                        &triggers,
                        rule_index,
                        rule.kind.as_str(),
                        &mut raw_spans,
                    );
                    continue;
                }
                CollapsedScanStrategy::Jwt => {
                    scan_collapsed_jwts(input, rule_index, rule.kind.as_str(), &mut raw_spans);
                    continue;
                }
                CollapsedScanStrategy::Regex(regex) => regex,
            };

            let mut cursor = 0usize;
            let mut high_water = 0usize;
            let mut last_reprobe = 0usize;
            let mut caps = regex.create_captures();

            while cursor < input.len() {
                let search = Input::new(input).span(cursor..input.len());
                regex.captures(search, &mut caps);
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
                    cursor = high_water.max(next_char_boundary(input, cursor));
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

/// Returns `true` when `value` is an exact `[REDACTED:<kind>:<4-lowercase-hex>]` marker.
///
/// Any extra text, nested brackets, invalid kind, or non-4-hex hash returns `false`
/// so crafted values like `[REDACTED:fake:0000]AKIA...]` are never treated as already redacted.
#[must_use]
pub fn is_redaction_marker(value: &str) -> bool {
    is_already_redacted(value)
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

/// Strips unescaped `\b` (and braced `\b{start}`/`\b{end}`/`\b{start-half}`/`\b{end-half}`)
/// word-boundary assertions outside `[...]` character classes, `\Q...\E` literal quotes, and
/// `(?x)` verbose-mode `#...\n` comments so custom rules still match glued/control-collapsed
/// text in Pass 2.
fn strip_word_boundaries(pattern: &str) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ClassState {
        AfterOpen,
        AfterNegate,
        Body,
    }

    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.char_indices().peekable();
    let mut class_stack: Vec<ClassState> = Vec::new();
    let mut verbose_stack: Vec<bool> = vec![false];
    let mut in_literal_quote = false;

    while let Some((_, ch)) = chars.next() {
        if in_literal_quote {
            out.push(ch);
            if ch == '\\' && chars.next_if(|&(_, next)| next == 'E').is_some() {
                out.push('E');
                in_literal_quote = false;
            }
            continue;
        }

        let verbose = verbose_stack.last().copied().unwrap_or(false);

        if let Some(state) = class_stack.last_mut() {
            match ch {
                '\\' => {
                    *state = ClassState::Body;
                    out.push(ch);
                    if let Some((_, next)) = chars.next() {
                        out.push(next);
                    }
                }
                '#' if verbose => {
                    out.push(ch);
                    for (_, comment_ch) in chars.by_ref() {
                        out.push(comment_ch);
                        if comment_ch == '\n' {
                            break;
                        }
                    }
                }
                '^' if *state == ClassState::AfterOpen => {
                    *state = ClassState::AfterNegate;
                    out.push(ch);
                }
                ']' if *state != ClassState::Body => {
                    *state = ClassState::Body;
                    out.push(ch);
                }
                '[' => {
                    *state = ClassState::Body;
                    class_stack.push(ClassState::AfterOpen);
                    out.push(ch);
                }
                ']' => {
                    class_stack.pop();
                    out.push(ch);
                }
                _ if verbose && ch.is_whitespace() => {
                    out.push(ch);
                }
                _ => {
                    *state = ClassState::Body;
                    out.push(ch);
                }
            }
            continue;
        }

        match ch {
            '\\' => {
                let Some((next_idx, next)) = chars.next() else {
                    out.push('\\');
                    continue;
                };
                match next {
                    'b' => {
                        if let Some(rest) = pattern.get(next_idx + 1..)
                            && let Some(suffix) = ["{start}", "{end}", "{start-half}", "{end-half}"]
                                .into_iter()
                                .find(|suffix| rest.starts_with(suffix))
                        {
                            let skip_end = next_idx + 1 + suffix.len();
                            while chars.next_if(|&(pos, _)| pos < skip_end).is_some() {}
                        }
                    }
                    'Q' => {
                        out.push('\\');
                        out.push('Q');
                        in_literal_quote = true;
                    }
                    _ => {
                        out.push('\\');
                        out.push(next);
                    }
                }
            }
            '#' if verbose => {
                out.push(ch);
                for (_, comment_ch) in chars.by_ref() {
                    out.push(comment_ch);
                    if comment_ch == '\n' {
                        break;
                    }
                }
            }
            '(' => {
                out.push('(');
                if chars.next_if(|&(_, next)| next == '?').is_some() {
                    out.push('?');
                    let mut next_verbose = verbose;
                    let mut negating = false;
                    while let Some((_, flag_ch)) = chars.next_if(|&(_, c)| {
                        matches!(c, 'i' | 'm' | 's' | 'R' | 'U' | 'u' | 'x' | '-')
                    }) {
                        out.push(flag_ch);
                        match flag_ch {
                            '-' => negating = true,
                            'x' => next_verbose = !negating,
                            _ => {}
                        }
                    }
                    if chars.next_if(|&(_, c)| c == ')').is_some() {
                        out.push(')');
                        if let Some(top) = verbose_stack.last_mut() {
                            *top = next_verbose;
                        }
                    } else if chars.next_if(|&(_, c)| c == ':').is_some() {
                        out.push(':');
                        verbose_stack.push(next_verbose);
                    } else {
                        verbose_stack.push(verbose);
                    }
                } else {
                    verbose_stack.push(verbose);
                }
            }
            ')' => {
                if verbose_stack.len() > 1 {
                    verbose_stack.pop();
                }
                out.push(')');
            }
            '[' => {
                class_stack.push(ClassState::AfterOpen);
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_word_boundary_rule_redacts_collapsed_text_and_preserves_escapes()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            strip_word_boundaries(r"\bVAULT_[A-Z0-9]{12}\b"),
            r"VAULT_[A-Z0-9]{12}"
        );
        assert_eq!(
            strip_word_boundaries(r"\\b[\b][a-z--[\b]]\b"),
            r"\\b[\b][a-z--[\b]]"
        );
        assert_eq!(
            strip_word_boundaries(r"\[tag\b\]\Q\b[\E\b"),
            r"\[tag\]\Q\b[\E"
        );
        let verbose_pat = "(?x) # prefix [\n\\bVAULT_[A-Z0-9]{12}\\b";
        assert_eq!(
            strip_word_boundaries(verbose_pat),
            "(?x) # prefix [\nVAULT_[A-Z0-9]{12}"
        );
        assert_eq!(
            strip_word_boundaries("(?x:(?-x:#[\\b])#[\n\\b)"),
            "(?x:(?-x:#[\\b])#[\n)"
        );
        assert_eq!(strip_word_boundaries("(?x)[ ]\\b]\\b"), "(?x)[ ]\\b]");

        let redactor = Redactor::with_custom_rules([CustomRule::new(
            "custom_vault",
            r"\bVAULT_[A-Z0-9]{12}\b",
        )
        .with_prefilter_hints(["VAULT_"])])?;
        let secret = "VAULT_ABCDEF123456";
        let input = format!("prefix{secret}");
        let expected = format!(
            "prefix[REDACTED:custom_vault:{}]",
            sha256_prefix4(secret.as_bytes())
        );
        let report = redactor.redact_collapsed_with_report(&input);
        assert_eq!(report.findings.len(), 1);
        assert!(!report.text.contains(secret));
        assert_eq!(report.text.as_ref(), expected);

        let verbose_rule =
            CustomRule::new("custom_vault", verbose_pat).with_prefilter_hints(["VAULT_"]);
        let verbose_redactor = Redactor::with_custom_rules([verbose_rule])?;
        let verbose_report = verbose_redactor.redact_collapsed_with_report(&input);
        assert_eq!(verbose_report.findings.len(), 1);
        assert!(!verbose_report.text.contains(secret));
        assert_eq!(verbose_report.text.as_ref(), expected);
        Ok(())
    }

    #[test]
    fn truncated_pem_mixed_eol_and_quotes_redact_all_lines_and_preserve_prose()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let hdr = ["-----BEGIN EC PRIVATE ", "KEY-----"].concat();
        let line1 = "MIIEmixedeolline1base6401234567==";
        let line2 = "MIIEmixedeolline2base6498765432==";
        let line3 = "MIIEmixedeolline3base6400112233==";
        let line4 = "MIIEmixedeolline4base6444556677==";

        for (label, input, lines) in [
            (
                "bare-cr",
                format!("{hdr}\r{line1}\r{line2}"),
                [line1, line2].as_slice(),
            ),
            (
                "lf+cr",
                format!("{hdr}\n{line1}\n{line2}\r{line3}"),
                [line1, line2, line3].as_slice(),
            ),
            (
                "crlf+cr",
                format!("{hdr}\r\n{line1}\r\n{line2}\r{line3}"),
                [line1, line2, line3].as_slice(),
            ),
            (
                "cr+crlf",
                format!("{hdr}\r{line1}\r{line2}\r\n{line3}\r\n{line4}"),
                [line1, line2, line3, line4].as_slice(),
            ),
        ] {
            let report = redactor.redact_with_report(&input);
            assert_eq!(report.findings.len(), 1, "case {label}");
            assert!(
                report.text.starts_with("[REDACTED:pem_private_key:") && report.text.ends_with(']'),
                "case {label}: {}",
                report.text
            );
            for line in lines {
                assert!(!report.text.contains(line), "case {label} leaked {line}");
            }
        }

        let cr_prose = format!("{hdr}\r{line1}\r{line2}\r{line3}\rNormal prose");
        let cr_report = redactor.redact_with_report(&cr_prose);
        assert_eq!(cr_report.findings.len(), 1);
        for line in [line1, line2, line3] {
            assert!(!cr_report.text.contains(line));
        }
        assert!(cr_report.text.ends_with("]Normal prose"));

        let lf_prose = format!("{hdr}\n{line1}\n{line2}\nNormal prose");
        let lf_report = redactor.redact_with_report(&lf_prose);
        assert_eq!(lf_report.findings.len(), 1);
        assert!(!lf_report.text.contains(line1));
        assert!(!lf_report.text.contains(line2));
        assert!(lf_report.text.ends_with("]\nNormal prose"));

        for (label, quote) in [("double-quote", '"'), ("single-quote", '\'')] {
            let quoted = format!("echo {quote}{hdr}\n{line1}\n{line2}{quote} && echo ok");
            let report = redactor.redact_with_report(&quoted);
            assert_eq!(report.findings.len(), 1, "case {label}");
            assert!(!report.text.contains(line1), "case {label} leaked line1");
            assert!(!report.text.contains(line2), "case {label} leaked line2");
            assert!(
                report.text.ends_with("] && echo ok"),
                "case {label}: {}",
                report.text
            );
        }

        Ok(())
    }
}
