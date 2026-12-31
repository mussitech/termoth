pub mod find_bar;
pub mod footer;
pub mod palette;
pub mod sidebar;
pub mod split_view;
pub mod titlebar;

use std::sync::Arc;

use gpui::{App, Div, FontWeight, ParentElement, SharedString, Styled, Window, div, px};
use termoth_protocol::PaneStatus;
use termoth_redact::Redactor;
use termoth_theme::CursorState;
use termoth_ui::{TermothTheme, mono_font, ui_font};

/// Shared callback invoked with no payload from chrome UI elements.
pub type UiAction = Arc<dyn Fn(&mut Window, &mut App)>;

/// Shared callback invoked with a single payload argument from chrome UI elements.
pub type UiCallback<T> = Arc<dyn Fn(T, &mut Window, &mut App)>;

/// Shared callback invoked with two payload arguments from chrome UI elements.
pub type UiCallback2<A, B> = Arc<dyn Fn(A, B, &mut Window, &mut App)>;

/// Maximum length in Unicode scalar values for sanitized display labels and interactive queries.
pub const DEFAULT_MAX_DISPLAY_CHARS: usize = 256;

/// Fail-closed replacement emitted if the secret redactor is unavailable.
pub const REDACTOR_UNAVAILABLE_PLACEHOLDER: &str = "[redactor unavailable]";

/// Sanitized git summary safe for direct rendering inside sidebar and footer chrome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedGitSummary {
    pub head_label: SharedString,
    pub worktree_tag: Option<SharedString>,
    pub is_dirty: bool,
    pub staged: u32,
    pub unstaged: u32,
    pub untracked: u32,
    pub broken_worktree: bool,
}

/// Converts a daemon [`PaneStatus`] into the canonical 4-state Termoth [`CursorState`].
#[must_use]
pub const fn pane_status_to_cursor_state(status: PaneStatus) -> CursorState {
    match status {
        PaneStatus::Working => CursorState::Working,
        PaneStatus::NeedsYou => CursorState::NeedsYou,
        PaneStatus::Idle => CursorState::Idle,
        PaneStatus::Stuck => CursorState::Stuck,
        PaneStatus::Exited { code } => {
            if code == 0 {
                CursorState::Idle
            } else {
                CursorState::Stuck
            }
        }
    }
}

/// Aggregates the highest-priority attention state across a set of panes in a tab.
///
/// Priority order: `Stuck` > `NeedsYou` > `Working` > `Idle`.
#[must_use]
pub fn aggregate_cursor_state(states: impl IntoIterator<Item = CursorState>) -> CursorState {
    let mut best = CursorState::Idle;
    for state in states {
        match state {
            CursorState::Stuck => return CursorState::Stuck,
            CursorState::NeedsYou => best = CursorState::NeedsYou,
            CursorState::Working if best == CursorState::Idle => best = CursorState::Working,
            CursorState::Working | CursorState::Idle => {}
        }
    }
    best
}

/// Human-readable attention label rendered in the status footer.
#[must_use]
pub fn format_pane_status_label(status: PaneStatus) -> SharedString {
    match status {
        PaneStatus::Working => SharedString::from("Working"),
        PaneStatus::NeedsYou => SharedString::from("Needs you"),
        PaneStatus::Idle => SharedString::from("Idle"),
        PaneStatus::Stuck => SharedString::from("Stuck"),
        PaneStatus::Exited { code: 0 } => SharedString::from("Idle"),
        PaneStatus::Exited { code } => SharedString::from(format!("Stuck (exit {code})")),
    }
}

/// Platform-appropriate primary chrome modifier display prefix (`⌘` on macOS, `Ctrl+Shift+`
/// on Linux/Windows so raw `Ctrl+W/D/B/F/K/T` always pass through to shell/tmux/vim).
#[must_use]
pub const fn primary_modifier_prefix() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+Shift+"
    }
}

/// Compact shortcut badge text for primary chrome shortcuts (`⌘<key>` on macOS,
/// `Ctrl+Shift+<key>` on Linux/Windows).
#[must_use]
pub fn format_primary_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘{key}"))
    } else {
        SharedString::from(format!("Ctrl+Shift+{key}"))
    }
}

/// Compact shortcut badge text for shifted chrome actions (`⌘⇧<key>` on macOS,
/// `Ctrl+Shift+<key>` on Linux/Windows).
#[must_use]
pub fn format_primary_shift_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘⇧{key}"))
    } else {
        SharedString::from(format!("Ctrl+Shift+{key}"))
    }
}

/// Compact shortcut badge text for splitting downward (`⌘⇧D` on macOS, `Ctrl+Alt+Shift+D` on
/// Linux/Windows so `Ctrl+Shift+D` splits right and raw `Ctrl+D` reaches the shell).
#[must_use]
pub fn format_split_down_shortcut() -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from("⌘⇧D")
    } else {
        SharedString::from("Ctrl+Alt+Shift+D")
    }
}

/// Compact shortcut badge text for directional pane focus (`⌘⌥<key>` on macOS,
/// `Ctrl+Alt+<key>` on Linux/Windows).
#[must_use]
pub fn format_primary_alt_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘⌥{key}"))
    } else {
        SharedString::from(format!("Ctrl+Alt+{key}"))
    }
}

/// Renders one of the 4 canonical Termoth attention status dots (`Working`, `NeedsYou`, `Idle`,
/// `Stuck`) using exact `TermothTheme` palette tokens.
#[must_use]
pub fn status_dot(theme: &TermothTheme, state: CursorState) -> Div {
    let color = theme.cursor_color(state);
    div()
        .w(px(7.0))
        .h(px(7.0))
        .flex_shrink_0()
        .rounded(theme.geometry.radius_pill)
        .bg(color)
}

/// Renders a compact `JetBrains Mono` (`tabular-nums`) shortcut keycap badge.
#[must_use]
pub fn keycap_badge(theme: &TermothTheme, label: impl Into<SharedString>) -> Div {
    let (size, line_height) =
        TermothTheme::type_style_metrics(theme.source.typography.mono_shortcut);
    let weight = TermothTheme::resolve_font_weight(theme.source.typography.mono_shortcut.weight);
    div()
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(2.0))
        .rounded(theme.geometry.radius_compact)
        .bg(theme.colors.noite)
        .border_1()
        .border_color(theme.colors.linha)
        .font(mono_font(weight))
        .text_size(size)
        .line_height(line_height)
        .text_color(theme.colors.apagado)
        .child(label.into())
}

/// Builds a canonical `Figtree` UI label font style helper.
#[must_use]
pub fn ui_label_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.ui_label;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (ui_font(weight, style.tabular_nums), size, line_height)
}

/// Builds a canonical `Figtree` UI body font style helper.
#[must_use]
pub fn ui_body_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.ui_body;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (ui_font(weight, style.tabular_nums), size, line_height)
}

/// Builds a canonical `Figtree` caption font style helper.
#[must_use]
pub fn caption_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.caption;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (ui_font(weight, style.tabular_nums), size, line_height)
}

/// Builds a canonical `JetBrains Mono` (`tabular-nums`) metric font style helper.
#[must_use]
pub fn mono_metric_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.mono_metric;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (mono_font(weight), size, line_height)
}

/// Builds a canonical `Figtree` (`tabular-nums`) footer font style helper.
#[must_use]
pub fn footer_font(theme: &TermothTheme) -> (gpui::Font, gpui::Pixels, gpui::Pixels) {
    let style = theme.source.typography.footer;
    let (size, line_height) = TermothTheme::type_style_metrics(style);
    let weight = TermothTheme::resolve_font_weight(style.weight);
    (ui_font(weight, style.tabular_nums), size, line_height)
}

/// Returns `true` for Unicode Bidi overrides/isolates/marks, zero-width spoofing characters,
/// and Unicode line/paragraph separators.
#[must_use]
pub const fn is_unsafe_unicode_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Returns `true` for characters disallowed in single-line chrome labels and query inputs.
#[must_use]
pub fn is_disallowed_ui_char(ch: char) -> bool {
    ch.is_control() || is_unsafe_unicode_format_char(ch)
}

/// Strips Bidi/zero-width/control spoofing characters, redacts secrets via [`Redactor`] both
/// before and after collapsing whitespace control characters (`\n`/`\r`/`\t`), and caps output
/// length on a UTF-8 char boundary at `max_chars`.
#[must_use]
pub fn sanitize_display_text(redactor: &Redactor, raw: &str, max_chars: usize) -> String {
    // 1. Strip Bidi/zero-width/line-separator and non-whitespace C0/C1 controls BEFORE redaction
    // so attackers cannot split secret tokens with invisible characters, while retaining
    // `\n`/`\r`/`\t` during the first redaction pass so multiline/PEM secrets still match.
    let pre_cleaned: String = raw
        .chars()
        .filter(|&ch| {
            !is_unsafe_unicode_format_char(ch)
                && (!ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
        })
        .collect();

    // 2. First redaction pass (catches multiline/PEM and ordinary secrets).
    let first_pass = redactor.redact(&pre_cleaned);

    // 3. Strip remaining control/disallowed characters (`\n`, `\r`, `\t`, etc.).
    let single_line: String = first_pass
        .chars()
        .filter(|&ch| !is_disallowed_ui_char(ch))
        .collect();

    // 4. Second redaction pass AFTER collapsing `\n`/`\r`/`\t` so secrets split across
    // whitespace control characters (e.g. `ghp_\t...`, `AKIA\r...`, `API_KEY=su\nper...`)
    // can never be reassembled into unredacted credentials.
    let second_pass = redactor.redact(&single_line);

    // 5. Cap output length cleanly on a UTF-8 char boundary.
    second_pass
        .chars()
        .filter(|&ch| !is_disallowed_ui_char(ch))
        .take(max_chars)
        .collect()
}

/// Fail-closed wrapper around [`sanitize_display_text`]: if `redactor` is `None`, returns
/// [`REDACTOR_UNAVAILABLE_PLACEHOLDER`] rather than passing raw unredacted text through.
#[must_use]
pub fn sanitize_display_text_opt(
    redactor: Option<&Redactor>,
    raw: &str,
    max_chars: usize,
) -> String {
    match redactor {
        Some(redactor) => sanitize_display_text(redactor, raw, max_chars),
        None => REDACTOR_UNAVAILABLE_PLACEHOLDER.to_owned(),
    }
}

/// Convenience shortcut for medium weight `JetBrains Mono`.
#[must_use]
pub fn mono_medium_font() -> gpui::Font {
    mono_font(FontWeight::MEDIUM)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_display_text_strips_bidi_redacts_secrets_and_fails_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let token = concat!("ghp", "_", "0123456789abcdefghij", "0123456789abcdef");
        let aws_key = concat!("AKIA", "0123456789ABCDEF");
        let split_token = concat!(
            "ghp",
            "\u{200B}",
            "_",
            "\u{202E}",
            "0123456789abcdefghij",
            "\u{2066}",
            "0123456789abcdef",
            "\u{2069}"
        );
        let tab_split_token = concat!("ghp", "_", "\t", "0123456789abcdefghij", "0123456789abcdef");
        let cr_split_aws = concat!("AKIA", "\r", "0123456789ABCDEF");
        let nl_split_env = concat!("API_KEY=su", "\n", "perSecretValue42");

        let hostile = format!(
            "\x1b]0;build\x07\u{202E}\u{061C}\u{FEFF}\u{2028} API_KEY=superSecretValue42 {split_token}\n\r\t"
        );
        let sanitized = sanitize_display_text(&redactor, &hostile, DEFAULT_MAX_DISPLAY_CHARS);

        assert!(!sanitized.contains("superSecretValue42"));
        assert!(!sanitized.contains(token));
        assert!(!sanitized.chars().any(is_disallowed_ui_char));
        assert!(sanitized.contains("[REDACTED:"));

        // Secrets split by `\t`, `\r`, or `\n` must never reassemble after control stripping.
        let tab_sanitized =
            sanitize_display_text(&redactor, tab_split_token, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!tab_sanitized.contains(token));
        assert!(tab_sanitized.contains("[REDACTED:"));
        assert!(!tab_sanitized.chars().any(is_disallowed_ui_char));

        let cr_sanitized =
            sanitize_display_text(&redactor, cr_split_aws, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!cr_sanitized.contains(aws_key));
        assert!(cr_sanitized.contains("[REDACTED:"));
        assert!(!cr_sanitized.chars().any(is_disallowed_ui_char));

        let nl_sanitized =
            sanitize_display_text(&redactor, nl_split_env, DEFAULT_MAX_DISPLAY_CHARS);
        assert!(!nl_sanitized.contains("superSecretValue42"));
        assert!(nl_sanitized.contains("[REDACTED:"));
        assert!(!nl_sanitized.chars().any(is_disallowed_ui_char));

        let capped = sanitize_display_text(&redactor, &"é".repeat(500), 32);
        assert_eq!(capped.chars().count(), 32);

        let fail_closed = sanitize_display_text_opt(None, token, DEFAULT_MAX_DISPLAY_CHARS);
        assert_eq!(fail_closed, REDACTOR_UNAVAILABLE_PLACEHOLDER);
        assert!(!fail_closed.contains(token));
        Ok(())
    }
}
