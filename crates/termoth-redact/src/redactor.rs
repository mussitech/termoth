use std::borrow::Cow;
use std::cell::OnceCell;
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

/// How far before a value its assigned name is looked for. A bound keeps the scan linear.
const ASSIGNMENT_LOOKBACK_BYTES: usize = 96;

/// Names that end like a secret's and configure a tokenizer.
const TOKENIZER_NAMES: &[&str] = &[
    "pad_token",
    "eos_token",
    "bos_token",
    "unk_token",
    "sep_token",
    "cls_token",
    "mask_token",
];

/// Values a tokenizer name is given. A closed list, so that no secret can be one of them.
const SPECIAL_TOKENS: &[&str] = &[
    "</s>",
    "<pad>",
    "<unk>",
    "<eos>",
    "<bos>",
    "<sep>",
    "<cls>",
    "<mask>",
    "[PAD]",
    "[UNK]",
    "[SEP]",
    "[CLS]",
    "[MASK]",
    "<|pad|>",
    "<|endoftext|>",
    "<|end_of_text|>",
    "<|eot_id|>",
    "<|im_end|>",
];

const TOKEN_LIMIT_NAMES: &[&str] = &["max_token", "min_token"];

/// Names that end in `PASSWORD` and switch a password policy on or off.
const PASSWORD_SWITCH_NAMES: &[&str] = &[
    "allow_empty_password",
    "allow_empty_root_password",
    "random_root_password",
];

/// A caller's rule that borrows the `env_secret` kind is never exempted.
fn is_builtin_env_secret(rule_index: usize, kind: &str) -> bool {
    rule_index < BUILTIN_RULES.len() && kind == "env_secret"
}

/// Returns `true` for the few assignments the `env_secret` rules match that hold no secret. Both
/// the name and the value have to be known ones; anything else stays hidden.
fn is_harmless_assignment(input: &str, value_start: usize, value: &str) -> bool {
    let window = input.floor_char_boundary(value_start.saturating_sub(ASSIGNMENT_LOOKBACK_BYTES));
    let Some(before) = input.get(window..value_start) else {
        return false;
    };
    let before = before.strip_suffix(['"', '\'']).unwrap_or(before);
    let Some(before) = before.trim_end().strip_suffix('=') else {
        return false;
    };
    let before = before.trim_end();
    let name_start =
        match before.rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
            Some(at) => next_char_boundary(before, at),
            // The name may run on before the window.
            None if window > 0 => return false,
            None => 0,
        };
    let Some(name) = before.get(name_start..) else {
        return false;
    };
    let name = name
        .trim_start_matches('-')
        .to_ascii_lowercase()
        .replace('-', "_");
    let is_one_of = |names: &[&str]| {
        names.iter().any(|known| {
            name.strip_suffix(known)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('_'))
        })
    };
    let value = value.trim_end_matches([';', ',', ')']);

    if is_one_of(TOKENIZER_NAMES) {
        let referenced = value
            .strip_prefix("self.")
            .unwrap_or(value)
            .strip_prefix("tokenizer.");
        SPECIAL_TOKENS.contains(&value) || referenced.is_some_and(|r| TOKENIZER_NAMES.contains(&r))
    } else if TOKEN_LIMIT_NAMES.contains(&name.as_str()) {
        // No prefix: `SMS_MAX_TOKEN` or the like may well be a code.
        value.len() <= 7 && value.bytes().all(|b| b.is_ascii_digit())
    } else {
        is_one_of(PASSWORD_SWITCH_NAMES)
            && (value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false"))
    }
}

/// Whether the line of `text` that ends at `line_end` is closed by a harmless assignment.
fn ends_in_harmless_assignment(text: &str, line_end: usize) -> bool {
    let window = text.floor_char_boundary(line_end.saturating_sub(ASSIGNMENT_LOOKBACK_BYTES));
    let Some(line) = text.get(window..line_end) else {
        return false;
    };
    let line = line
        .trim_end_matches([' ', '\t'])
        .trim_end_matches(['"', '\'']);
    let Some((name, rest)) = line.rsplit_once('=') else {
        return false;
    };
    let value = rest.trim_start().trim_start_matches(['"', '\'']);
    let value_start = window + name.len() + 1 + (rest.len() - value.len());
    is_harmless_assignment(text, value_start, value)
}

/// A caller-supplied secret detection rule.
///
/// If the pattern defines a named capture group `(?P<secret>...)`, only that span
/// is replaced; otherwise the entire matched span is replaced.
///
/// Limit: [`Redactor::redact`] and [`Redactor::redact_with_report`] find one match at a place, so a
/// custom rule does not see text that a built-in rule matched, even where the built-in rule then
/// keeps the value (a known harmless assignment). The other entry points run each rule on its own.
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
            if is_already_redacted(secret_text)
                || (is_builtin_env_secret(pid.as_usize(), kind)
                    && is_harmless_assignment(input, range.start, secret_text))
            {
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
        self.redact_collapsed_where(input, &|start, value| {
            is_harmless_assignment(input, start, value)
        })
    }

    /// The findings of a view collapsed from `pre`. Whether an assignment is harmless is read in
    /// `pre`, where its name is not glued to the line before it.
    fn redact_view(&self, pre: &str, view: &str, collapse: Collapse) -> Vec<RedactionFinding> {
        let starts = OnceCell::new();
        self.redact_collapsed_where(view, &|at, value| {
            let starts =
                starts.get_or_init(|| build_collapsed_to_pre_maps(pre, view.len(), collapse).0);
            starts.get(at).is_some_and(|&start| {
                pre.get(start..).is_some_and(|rest| rest.starts_with(value))
                    && is_harmless_assignment(pre, start, value)
            })
        })
        .findings
    }

    fn redact_collapsed_where<'a>(
        &self,
        input: &'a str,
        is_harmless: &dyn Fn(usize, &str) -> bool,
    ) -> RedactionReport<'a> {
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
                        && !(is_builtin_env_secret(rule_index, &rule.kind)
                            && is_harmless(range.start, secret_text))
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

    /// Performs non-mutating multi-pass span-union redaction across `raw`, ANSI/invisible-stripped
    /// `pre_cleaned`, control-boundary-normalized, and control-collapsed views, emits each merged
    /// `[REDACTED:<kind>:<hash4>]` marker once, sanitizes residual control/C1/BiDi/invisible
    /// characters, and truncates safely at a UTF-8 character boundary to at most `max_bytes`.
    #[must_use]
    pub fn redact_and_sanitize(&self, raw: &str, single_line: bool, max_bytes: usize) -> String {
        self.redact_and_sanitize_with_count(raw, single_line, max_bytes)
            .0
    }

    /// Like [`Self::redact_and_sanitize`], returning `(sanitized_text, merged_redaction_count)`.
    #[must_use]
    pub fn redact_and_sanitize_with_count(
        &self,
        raw: &str,
        single_line: bool,
        max_bytes: usize,
    ) -> (String, usize) {
        if raw.is_empty() {
            return (String::new(), 0);
        }

        let report_raw = self.redact_with_report(raw);

        let mut has_pre_clean = false;
        let mut has_stripped_control_or_escape = false;
        let mut pre_cleaned_buf = String::new();
        for_each_clean_unit(raw, |unit| match unit {
            CleanUnit::Keep { ch, .. } => {
                if has_pre_clean {
                    pre_cleaned_buf.push(ch);
                }
            }
            CleanUnit::LineSep { start, .. } => {
                if !has_pre_clean {
                    has_pre_clean = true;
                    pre_cleaned_buf.reserve(raw.len());
                    if let Some(prefix) = raw.get(..start) {
                        pre_cleaned_buf.push_str(prefix);
                    }
                }
                pre_cleaned_buf.push('\n');
            }
            CleanUnit::StrippedControlOrEscape { start, .. } => {
                if !has_pre_clean {
                    has_pre_clean = true;
                    pre_cleaned_buf.reserve(raw.len());
                    if let Some(prefix) = raw.get(..start) {
                        pre_cleaned_buf.push_str(prefix);
                    }
                }
                has_stripped_control_or_escape = true;
            }
            CleanUnit::StrippedInvisible { start, .. } => {
                if !has_pre_clean {
                    has_pre_clean = true;
                    pre_cleaned_buf.reserve(raw.len());
                    if let Some(prefix) = raw.get(..start) {
                        pre_cleaned_buf.push_str(prefix);
                    }
                }
            }
        });

        let pre_cleaned: Cow<'_, str> = if has_pre_clean {
            Cow::Owned(pre_cleaned_buf)
        } else {
            Cow::Borrowed(raw)
        };

        let report_pre_findings = if has_pre_clean {
            self.redact_with_report(&pre_cleaned).findings
        } else {
            Vec::new()
        };

        let boundary_normalized =
            has_stripped_control_or_escape.then(|| build_boundary_normalized(raw));
        let report_boundary_findings = match boundary_normalized.as_deref() {
            Some(view) => self.redact_with_report(view).findings,
            None => Vec::new(),
        };

        let (has_collapsed_controls, collapsed_len, report_collapsed_findings) = {
            let collapsed = build_collapsed_view(&pre_cleaned, Collapse::Controls);
            // Not `collapsed != pre_cleaned`: a view may keep line breaks that a single line drops.
            let has_controls = pre_cleaned.chars().any(is_unsafe_invisible_or_control);
            let len = collapsed.len();
            let findings = self.redact_view(&pre_cleaned, &collapsed, Collapse::Controls);
            (has_controls, len, findings)
        };

        // A pass of its own, so that it can only add to what the others hide.
        let (joined_len, report_joined_findings) = if pre_cleaned.contains("\\\n") {
            let joined = build_collapsed_view(&pre_cleaned, Collapse::ContinuedLines);
            let findings = self.redact_view(&pre_cleaned, &joined, Collapse::ContinuedLines);
            (joined.len(), findings)
        } else {
            (0, Vec::new())
        };

        let total_findings = report_raw.findings.len()
            + report_pre_findings.len()
            + report_boundary_findings.len()
            + report_collapsed_findings.len()
            + report_joined_findings.len();
        if total_findings == 0 {
            return (
                finalize_clean_text(&pre_cleaned, max_bytes, single_line, has_collapsed_controls),
                0,
            );
        }

        let mut intervals: Vec<(usize, usize, u8, String)> = Vec::with_capacity(total_findings);

        if !report_raw.findings.is_empty() {
            if has_pre_clean {
                let raw_to_pre = build_raw_to_pre_offsets(raw);
                push_mapped_findings(
                    raw,
                    &pre_cleaned,
                    &raw_to_pre,
                    report_raw.findings,
                    0,
                    &mut intervals,
                );
            } else {
                push_direct_findings(&pre_cleaned, report_raw.findings, 0, &mut intervals);
            }
        }

        push_direct_findings(&pre_cleaned, report_pre_findings, 1, &mut intervals);

        if !report_boundary_findings.is_empty()
            && let Some(view) = boundary_normalized.as_deref()
        {
            let boundary_to_pre = build_boundary_to_pre_offsets(raw, view.len());
            push_mapped_findings(
                view,
                &pre_cleaned,
                &boundary_to_pre,
                report_boundary_findings,
                2,
                &mut intervals,
            );
        }

        push_collapsed_findings(
            &pre_cleaned,
            collapsed_len,
            Collapse::Controls,
            report_collapsed_findings,
            3,
            &mut intervals,
        );
        push_collapsed_findings(
            &pre_cleaned,
            joined_len,
            Collapse::ContinuedLines,
            report_joined_findings,
            4,
            &mut intervals,
        );

        if intervals.is_empty() {
            return (
                finalize_clean_text(&pre_cleaned, max_bytes, single_line, has_collapsed_controls),
                0,
            );
        }

        let merged = merge_intervals(intervals);

        let mut redacted = String::with_capacity(pre_cleaned.len());
        let mut cursor = 0usize;
        let mut emitted_count = 0usize;
        for (start, end, _priority, kind) in merged {
            if start < cursor || end > pre_cleaned.len() || start >= end {
                continue;
            }
            if let Some(prefix) = pre_cleaned.get(cursor..start) {
                push_clean_slice(&mut redacted, prefix, single_line);
            }
            if let Some(secret_slice) = pre_cleaned.get(start..end) {
                let hash_prefix = sha256_prefix4(secret_slice.as_bytes());
                redacted.push_str("[REDACTED:");
                redacted.push_str(&kind);
                redacted.push(':');
                redacted.push_str(&hash_prefix);
                redacted.push(']');
                emitted_count += 1;
            }
            cursor = end;
        }
        if let Some(tail) = pre_cleaned.get(cursor..) {
            push_clean_slice(&mut redacted, tail, single_line);
        }

        (
            truncate_utf8(&redacted, max_bytes).to_owned(),
            emitted_count,
        )
    }

    /// Multiline document redactor that strips ANSI CSI/OSC/DCS/APC/PM/SOS escape sequences and
    /// disallowed invisible/BiDi/control characters in linear time while preserving the exact
    /// count and positions of literal `\n` bytes across both unredacted and redacted spans.
    ///
    /// # Architectural boundary
    /// - [`Self::redact_and_sanitize`] is the **single-field** redactor (used by `termoth-store`,
    ///   `termoth-timeline`, `termoth-daemon`, `termoth-hook`, `mthop`, JSONL transcripts, and
    ///   single-line fields); its collapsed pass strips ALL controls including literal `\n` and
    ///   `\t` so secrets split across `\n` (such as `AKIA0123\n456789ABCDEF`) are caught on every
    ///   field.
    /// - `redact_and_sanitize_preserving_lf` is the **multiline document** redactor (used before
    ///   `.lines()` on whole Markdown documents such as work-state and decisions files):
    ///   - Runs `raw`, `lf_clean`, `boundary` (word-boundary recovery across stripped controls),
    ///     and synthetic-newline `nl` passes so full-document multiline PEM blocks spanning `\n`,
    ///     `\r\n`, bare `\r`, `U+0085`, `U+2028`, and `U+2029` are always redacted while stripping
    ///     synthetic line separators rather than emitting extra `\n` bytes so caller 1-based line
    ///     numbers remain exact.
    ///   - Runs an **intra-line collapsed pass** (`build_collapsed_view(&lf_clean, true)`) that
    ///     strips all ANSI escapes, BiDi/invisible format characters, C0/C1 controls, and `\t`
    ///     while **intentionally preserving literal `\n` as a document line boundary** so adjacent
    ///     Markdown lines (lists, tables, headings, code fences) are never glued together and
    ///     repeated passes remain strictly linear and idempotent.
    #[must_use]
    pub fn redact_and_sanitize_preserving_lf<'a>(&self, raw: &'a str) -> Cow<'a, str> {
        if raw.is_empty() {
            return Cow::Borrowed(raw);
        }

        let raw_bytes = raw.as_bytes();
        let mut has_lf_clean = false;
        let mut has_synthetic_line_sep = false;
        let mut has_stripped_control_or_escape = false;
        let mut lf_clean_buf = String::new();

        for_each_clean_unit(raw, |unit| match unit {
            CleanUnit::Keep { ch, .. } => {
                if has_lf_clean {
                    lf_clean_buf.push(ch);
                }
            }
            CleanUnit::LineSep { start, end } => {
                let is_crlf = is_crlf_unit(raw_bytes, start, end);
                if !has_lf_clean {
                    has_lf_clean = true;
                    lf_clean_buf.reserve(raw.len());
                    if let Some(prefix) = raw.get(..start) {
                        lf_clean_buf.push_str(prefix);
                    }
                }
                if is_crlf {
                    lf_clean_buf.push('\n');
                } else {
                    has_synthetic_line_sep = true;
                }
            }
            CleanUnit::StrippedControlOrEscape { start, .. } => {
                if !has_lf_clean {
                    has_lf_clean = true;
                    lf_clean_buf.reserve(raw.len());
                    if let Some(prefix) = raw.get(..start) {
                        lf_clean_buf.push_str(prefix);
                    }
                }
                has_stripped_control_or_escape = true;
            }
            CleanUnit::StrippedInvisible { start, .. } => {
                if !has_lf_clean {
                    has_lf_clean = true;
                    lf_clean_buf.reserve(raw.len());
                    if let Some(prefix) = raw.get(..start) {
                        lf_clean_buf.push_str(prefix);
                    }
                }
            }
        });

        let lf_clean: Cow<'a, str> = if has_lf_clean {
            Cow::Owned(lf_clean_buf)
        } else {
            Cow::Borrowed(raw)
        };

        let report_raw = self.redact_with_report(raw);
        let report_lf = if has_lf_clean {
            self.redact_with_report(&lf_clean).findings
        } else {
            Vec::new()
        };

        let (intra_collapsed_len, report_intra_collapsed) = {
            let collapsed = build_collapsed_view(&lf_clean, Collapse::ControlsButLineFeed);
            let findings = self.redact_view(&lf_clean, &collapsed, Collapse::ControlsButLineFeed);
            (collapsed.len(), findings)
        };

        let nl_view = has_synthetic_line_sep.then(|| build_pre_cleaned_view(raw));
        let report_nl = match nl_view.as_deref() {
            Some(view) => self.redact_with_report(view).findings,
            None => Vec::new(),
        };

        let boundary_view = has_stripped_control_or_escape.then(|| build_boundary_normalized(raw));
        let report_boundary = match boundary_view.as_deref() {
            Some(view) => self.redact_with_report(view).findings,
            None => Vec::new(),
        };

        let total_findings = report_raw.findings.len()
            + report_lf.len()
            + report_intra_collapsed.len()
            + report_nl.len()
            + report_boundary.len();
        if total_findings == 0 {
            return lf_clean;
        }

        let mut intervals: Vec<(usize, usize, u8, String)> = Vec::with_capacity(total_findings);

        if !report_raw.findings.is_empty() {
            if has_lf_clean {
                let raw_to_lf = build_raw_to_lf_offsets(raw);
                push_mapped_findings(
                    raw,
                    &lf_clean,
                    &raw_to_lf,
                    report_raw.findings,
                    0,
                    &mut intervals,
                );
            } else {
                push_direct_findings(&lf_clean, report_raw.findings, 0, &mut intervals);
            }
        }

        if !report_nl.is_empty()
            && let Some(view) = nl_view.as_deref()
        {
            let nl_to_lf = build_nl_to_lf_offsets(raw, view.len());
            push_mapped_findings(view, &lf_clean, &nl_to_lf, report_nl, 1, &mut intervals);
        }

        if !report_boundary.is_empty()
            && let Some(view) = boundary_view.as_deref()
        {
            let boundary_to_lf = build_boundary_to_lf_offsets(raw, view.len());
            push_mapped_findings(
                view,
                &lf_clean,
                &boundary_to_lf,
                report_boundary,
                2,
                &mut intervals,
            );
        }

        push_direct_findings(&lf_clean, report_lf, 3, &mut intervals);
        push_collapsed_findings(
            &lf_clean,
            intra_collapsed_len,
            Collapse::ControlsButLineFeed,
            report_intra_collapsed,
            4,
            &mut intervals,
        );

        if intervals.is_empty() {
            return lf_clean;
        }

        let merged = merge_intervals(intervals);

        let mut out = String::with_capacity(lf_clean.len());
        let mut cursor = 0usize;
        for (start, end, _priority, kind) in merged {
            if start < cursor || end > lf_clean.len() || start >= end {
                continue;
            }
            if let Some(prefix) = lf_clean.get(cursor..start) {
                out.push_str(prefix);
            }
            if let Some(secret_slice) = lf_clean.get(start..end) {
                let hash_prefix = sha256_prefix4(secret_slice.as_bytes());
                out.push_str("[REDACTED:");
                out.push_str(&kind);
                out.push(':');
                out.push_str(&hash_prefix);
                out.push(']');
                let lf_count = secret_slice.bytes().filter(|&b| b == b'\n').count();
                for _ in 0..lf_count {
                    out.push('\n');
                }
            }
            cursor = end;
        }
        if let Some(tail) = lf_clean.get(cursor..) {
            out.push_str(tail);
        }

        Cow::Owned(out)
    }
}

const fn is_unsafe_invisible_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

const fn is_unicode_line_separator(ch: char) -> bool {
    matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}')
}

/// Returns `true` for C0/C1 control characters and Unicode `Default_Ignorable_Code_Point`,
/// BiDi override/isolate, variation-selector, filler, and tag characters, and the blank braille
/// pattern, that can split tokens or spoof terminal/UI display.
#[must_use]
pub fn is_unsafe_invisible_or_control(ch: char) -> bool {
    ch.is_control() || is_unsafe_invisible_format(ch)
}

enum CleanUnit {
    Keep { ch: char, start: usize, end: usize },
    LineSep { start: usize, end: usize },
    StrippedControlOrEscape { start: usize, end: usize },
    StrippedInvisible { start: usize, end: usize },
}

fn scan_csi_tail(bytes: &[u8], mut p: usize) -> usize {
    while bytes.get(p).is_some_and(|&b| (0x30..=0x3F).contains(&b)) {
        p += 1;
    }
    while bytes.get(p).is_some_and(|&b| (0x20..=0x2F).contains(&b)) {
        p += 1;
    }
    if bytes.get(p).is_some_and(|&b| (0x40..=0x7E).contains(&b)) {
        p += 1;
    }
    p
}

fn scan_delimited_escape(
    bytes: &[u8],
    payload_start: usize,
    allow_bel: bool,
    no_term_before: &mut usize,
) -> usize {
    if payload_start < *no_term_before {
        return payload_start;
    }
    let mut p = payload_start;
    while let Some(&b) = bytes.get(p) {
        if allow_bel && b == 0x07 {
            return p + 1;
        }
        if b == 0x1B && bytes.get(p + 1) == Some(&b'\\') {
            return p + 2;
        }
        if b == 0xC2 && bytes.get(p + 1) == Some(&0x9C) {
            return p + 2;
        }
        if b == b'\n' || b == b'\r' {
            *no_term_before = p;
            return payload_start;
        }
        p += 1;
    }
    *no_term_before = bytes.len();
    payload_start
}

fn for_each_clean_unit(raw: &str, mut emit: impl FnMut(CleanUnit)) {
    let bytes = raw.as_bytes();
    let mut pos = 0usize;
    let mut osc_no_term_before = 0usize;
    let mut st_no_term_before = 0usize;

    while let Some(rest) = raw.get(pos..) {
        let Some(ch) = rest.chars().next() else {
            break;
        };
        let ch_end = pos + ch.len_utf8();

        if ch == '\x1b' {
            let esc_end = match bytes.get(ch_end).copied() {
                Some(b'[') => scan_csi_tail(bytes, ch_end + 1),
                Some(b']') => {
                    scan_delimited_escape(bytes, ch_end + 1, true, &mut osc_no_term_before)
                }
                Some(b'P' | b'X' | b'^' | b'_') => {
                    scan_delimited_escape(bytes, ch_end + 1, false, &mut st_no_term_before)
                }
                Some(b) if (0x20..=0x2F).contains(&b) => {
                    let mut p = ch_end + 1;
                    while bytes.get(p).is_some_and(|&c| (0x20..=0x2F).contains(&c)) {
                        p += 1;
                    }
                    if bytes.get(p).is_some_and(|&c| (0x30..=0x7E).contains(&c)) {
                        p += 1;
                    }
                    p
                }
                _ => ch_end,
            };
            emit(CleanUnit::StrippedControlOrEscape {
                start: pos,
                end: esc_end,
            });
            pos = esc_end;
            continue;
        }

        if ch == '\u{009B}' {
            let esc_end = scan_csi_tail(bytes, ch_end);
            emit(CleanUnit::StrippedControlOrEscape {
                start: pos,
                end: esc_end,
            });
            pos = esc_end;
            continue;
        }
        if ch == '\u{009D}' {
            let esc_end = scan_delimited_escape(bytes, ch_end, true, &mut osc_no_term_before);
            emit(CleanUnit::StrippedControlOrEscape {
                start: pos,
                end: esc_end,
            });
            pos = esc_end;
            continue;
        }
        if matches!(ch, '\u{0090}' | '\u{0098}' | '\u{009E}' | '\u{009F}') {
            let esc_end = scan_delimited_escape(bytes, ch_end, false, &mut st_no_term_before);
            emit(CleanUnit::StrippedControlOrEscape {
                start: pos,
                end: esc_end,
            });
            pos = esc_end;
            continue;
        }

        if ch == '\r' {
            let end = if bytes.get(ch_end) == Some(&b'\n') {
                ch_end + 1
            } else {
                ch_end
            };
            emit(CleanUnit::LineSep { start: pos, end });
            pos = end;
            continue;
        }

        if is_unicode_line_separator(ch) {
            emit(CleanUnit::LineSep {
                start: pos,
                end: ch_end,
            });
            pos = ch_end;
            continue;
        }

        if is_unsafe_invisible_format(ch) {
            emit(CleanUnit::StrippedInvisible {
                start: pos,
                end: ch_end,
            });
            pos = ch_end;
            continue;
        }

        if ch.is_control() && !matches!(ch, '\n' | '\t') {
            emit(CleanUnit::StrippedControlOrEscape {
                start: pos,
                end: ch_end,
            });
            pos = ch_end;
            continue;
        }

        emit(CleanUnit::Keep {
            ch,
            start: pos,
            end: ch_end,
        });
        pos = ch_end;
    }
}

/// Strips ANSI CSI/OSC/DCS/APC/PM/SOS escape sequences (both 7-bit `ESC` and 8-bit C1 forms)
/// and all [`is_unsafe_invisible_or_control`] characters in strict linear time `O(n)`.
///
/// Line breaks (`\r\n`, bare `\r`, `\u{0085}`, `\u{2028}`, `\u{2029}`) are normalized to `\n` when
/// `single_line == false`, or replaced alongside `\n` and `\t` with ASCII space `' '` when
/// `single_line == true`.
#[must_use]
pub fn strip_terminal_escapes_and_invisibles(input: &str, single_line: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for_each_clean_unit(input, |unit| match unit {
        CleanUnit::Keep { ch, .. } => {
            if single_line && matches!(ch, '\n' | '\t') {
                out.push(' ');
            } else {
                out.push(ch);
            }
        }
        CleanUnit::LineSep { .. } => {
            out.push(if single_line { ' ' } else { '\n' });
        }
        CleanUnit::StrippedControlOrEscape { .. } | CleanUnit::StrippedInvisible { .. } => {}
    });
    out
}

fn is_crlf_unit(raw_bytes: &[u8], start: usize, end: usize) -> bool {
    end.saturating_sub(start) == 2
        && raw_bytes.get(start) == Some(&b'\r')
        && raw_bytes.get(start + 1) == Some(&b'\n')
}

fn build_pre_cleaned_view(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for_each_clean_unit(raw, |unit| match unit {
        CleanUnit::Keep { ch, .. } => out.push(ch),
        CleanUnit::LineSep { .. } => out.push('\n'),
        CleanUnit::StrippedControlOrEscape { .. } | CleanUnit::StrippedInvisible { .. } => {}
    });
    out
}

fn build_boundary_normalized(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for_each_clean_unit(raw, |unit| match unit {
        CleanUnit::Keep { ch, .. } => out.push(ch),
        CleanUnit::LineSep { .. } => out.push('\n'),
        CleanUnit::StrippedControlOrEscape { .. } => out.push(' '),
        CleanUnit::StrippedInvisible { .. } => {}
    });
    out
}

fn build_raw_to_lf_offsets(raw: &str) -> Vec<usize> {
    let raw_bytes = raw.as_bytes();
    let mut map = vec![0usize; raw.len() + 1];
    let mut lf_pos = 0usize;
    for_each_clean_unit(raw, |unit| {
        let (start, end, emitted) = match unit {
            CleanUnit::Keep { ch, start, end } => (start, end, ch.len_utf8()),
            CleanUnit::LineSep { start, end } => {
                (start, end, usize::from(is_crlf_unit(raw_bytes, start, end)))
            }
            CleanUnit::StrippedControlOrEscape { start, end }
            | CleanUnit::StrippedInvisible { start, end } => (start, end, 0),
        };
        if let Some(slice) = map.get_mut(start..end) {
            slice.fill(lf_pos);
        }
        lf_pos += emitted;
        if let Some(end_slot) = map.get_mut(end) {
            *end_slot = lf_pos;
        }
    });
    map
}

fn build_nl_to_lf_offsets(raw: &str, nl_len: usize) -> Vec<usize> {
    let raw_bytes = raw.as_bytes();
    let mut map = vec![0usize; nl_len + 1];
    let mut nl_pos = 0usize;
    let mut lf_pos = 0usize;
    for_each_clean_unit(raw, |unit| {
        let (nl_emitted, lf_emitted) = match unit {
            CleanUnit::Keep { ch, .. } => {
                let len = ch.len_utf8();
                (len, len)
            }
            CleanUnit::LineSep { start, end } => {
                (1, usize::from(is_crlf_unit(raw_bytes, start, end)))
            }
            CleanUnit::StrippedControlOrEscape { .. } | CleanUnit::StrippedInvisible { .. } => {
                (0, 0)
            }
        };
        let nl_end = nl_pos + nl_emitted;
        if let Some(slice) = map.get_mut(nl_pos..nl_end) {
            slice.fill(lf_pos);
        }
        nl_pos = nl_end;
        lf_pos += lf_emitted;
        if let Some(end_slot) = map.get_mut(nl_pos) {
            *end_slot = lf_pos;
        }
    });
    map
}

fn build_boundary_to_lf_offsets(raw: &str, boundary_len: usize) -> Vec<usize> {
    let raw_bytes = raw.as_bytes();
    let mut map = vec![0usize; boundary_len + 1];
    let mut boundary_pos = 0usize;
    let mut lf_pos = 0usize;
    for_each_clean_unit(raw, |unit| {
        let (boundary_emitted, lf_emitted) = match unit {
            CleanUnit::Keep { ch, .. } => {
                let len = ch.len_utf8();
                (len, len)
            }
            CleanUnit::LineSep { start, end } => {
                (1, usize::from(is_crlf_unit(raw_bytes, start, end)))
            }
            CleanUnit::StrippedControlOrEscape { .. } => (1, 0),
            CleanUnit::StrippedInvisible { .. } => (0, 0),
        };
        let boundary_end = boundary_pos + boundary_emitted;
        if let Some(slice) = map.get_mut(boundary_pos..boundary_end) {
            slice.fill(lf_pos);
        }
        boundary_pos = boundary_end;
        lf_pos += lf_emitted;
        if let Some(end_slot) = map.get_mut(boundary_pos) {
            *end_slot = lf_pos;
        }
    });
    map
}

fn merge_intervals(
    mut intervals: Vec<(usize, usize, u8, String)>,
) -> Vec<(usize, usize, u8, String)> {
    intervals.sort_by_key(|entry| (entry.0, Reverse(entry.1), entry.2));
    let mut merged: Vec<(usize, usize, u8, String)> = Vec::with_capacity(intervals.len());
    for (start, end, priority, kind) in intervals {
        if let Some(last) = merged.last_mut()
            && start < last.1
        {
            last.1 = last.1.max(end);
            if priority < last.2 {
                last.2 = priority;
                last.3 = kind;
            }
        } else {
            merged.push((start, end, priority, kind));
        }
    }
    merged
}

fn build_raw_to_pre_offsets(raw: &str) -> Vec<usize> {
    let mut map = vec![0usize; raw.len() + 1];
    let mut pre_pos = 0usize;
    for_each_clean_unit(raw, |unit| {
        let (start, end, emitted) = match unit {
            CleanUnit::Keep { ch, start, end } => (start, end, ch.len_utf8()),
            CleanUnit::LineSep { start, end } => (start, end, 1),
            CleanUnit::StrippedControlOrEscape { start, end }
            | CleanUnit::StrippedInvisible { start, end } => (start, end, 0),
        };
        if let Some(slice) = map.get_mut(start..end) {
            slice.fill(pre_pos);
        }
        pre_pos += emitted;
        if let Some(end_slot) = map.get_mut(end) {
            *end_slot = pre_pos;
        }
    });
    map
}

fn build_boundary_to_pre_offsets(raw: &str, boundary_len: usize) -> Vec<usize> {
    let mut map = vec![0usize; boundary_len + 1];
    let mut boundary_pos = 0usize;
    let mut pre_pos = 0usize;
    for_each_clean_unit(raw, |unit| {
        let (boundary_emitted, pre_emitted) = match unit {
            CleanUnit::Keep { ch, .. } => {
                let len = ch.len_utf8();
                (len, len)
            }
            CleanUnit::LineSep { .. } => (1, 1),
            CleanUnit::StrippedControlOrEscape { .. } => (1, 0),
            CleanUnit::StrippedInvisible { .. } => (0, 0),
        };
        let boundary_end = boundary_pos + boundary_emitted;
        if let Some(slice) = map.get_mut(boundary_pos..boundary_end) {
            slice.fill(pre_pos);
        }
        boundary_pos = boundary_end;
        pre_pos += pre_emitted;
        if let Some(end_slot) = map.get_mut(boundary_pos) {
            *end_slot = pre_pos;
        }
    });
    map
}

/// What a collapsed view leaves out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Collapse {
    /// Every control and invisible character, but for a `\n` that ends a harmless assignment.
    Controls,
    /// The same, but `\n` stays as the boundary between document lines.
    ControlsButLineFeed,
    /// `Controls`, and the `\` that continues a shell line, so that the two halves meet.
    ContinuedLines,
}

/// Whether the `\` at `at` continues its line: it ends an odd run of them, right before `\n`.
fn continues_line(pre: &str, at: usize) -> bool {
    let bytes = pre.as_bytes();
    bytes.get(at + 1) == Some(&b'\n')
        && bytes
            .get(..=at)
            .is_some_and(|head| head.iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1)
}

/// The characters of `pre` that `collapse` keeps, each with its byte offset.
fn collapsed_chars(pre: &str, collapse: Collapse) -> impl Iterator<Item = (usize, char)> {
    pre.char_indices().filter(move |&(at, ch)| match ch {
        '\n' => collapse == Collapse::ControlsButLineFeed || ends_in_harmless_assignment(pre, at),
        '\\' if collapse == Collapse::ContinuedLines => !continues_line(pre, at),
        _ => !is_unsafe_invisible_or_control(ch),
    })
}

fn build_collapsed_view(pre: &str, collapse: Collapse) -> Cow<'_, str> {
    let kept: usize = collapsed_chars(pre, collapse)
        .map(|(_, ch)| ch.len_utf8())
        .sum();
    if kept == pre.len() {
        Cow::Borrowed(pre)
    } else {
        Cow::Owned(collapsed_chars(pre, collapse).map(|(_, ch)| ch).collect())
    }
}

fn build_collapsed_to_pre_maps(
    pre_cleaned: &str,
    collapsed_len: usize,
    collapse: Collapse,
) -> (Vec<usize>, Vec<usize>) {
    let mut to_pre_start = Vec::with_capacity(collapsed_len);
    let mut to_pre_end = Vec::with_capacity(collapsed_len);
    for (pre_start, ch) in collapsed_chars(pre_cleaned, collapse) {
        let ch_len = ch.len_utf8();
        let pre_end = pre_start + ch_len;
        for _ in 0..ch_len {
            to_pre_start.push(pre_start);
            to_pre_end.push(pre_end);
        }
    }
    (to_pre_start, to_pre_end)
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let end = input.floor_char_boundary(max_bytes);
    input.get(..end).unwrap_or_default()
}

fn push_clean_slice(out: &mut String, slice: &str, single_line: bool) {
    if single_line {
        for ch in slice.chars() {
            if matches!(ch, '\n' | '\r' | '\t') {
                out.push(' ');
            } else if !is_unsafe_invisible_or_control(ch) {
                out.push(ch);
            }
        }
    } else {
        out.push_str(slice);
    }
}

fn finalize_clean_text(
    pre_cleaned: &str,
    max_bytes: usize,
    single_line: bool,
    has_collapsed_controls: bool,
) -> String {
    if !single_line || !has_collapsed_controls {
        return truncate_utf8(pre_cleaned, max_bytes).to_owned();
    }
    let mut out = String::with_capacity(pre_cleaned.len());
    push_clean_slice(&mut out, pre_cleaned, true);
    truncate_utf8(&out, max_bytes).to_owned()
}

fn push_direct_findings(
    pre_cleaned: &str,
    findings: Vec<RedactionFinding>,
    priority: u8,
    intervals: &mut Vec<(usize, usize, u8, String)>,
) {
    let max_pre = pre_cleaned.len();
    for finding in findings {
        if finding.byte_range.is_empty() {
            continue;
        }
        let start = pre_cleaned.floor_char_boundary(finding.byte_range.start.min(max_pre));
        let end = pre_cleaned.ceil_char_boundary(finding.byte_range.end.min(max_pre));
        if start < end {
            intervals.push((start, end, priority, finding.kind));
        }
    }
}

fn map_collapsed_findings(
    pre_cleaned: &str,
    collapsed_len: usize,
    collapse: Collapse,
    findings: Vec<RedactionFinding>,
    mut on_span: impl FnMut(usize, usize, String),
) {
    if findings.is_empty() {
        return;
    }
    let max_pre = pre_cleaned.len();
    let (collapsed_to_pre_start, collapsed_to_pre_end) =
        build_collapsed_to_pre_maps(pre_cleaned, collapsed_len, collapse);
    for finding in findings {
        if finding.byte_range.is_empty() {
            continue;
        }
        let Some(last_byte) = finding.byte_range.end.checked_sub(1) else {
            continue;
        };
        let Some(&pre_start) = collapsed_to_pre_start.get(finding.byte_range.start) else {
            continue;
        };
        let Some(&pre_end) = collapsed_to_pre_end.get(last_byte) else {
            continue;
        };
        let start = pre_start.min(max_pre);
        let end = pre_end.min(max_pre);
        if start < end {
            on_span(start, end, finding.kind);
        }
    }
}

fn push_collapsed_findings(
    pre_cleaned: &str,
    collapsed_len: usize,
    collapse: Collapse,
    findings: Vec<RedactionFinding>,
    priority: u8,
    intervals: &mut Vec<(usize, usize, u8, String)>,
) {
    if findings.is_empty() {
        return;
    }
    if collapsed_len == pre_cleaned.len() {
        push_direct_findings(pre_cleaned, findings, priority, intervals);
        return;
    }
    map_collapsed_findings(
        pre_cleaned,
        collapsed_len,
        collapse,
        findings,
        |start, end, kind| intervals.push((start, end, priority, kind)),
    );
}

fn push_mapped_findings(
    source: &str,
    pre_cleaned: &str,
    source_to_pre: &[usize],
    findings: Vec<RedactionFinding>,
    priority: u8,
    intervals: &mut Vec<(usize, usize, u8, String)>,
) {
    let max_pre = pre_cleaned.len();
    for finding in findings {
        if finding.byte_range.is_empty() {
            continue;
        }
        let src_start = source.floor_char_boundary(finding.byte_range.start.min(source.len()));
        let src_end = source.ceil_char_boundary(finding.byte_range.end.min(source.len()));
        let start = pre_cleaned.floor_char_boundary(
            source_to_pre
                .get(src_start)
                .copied()
                .unwrap_or(0)
                .min(max_pre),
        );
        let end = pre_cleaned.ceil_char_boundary(
            source_to_pre
                .get(src_end)
                .copied()
                .unwrap_or(max_pre)
                .min(max_pre),
        );
        if start < end {
            intervals.push((start, end, priority, finding.kind));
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
    fn only_known_harmless_assignments_keep_their_value() -> Result<(), Box<dyn std::error::Error>>
    {
        let redactor = Redactor::new()?;
        for shown in [
            "tokenizer.pad_token = tokenizer.eos_token",
            "llm --pad-token='<|endoftext|>'",
            "generate --max_token=4096",
            "docker run -e MYSQL_ALLOW_EMPTY_PASSWORD=true mysql",
            "export MYSQL_ALLOW_EMPTY_PASSWORD=true\ndocker compose up",
            "cd app\nmax_token=4096 run",
        ] {
            assert_eq!(redactor.redact(shown), shown);
            assert_eq!(redactor.redact_and_sanitize(shown, false, 1024), shown);
        }
        for hidden in [
            "pad_token=fakefakefake",
            "pad_token=<fakefakefake>",
            "max_token=fake1234",
            "SMS_MAX_TOKEN=482913",
            "PASSWORD=true",
            "MONGO_PASSWORD=false",
            "ALLOW_EMPTY_PASSWORD=fakefakefake",
        ] {
            assert!(
                redactor.redact(hidden).contains("[REDACTED:env_secret:"),
                "shown: {hidden}"
            );
        }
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

    #[test]
    fn redact_and_sanitize_defeats_ansi_bidi_and_invisible_evasion_linearly()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let aws_left = ["AK", "IA0123"].concat();
        let aws_right = "456789ABCDEF";
        let full_aws = format!("{aws_left}{aws_right}");
        let expected_tag = format!("[REDACTED:aws_key:{}]", sha256_prefix4(full_aws.as_bytes()));

        // Split secrets across ZWSP, soft hyphen, 7-bit CSI, 8-bit CSI, OSC, and BiDi overrides.
        for payload in [
            format!("key={aws_left}\u{200B}{aws_right}"),
            format!("key={aws_left}\u{00AD}{aws_right}"),
            format!("key={aws_left}\x1b[31m{aws_right}\x1b[0m"),
            format!("key={aws_left}\u{009B}31m{aws_right}\u{009B}0m"),
            format!("key={aws_left}\x1b]0;title\x07{aws_right}"),
            format!("key={aws_left}\u{202E}{aws_right}"),
            format!("key={aws_left}\0{aws_right}"),
            format!("key={aws_left}\u{3164}{aws_right}"),
            format!("key={aws_left}\u{2800}{aws_right}"),
        ] {
            let out = redactor.redact_and_sanitize(&payload, true, 1024);
            assert_eq!(out, format!("key={expected_tag}"), "input: {payload:?}");
            assert!(!out.contains(&aws_left));
            assert!(!out.contains(aws_right));
            assert!(!out.chars().any(is_unsafe_invisible_or_control));
        }

        // Single-field `redact_and_sanitize` collapses ALL controls including literal `\n` and
        // `\t`, so cross-`\n` split secrets are always redacted.
        let lf_secret = format!("{aws_left}\n{aws_right}");
        let lf_expected = format!(
            "key=[REDACTED:aws_key:{}]",
            sha256_prefix4(lf_secret.as_bytes())
        );
        // CR and U+2028 are normalized to `\n` first, so they redact to the same marker.
        for separator in ["\n", "\r", "\u{2028}"] {
            for single_line in [true, false] {
                let input = format!("key={aws_left}{separator}{aws_right}");
                let out = redactor.redact_and_sanitize(&input, single_line, 1024);
                assert_eq!(out, lf_expected, "{input:?} single_line={single_line}");
                assert!(!out.contains(&aws_left));
                assert!(!out.contains(aws_right));
            }
        }

        // A shell joins a line ending in `\` to the next one, so a secret cut there is one secret.
        for (head, tail) in [("echo ", ""), ("API_KEY=", " done")] {
            for line_end in ["\n", "\r\n"] {
                let input = format!("{head}{aws_left}\\{line_end}{aws_right}{tail}");
                let out = redactor.redact_and_sanitize(&input, false, 1024);
                assert!(out.starts_with(&format!("{head}[REDACTED:")), "{out:?}");
                assert!(out.ends_with(&format!("]{tail}")), "{out:?}");
                assert!(!out.contains(&aws_left) && !out.contains(aws_right));
            }
        }

        // Line normalization (including NEL U+0085) and C1/BiDi stripping on clean text.
        let dirty = "a\x1b[31mb\u{009B}1mc\u{202E}d\r\ne\u{2028}f\u{2029}g\u{0085}h\u{200B}i";
        assert_eq!(
            strip_terminal_escapes_and_invisibles(dirty, false),
            "abcd\ne\nf\ng\nhi"
        );
        assert_eq!(
            strip_terminal_escapes_and_invisibles(dirty, true),
            "abcd e f g hi"
        );

        // `redact_and_sanitize_preserving_lf` collapses intra-line `\t`, escapes, BiDi,
        // invisibles, and synthetic line separators (`U+2028`, `U+0085`) while keeping exact
        // literal `\n` counts across both unredacted and redacted spans.
        let tab_split = format!("{aws_left}\t{aws_right}");
        let tab_out = redactor.redact_and_sanitize_preserving_lf(&tab_split);
        assert_eq!(
            tab_out.as_ref(),
            format!(
                "[REDACTED:aws_key:{}]",
                sha256_prefix4(tab_split.as_bytes())
            )
        );
        assert!(!tab_out.contains(&aws_left));
        assert!(!tab_out.contains(aws_right));
        assert_eq!(tab_out.bytes().filter(|&b| b == b'\n').count(), 0);

        for intra_payload in [
            format!("{aws_left}\x1b[31m{aws_right}\x1b[0m"),
            format!("{aws_left}\u{009B}31m{aws_right}\u{009B}0m"),
            format!("{aws_left}\x1b]0;title\x07{aws_right}"),
            format!("{aws_left}\u{202E}{aws_right}"),
            format!("{aws_left}\u{200B}{aws_right}"),
            format!("{aws_left}\u{2028}{aws_right}"),
            format!("{aws_left}\u{0085}{aws_right}"),
        ] {
            let out = redactor.redact_and_sanitize_preserving_lf(&intra_payload);
            assert_eq!(out.as_ref(), expected_tag, "input: {intra_payload:?}");
            assert_eq!(out.bytes().filter(|&b| b == b'\n').count(), 0);
        }

        // Multiline PEM blocks across `\n`, `\r\n`, bare `\r`, `U+2028`, and `U+0085` redact
        // cleanly while preserving exact literal `\n` counts.
        let pem_hdr = ["-----BEGIN EC PRIVATE ", "KEY-----"].concat();
        let pem_ftr = ["-----END EC PRIVATE ", "KEY-----"].concat();
        let pem_l1 = "MIIEmultilinepemline1base6401234==";
        let pem_l2 = "MIIEmultilinepemline2base6498765==";
        let pem_block = format!("{pem_hdr}\n{pem_l1}\n{pem_l2}\n{pem_ftr}");
        let pem_doc = format!("line1\n{pem_block}\nline6\n");
        let pem_out = redactor.redact_and_sanitize_preserving_lf(&pem_doc);
        assert_eq!(
            pem_out.as_ref(),
            format!(
                "line1\n[REDACTED:pem_private_key:{}]\n\n\n\nline6\n",
                sha256_prefix4(pem_block.as_bytes())
            )
        );
        assert_eq!(
            pem_out.bytes().filter(|&b| b == b'\n').count(),
            pem_doc.bytes().filter(|&b| b == b'\n').count()
        );
        assert_eq!(
            redactor
                .redact_and_sanitize_preserving_lf(&pem_out)
                .as_ref(),
            pem_out.as_ref()
        );

        let synthetic_pem =
            format!("line1\n{pem_hdr}\r{pem_l1}\u{2028}{pem_l2}\u{0085}\nnormal prose\n");
        let synthetic_out = redactor.redact_and_sanitize_preserving_lf(&synthetic_pem);
        assert_eq!(
            synthetic_out.as_ref(),
            format!(
                "line1\n[REDACTED:pem_private_key:{}]\nnormal prose\n",
                sha256_prefix4(format!("{pem_hdr}{pem_l1}{pem_l2}").as_bytes())
            )
        );
        assert_eq!(
            synthetic_out.bytes().filter(|&b| b == b'\n').count(),
            synthetic_pem.bytes().filter(|&b| b == b'\n').count()
        );
        assert_eq!(
            redactor
                .redact_and_sanitize_preserving_lf(&synthetic_out)
                .as_ref(),
            synthetic_out.as_ref()
        );

        // Adversarial unterminated OSC flood completes in linear time O(n).
        let osc_flood = "\x1b]".repeat(50_000);
        assert!(strip_terminal_escapes_and_invisibles(&osc_flood, true).is_empty());

        Ok(())
    }

    #[test]
    fn redact_and_sanitize_preserving_lf_preserves_markdown_and_is_idempotent()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let expected_temp_tag = format!("[REDACTED:env_secret:{}]", sha256_prefix4(b"temp1234"));

        let list_md = "- Rotate API_KEY=temp1234\n- Enable MFA? | Yes / No | Yes";
        let list_out = redactor.redact_and_sanitize_preserving_lf(list_md);
        assert_eq!(
            list_out.as_ref(),
            format!("- Rotate API_KEY={expected_temp_tag}\n- Enable MFA? | Yes / No | Yes")
        );

        let blocks_md = "API_KEY=temp1234\n| Q2 | A | B |\n## Done\n```\ncode\n```";
        let blocks_out = redactor.redact_and_sanitize_preserving_lf(blocks_md);
        assert_eq!(
            blocks_out.as_ref(),
            format!("API_KEY={expected_temp_tag}\n| Q2 | A | B |\n## Done\n```\ncode\n```")
        );

        let idem_md = "- Rotate API_KEY=temp1234\n- Next? | A | B";
        let first = redactor.redact_and_sanitize_preserving_lf(idem_md);
        assert_eq!(
            first.as_ref(),
            format!("- Rotate API_KEY={expected_temp_tag}\n- Next? | A | B")
        );
        let second = redactor.redact_and_sanitize_preserving_lf(&first);
        assert_eq!(second.as_ref(), first.as_ref());

        // Literal `\n` stays a document line boundary so short values never glue onto following
        // Markdown tables, headings, lists, or code fences.
        let short_md = "API_KEY=abc\n| Q2 | A | B |\nTOKEN=x\n### Heading\nPASSWORD=no\n```";
        assert_eq!(
            redactor
                .redact_and_sanitize_preserving_lf(short_md)
                .as_ref(),
            short_md
        );

        // Intra-line spoofed markers glued to real secrets still redact cleanly and idempotently.
        for (input, expected, forbidden) in [
            (
                "API_KEY=[REDACTED:a:0000]Secret99",
                format!(
                    "API_KEY=[REDACTED:env_secret:{}]",
                    sha256_prefix4(b"[REDACTED:a:0000]Secret99")
                ),
                "Secret99",
            ),
            (
                "postgres://admin:super\t[REDACTED:a:0000]Secret99@db.local/app",
                format!(
                    "postgres://admin:[REDACTED:db_password:{}]@db.local/app",
                    sha256_prefix4(b"super\t[REDACTED:a:0000]Secret99")
                ),
                "Secret99",
            ),
        ] {
            let out = redactor.redact_and_sanitize_preserving_lf(input);
            assert_eq!(out.as_ref(), expected, "input: {input:?}");
            assert!(!out.contains(forbidden), "leaked {forbidden} in {out:?}");
            assert_eq!(
                redactor.redact_and_sanitize_preserving_lf(&out).as_ref(),
                out.as_ref(),
                "not idempotent for {input:?}"
            );
        }

        // Pass-1 idempotency: valid markers stay intact across multiline Markdown documents.
        for unchanged in [
            "API_KEY=[REDACTED:env_secret:1234]\n- Next? | A | B",
            "API_KEY=dev\n[REDACTED:env_secret:abcd]",
            "Authorization: Bearer 1234567\n[REDACTED:aws_key:abcd]",
            "API_KEY=\"[REDACTED:env_secret:abcd]\n\t \"",
        ] {
            assert_eq!(
                redactor
                    .redact_and_sanitize_preserving_lf(unchanged)
                    .as_ref(),
                unchanged,
                "standalone marker must stay intact on pass 1: {unchanged:?}"
            );
        }

        Ok(())
    }
}
