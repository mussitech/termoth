pub mod find_bar;
pub mod footer;
pub mod palette;
pub mod sidebar;
pub mod split_view;
pub mod titlebar;

use gpui::{Div, FontWeight, ParentElement, SharedString, Styled, div, px};
use termoth_protocol::PaneStatus;
use termoth_redact::Redactor;
use termoth_theme::CursorState;
use termoth_ui::{TermothTheme, mono_font, ui_font};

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

/// Platform-appropriate primary modifier display prefix (`⌘` on macOS, `Ctrl+` elsewhere).
#[must_use]
pub const fn primary_modifier_prefix() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    }
}

/// Compact shortcut badge text for `Cmd/Ctrl+<key>`.
#[must_use]
pub fn format_primary_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘{key}"))
    } else {
        SharedString::from(format!("Ctrl+{key}"))
    }
}

/// Compact shortcut badge text for `Cmd/Ctrl+Shift+<key>`.
#[must_use]
pub fn format_primary_shift_shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        SharedString::from(format!("⌘⇧{key}"))
    } else {
        SharedString::from(format!("Ctrl+Shift+{key}"))
    }
}

/// Compact shortcut badge text for `Cmd/Ctrl+Alt+<key>`.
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

/// Redacts secrets and strips C0/C1 control characters from untrusted terminal metadata
/// (titles, working directories, error labels) before rendering in desktop chrome.
#[must_use]
pub fn sanitize_display_text(redactor: &Redactor, raw: &str) -> String {
    let redacted = redactor.redact(raw);
    redacted
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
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
    fn sanitize_display_text_redacts_secrets_and_strips_control_chars()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let token = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
        let hostile = format!("\x1b]0;build\x07 API_KEY=superSecretValue42 {token}\n\r\t");
        let sanitized = sanitize_display_text(&redactor, &hostile);

        assert!(!sanitized.contains("superSecretValue42"));
        assert!(!sanitized.contains(&token));
        assert!(!sanitized.chars().any(char::is_control));
        assert!(sanitized.contains("[REDACTED:"));
        Ok(())
    }
}
