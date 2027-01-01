use gpui::Hsla;
use serde::{Deserialize, Serialize};
use termoth_protocol::{CodingAgent, is_shell_or_wrapper};
use termoth_vt::RgbColor;

use crate::layout::{MAX_WORKSPACE_NAME_CHARS, is_disallowed_label_char, sanitize_label_text};
use crate::theme::rgb_to_hsla;

/// Maximum UTF-8 byte prefix scanned per input string when detecting a session badge.
pub const MAX_BADGE_SCAN_BYTES: usize = 512;

/// Maximum UTF-8 byte prefix inspected from an OSC title or CWD before path extraction.
const MAX_TITLE_INPUT_BYTES: usize = 4096;

/// Automatic tool and agent session identity rendered as a circular sidebar badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionBadgeKind {
    Claude,
    Antigravity,
    Codex,
    Mthop,
    Rust,
    Node,
    Python,
    Docker,
    Git,
    Editor,
    Ssh,
    #[default]
    Shell,
}

/// Resolved GPUI [`Hsla`] color bundle for rendering a [`SessionBadgeKind`] circle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionBadgeColors {
    pub accent: Hsla,
    pub circle_bg: Hsla,
    pub fg: Hsla,
}

const fn rgb(hex: u32) -> RgbColor {
    RgbColor {
        r: ((hex >> 16) & 0xff) as u8,
        g: ((hex >> 8) & 0xff) as u8,
        b: (hex & 0xff) as u8,
    }
}

impl SessionBadgeKind {
    /// All 12 supported session badge kinds in priority order.
    pub const ALL: [Self; 12] = [
        Self::Claude,
        Self::Antigravity,
        Self::Codex,
        Self::Mthop,
        Self::Rust,
        Self::Node,
        Self::Python,
        Self::Docker,
        Self::Git,
        Self::Editor,
        Self::Ssh,
        Self::Shell,
    ];

    /// Human-readable display label for tooltips and accessibility.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Antigravity => "Antigravity",
            Self::Codex => "Codex",
            Self::Mthop => "mthop",
            Self::Rust => "Rust",
            Self::Node => "Node",
            Self::Python => "Python",
            Self::Docker => "Docker",
            Self::Git => "Git",
            Self::Editor => "Editor",
            Self::Ssh => "SSH",
            Self::Shell => "Shell",
        }
    }

    /// Crisp single glyph or Nerd Font symbol rendered cleanly with Termoth's bundled
    /// `Symbols Nerd Font Mono` and `JetBrains Mono` faces.
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Claude => "✳",
            Self::Antigravity => "A",
            Self::Codex => "◈",
            Self::Mthop => "◉",
            Self::Rust => "\u{e7a8}",
            Self::Node => "\u{e718}",
            Self::Python => "\u{e73c}",
            Self::Docker => "\u{f308}",
            Self::Git => "\u{e725}",
            Self::Editor => "\u{e62b}",
            Self::Ssh => "\u{f489}",
            Self::Shell => ">_",
        }
    }

    /// Accent color representing this tool or agent identity.
    #[must_use]
    pub const fn accent_rgb(self) -> RgbColor {
        match self {
            Self::Claude => rgb(0xd97757),
            Self::Antigravity => rgb(0xf2f5ef),
            Self::Codex => rgb(0x8fcf7d),
            Self::Mthop => rgb(0x8fcf7d),
            Self::Rust => rgb(0xd98a5f),
            Self::Node => rgb(0x73af62),
            Self::Python => rgb(0xd9b36a),
            Self::Docker => rgb(0x6c93c9),
            Self::Git => rgb(0xe0736b),
            Self::Editor => rgb(0x5ba8a0),
            Self::Ssh => rgb(0xa67ec9),
            Self::Shell => rgb(0x8b918a),
        }
    }

    /// Circular badge background fill harmonized with Termoth's dark surfaces.
    #[must_use]
    pub const fn circle_bg_rgb(self) -> RgbColor {
        match self {
            Self::Claude => rgb(0xd97757),
            Self::Antigravity => rgb(0xf2f5ef),
            Self::Codex => rgb(0x2c4a34),
            Self::Mthop => rgb(0x243822),
            Self::Rust => rgb(0x33251e),
            Self::Node => rgb(0x213020),
            Self::Python => rgb(0x242c38),
            Self::Docker => rgb(0x1e2a3a),
            Self::Git => rgb(0x332120),
            Self::Editor => rgb(0x1d302e),
            Self::Ssh => rgb(0x2c2336),
            Self::Shell => rgb(0x26282a),
        }
    }

    /// High-contrast foreground color for the centered badge glyph.
    #[must_use]
    pub const fn fg_rgb(self) -> RgbColor {
        match self {
            Self::Claude => rgb(0xf2f5ef),
            Self::Antigravity => rgb(0x121315),
            Self::Codex => rgb(0x8fcf7d),
            Self::Mthop => rgb(0x8fcf7d),
            Self::Rust => rgb(0xe59b72),
            Self::Node => rgb(0x8fcf7d),
            Self::Python => rgb(0xd9b36a),
            Self::Docker => rgb(0x82aae0),
            Self::Git => rgb(0xe0736b),
            Self::Editor => rgb(0x74c2ba),
            Self::Ssh => rgb(0xbda0db),
            Self::Shell => rgb(0xc9cec5),
        }
    }

    /// Converts this badge's RGB palette into native GPUI [`Hsla`] colors.
    #[must_use]
    pub fn colors(self) -> SessionBadgeColors {
        SessionBadgeColors {
            accent: rgb_to_hsla(self.accent_rgb()),
            circle_bg: rgb_to_hsla(self.circle_bg_rgb()),
            fg: rgb_to_hsla(self.fg_rgb()),
        }
    }
}

/// Detects the active tool or agent [`SessionBadgeKind`] in bounded linear time.
///
/// The process name decides: an agent found as a process wins outright, and a shell in the
/// foreground is a shell whatever its title says, and a known tool keeps its own badge. The OSC
/// title is a weak hint for the rest (`ssh`, a runtime hosting an agent, an unknown program, or a
/// pane not sampled yet): its words match whole, and
/// environment assignments (`KEY=VALUE`), hidden dotfiles and file path arguments never match.
///
/// Each input is truncated to [`MAX_BADGE_SCAN_BYTES`] on a UTF-8 word boundary.
#[must_use]
pub fn detect_session_badge(
    osc_title: Option<&str>,
    process_name: Option<&str>,
) -> SessionBadgeKind {
    // Bound inputs before trim() and prompt detection so pathological whitespace/strings stay O(1).
    let title = osc_title
        .map(|s| bounded_prefix(s, MAX_BADGE_SCAN_BYTES).trim())
        .filter(|title| !title.is_empty() && extract_user_host_path(title).is_none());
    let process = process_name
        .map(|s| bounded_prefix(s, MAX_BADGE_SCAN_BYTES).trim())
        .filter(|s| !s.is_empty())
        .map(|s| path_basename(s).unwrap_or(s).trim_start_matches('-'));

    if let Some((_, kind)) = process.and_then(match_agent_token) {
        return kind;
    }
    if process.is_some_and(is_shell_or_wrapper) {
        return SessionBadgeKind::Shell;
    }

    // A runtime or `ssh` does not say what runs in it, so only there may a title name an agent.
    // Any other known tool wins: the title may be left from an agent that has exited.
    let tool = process.and_then(match_dev_process);
    if let Some(kind) = tool
        && !matches!(
            kind,
            SessionBadgeKind::Node | SessionBadgeKind::Python | SessionBadgeKind::Ssh
        )
    {
        return kind;
    }

    title
        .and_then(detect_agent_in_osc_title)
        .or(tool)
        .or_else(|| title.and_then(detect_dev_in_osc_title))
        .unwrap_or(SessionBadgeKind::Shell)
}

/// Computes a clean, readable, sanitized session display title capped to
/// [`MAX_WORKSPACE_NAME_CHARS`] with all C0/C1 controls, Bidi overrides/isolates/marks,
/// zero-width characters, and line/paragraph separators stripped:
/// 1. Non-empty sanitized `custom_title`
/// 2. Non-empty sanitized `osc_title` (collapsing raw `user@host:path` shell prompts to
///    their trailing directory basename or `"~"`, while leaving URLs untouched)
/// 3. Clean basename extracted from `cwd` (supporting Unix `/` and Windows `\`)
/// 4. Sanitized `fallback`
#[must_use]
pub fn smart_session_title(
    custom_title: Option<&str>,
    osc_title: Option<&str>,
    cwd: Option<&str>,
    fallback: &str,
) -> String {
    if let Some(custom) =
        custom_title.and_then(|raw| sanitize_label_text(raw, MAX_WORKSPACE_NAME_CHARS))
    {
        return custom;
    }

    if let Some(osc_raw) = osc_title {
        let cleaned_osc = strip_disallowed_bounded(osc_raw, MAX_TITLE_INPUT_BYTES);
        let osc = cleaned_osc.trim();
        if !osc.is_empty() {
            if let Some(raw_path) = extract_user_host_path(osc)
                && let Some(base) = path_basename(raw_path)
                && let Some(clean_base) = sanitize_label_text(base, MAX_WORKSPACE_NAME_CHARS)
            {
                return clean_base;
            }
            if let Some(clean_osc) = sanitize_label_text(osc, MAX_WORKSPACE_NAME_CHARS) {
                return clean_osc;
            }
        }
    }

    if let Some(cwd_raw) = cwd {
        let cleaned_cwd = strip_disallowed_bounded(cwd_raw, MAX_TITLE_INPUT_BYTES);
        let dir = cleaned_cwd.trim();
        if !dir.is_empty()
            && let Some(base) = path_basename(dir)
            && let Some(clean_base) = sanitize_label_text(base, MAX_WORKSPACE_NAME_CHARS)
        {
            return clean_base;
        }
    }

    sanitize_label_text(fallback, MAX_WORKSPACE_NAME_CHARS).unwrap_or_default()
}

fn strip_disallowed_bounded(raw: &str, max_bytes: usize) -> String {
    let slice = bounded_utf8_prefix(raw, max_bytes);
    slice
        .chars()
        .filter(|&ch| !is_disallowed_label_char(ch))
        .collect()
}

fn bounded_utf8_prefix(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input.get(..end).unwrap_or("")
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_')
}

/// Returns a UTF-8 safe prefix of at most `max_bytes`, backing up to the previous
/// delimiter when truncation would otherwise split a word in half (preventing e.g.
/// `"github"` from being truncated into `"git"`).
fn bounded_prefix(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let cut_mid_word = input
        .get(end..)
        .and_then(|tail| tail.chars().next())
        .is_some_and(is_word_char);
    if cut_mid_word {
        while let Some(prefix) = input.get(..end) {
            let Some(prev) = prefix.chars().next_back() else {
                break;
            };
            if !is_word_char(prev) {
                break;
            }
            end = end.saturating_sub(prev.len_utf8());
        }
    }
    input.get(..end).unwrap_or("")
}

fn strip_wrapping_punct(segment: &str) -> &str {
    segment.trim_matches(|ch: char| {
        matches!(
            ch,
            '\'' | '"' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | ':' | ';' | ',' | '!' | '?'
        )
    })
}

fn normalize_exec_token(token: &str) -> &str {
    // Strip login-shell leading '-' and Windows executable suffixes, but never strip leading '.'.
    let trimmed = token.trim_start_matches('-');
    for ext in [".exe", ".cmd", ".bat"] {
        if trimmed.len() > ext.len()
            && let Some(prefix_len) = trimmed.len().checked_sub(ext.len())
            && let Some(tail) = trimmed.get(prefix_len..)
            && tail.eq_ignore_ascii_case(ext)
            && let Some(stem) = trimmed.get(..prefix_len)
        {
            return stem;
        }
    }
    trimmed
}

fn match_agent_exact(token: &str) -> Option<(u8, SessionBadgeKind)> {
    match CodingAgent::from_process_name(token) {
        Some(CodingAgent::Claude) => Some((0, SessionBadgeKind::Claude)),
        Some(CodingAgent::Antigravity) => Some((1, SessionBadgeKind::Antigravity)),
        Some(CodingAgent::Codex) => Some((2, SessionBadgeKind::Codex)),
        None if token.eq_ignore_ascii_case("anthropic") => Some((0, SessionBadgeKind::Claude)),
        None if token.eq_ignore_ascii_case("mthop") => Some((3, SessionBadgeKind::Mthop)),
        None => None,
    }
}

/// Returns `token` as an executable name, or `None` for dotfiles and empty tokens.
fn executable_word(token: &str) -> Option<&str> {
    if token.starts_with('.') {
        return None;
    }
    let normalized = normalize_exec_token(token);
    (!normalized.is_empty() && !normalized.starts_with('.')).then_some(normalized)
}

fn match_agent_token(token: &str) -> Option<(u8, SessionBadgeKind)> {
    executable_word(token).and_then(match_agent_exact)
}

fn is_python_token(token: &str) -> bool {
    if token.eq_ignore_ascii_case("python") {
        return true;
    }
    let Some(prefix) = token.get(..6) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case("python") {
        return false;
    }
    let Some(rest) = token.get(6..) else {
        return false;
    };
    let mut parts = rest.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    if major.is_empty() || !major.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match (parts.next(), parts.next()) {
        (None, None) => true,
        (Some(minor), None) => !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

fn match_dev_exact(token: &str) -> Option<SessionBadgeKind> {
    if token.eq_ignore_ascii_case("cargo")
        || token.eq_ignore_ascii_case("rustc")
        || token.eq_ignore_ascii_case("rustup")
    {
        Some(SessionBadgeKind::Rust)
    } else if token.eq_ignore_ascii_case("node")
        || token.eq_ignore_ascii_case("pnpm")
        || token.eq_ignore_ascii_case("bun")
        || token.eq_ignore_ascii_case("npm")
        || token.eq_ignore_ascii_case("yarn")
        || token.eq_ignore_ascii_case("next")
        || token.eq_ignore_ascii_case("vite")
    {
        Some(SessionBadgeKind::Node)
    } else if is_python_token(token)
        || token.eq_ignore_ascii_case("pytest")
        || token.eq_ignore_ascii_case("uv")
        || token.eq_ignore_ascii_case("ipython")
    {
        Some(SessionBadgeKind::Python)
    } else if token.eq_ignore_ascii_case("docker")
        || token.eq_ignore_ascii_case("kubectl")
        || token.eq_ignore_ascii_case("k9s")
        || token.eq_ignore_ascii_case("podman")
    {
        Some(SessionBadgeKind::Docker)
    } else if token.eq_ignore_ascii_case("lazygit") || token.eq_ignore_ascii_case("git") {
        Some(SessionBadgeKind::Git)
    } else if token.eq_ignore_ascii_case("nvim")
        || token.eq_ignore_ascii_case("vim")
        || token.eq_ignore_ascii_case("hx")
        || token.eq_ignore_ascii_case("helix")
        || token.eq_ignore_ascii_case("emacs")
        || token.eq_ignore_ascii_case("nano")
    {
        Some(SessionBadgeKind::Editor)
    } else if token.eq_ignore_ascii_case("ssh") || token.eq_ignore_ascii_case("mosh") {
        Some(SessionBadgeKind::Ssh)
    } else {
        None
    }
}

/// Process names may be compounds of a tool (`cargo-nextest`, `docker-compose`).
fn match_dev_process(process: &str) -> Option<SessionBadgeKind> {
    let word = executable_word(process)?;
    match_dev_exact(word).or_else(|| {
        if word.contains('.') {
            return None;
        }
        word.split(['-', '_']).find_map(match_dev_exact)
    })
}

fn is_env_assignment(arg: &str) -> bool {
    let Some(eq_idx) = arg.find('=') else {
        return false;
    };
    let Some(name) = arg.get(..eq_idx) else {
        return false;
    };
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn detect_agent_in_osc_title(title: &str) -> Option<SessionBadgeKind> {
    let mut best: Option<(u8, SessionBadgeKind)> = None;
    let mut saw_word = false;
    for raw in title.split_whitespace() {
        let segment = strip_wrapping_punct(raw);
        if segment.is_empty() || segment.starts_with('-') || is_env_assignment(segment) {
            continue;
        }
        if !segment.chars().any(char::is_alphanumeric) {
            continue;
        }
        let candidate_token = if segment.contains('/') || segment.contains('\\') {
            if saw_word {
                continue;
            }
            saw_word = true;
            path_basename(segment).unwrap_or(segment)
        } else {
            saw_word = true;
            segment
        };
        if let Some(candidate) = match_agent_token(candidate_token)
            && best.is_none_or(|current| candidate.0 < current.0)
        {
            best = Some(candidate);
        }
    }
    best.map(|(_, kind)| kind)
}

fn detect_dev_in_osc_title(title: &str) -> Option<SessionBadgeKind> {
    let mut saw_word = false;
    for raw in title.split_whitespace() {
        let segment = strip_wrapping_punct(raw);
        if segment.is_empty() || segment.starts_with('-') || is_env_assignment(segment) {
            continue;
        }
        if !segment.chars().any(char::is_alphanumeric) {
            continue;
        }
        let candidate_token = if segment.contains('/') || segment.contains('\\') {
            if saw_word {
                continue;
            }
            saw_word = true;
            path_basename(segment).unwrap_or(segment)
        } else {
            saw_word = true;
            segment
        };
        if let Some(kind) = executable_word(candidate_token).and_then(match_dev_exact) {
            return Some(kind);
        }
    }
    None
}

/// Recognizes raw shell `user@host:path` OSC titles and returns the trailing path segment.
///
/// Rejects URLs such as `https://user@host:8080/api/v1` and `ssh://git@host:org/repo`.
fn extract_user_host_path(title: &str) -> Option<&str> {
    let at_idx = title.find('@')?;
    let user = title.get(..at_idx)?;
    if user.is_empty()
        || user.chars().any(char::is_whitespace)
        || user.contains("://")
        || user.contains('/')
        || user.contains('\\')
    {
        return None;
    }
    let after_at = title.get(at_idx + 1..)?;
    let colon_rel = after_at.find(':')?;
    let host = after_at.get(..colon_rel)?;
    if host.is_empty()
        || host.chars().any(char::is_whitespace)
        || host.contains('/')
        || host.contains('\\')
    {
        return None;
    }
    let path = after_at.get(colon_rel + 1..)?.trim();
    if path.is_empty() {
        return None;
    }
    if path.contains('/') || path.contains('~') || path.contains('\\') {
        Some(path)
    } else {
        None
    }
}

/// Extracts a clean display basename from Unix (`/`) or Windows (`\`) paths.
fn path_basename(raw_path: &str) -> Option<&str> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.trim_end_matches(['/', '\\']);
    if stripped.is_empty() {
        return if trimmed.starts_with('\\') {
            Some("\\")
        } else {
            Some("/")
        };
    }
    if stripped == "~" {
        return Some("~");
    }
    if stripped.len() == 2
        && stripped.as_bytes().get(1) == Some(&b':')
        && stripped
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
    {
        return Some(trimmed.get(..3).unwrap_or(stripped));
    }
    let base = stripped
        .rsplit(['/', '\\'])
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or(stripped);
    Some(base)
}
