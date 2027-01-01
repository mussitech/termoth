use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, ease_out_quint, px,
};
use termoth_ui::{MAX_PASTE_BYTES, TermothTheme};

use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, UiAction, bounded_utf8_prefix, chrome_hairline,
    is_disallowed_ui_char, mono_metric_font, overlay_hairline, ui_body_font,
};

/// Maximum number of characters allowed in the terminal find query input.
pub const MAX_QUERY_CHARS: usize = DEFAULT_MAX_DISPLAY_CHARS;

/// Interactive state for the floating terminal find bar.
///
/// In-viewport matching and highlight geometry are owned by each pane's
/// `termoth_ui::TerminalCanvas` (`ViewportSearch`). `FindState` keeps only the
/// active query, case-sensitivity toggle, and latest `(active_index, total_matches)`
/// summary mirrored from the focused canvas.
#[derive(Debug, Clone, Default)]
pub struct FindState {
    pub open: bool,
    pub open_generation: u64,
    pub query: String,
    pub case_sensitive: bool,
    pub active_index: usize,
    pub total_matches: usize,
}

impl FindState {
    /// Opens the find bar while preserving the last query for fast re-open.
    pub fn open(&mut self) {
        if !self.open {
            self.open_generation = self.open_generation.wrapping_add(1);
        }
        self.open = true;
    }

    /// Closes the find bar and resets displayed match counts while preserving the query.
    pub fn close(&mut self) {
        self.open = false;
        self.active_index = 0;
        self.total_matches = 0;
    }

    /// Appends filtered text (capped at [`MAX_QUERY_CHARS`]) to the query.
    ///
    /// Returns `true` when at least one character was appended.
    pub fn push_str(&mut self, text: &str) -> bool {
        let bounded = bounded_utf8_prefix(text, MAX_PASTE_BYTES);
        let mut current_chars = self.query.chars().count();
        let mut appended = false;
        for ch in bounded.chars() {
            if current_chars >= MAX_QUERY_CHARS {
                break;
            }
            if is_disallowed_ui_char(ch) {
                continue;
            }
            self.query.push(ch);
            current_chars += 1;
            appended = true;
        }
        appended
    }

    /// Deletes the trailing character from the query.
    ///
    /// Returns `true` when a character was removed.
    pub fn pop_char(&mut self) -> bool {
        self.query.pop().is_some()
    }

    /// Toggles case sensitivity.
    pub fn toggle_case_sensitive(&mut self) {
        self.case_sensitive = !self.case_sensitive;
    }

    /// Mirrors `(active_1_based, total_matches)` returned by `TerminalCanvas::search_match_summary`.
    pub fn sync_summary(&mut self, summary: (usize, usize)) {
        let (active_1_based, total) = summary;
        self.total_matches = total;
        self.active_index = if total == 0 {
            0
        } else {
            active_1_based.clamp(1, total)
        };
    }

    /// Formats the `tabular-nums` counter string (`"0 / 0"` or `"1 / 7"`).
    #[must_use]
    pub fn counter_label(&self) -> SharedString {
        if self.total_matches == 0 {
            SharedString::from("0 / 0")
        } else {
            SharedString::from(format!(
                "{} / {}",
                self.active_index.clamp(1, self.total_matches),
                self.total_matches
            ))
        }
    }
}

/// Callbacks wired from the floating find bar into `WorkspaceView`.
pub struct FindBarActions {
    pub on_focus: UiAction,
    pub on_toggle_case: UiAction,
    pub on_prev: UiAction,
    pub on_next: UiAction,
    pub on_close: UiAction,
}

impl std::fmt::Debug for FindBarActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindBarActions").finish_non_exhaustive()
    }
}

/// The app's single-line filter field; the caller sets its width.
pub(crate) fn render_query_box(
    theme: &TermothTheme,
    query: &str,
    placeholder: &'static str,
    focused: bool,
) -> Div {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let field = div()
        .h(px(26.0))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .rounded(px(5.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(if focused {
            theme.colors.asa
        } else {
            chrome_hairline(theme)
        })
        .font(body_font)
        .text_size(body_size)
        .line_height(body_lh);
    if query.is_empty() {
        return field.text_color(theme.colors.apagado).child(placeholder);
    }
    let field = field.text_color(theme.colors.papel).child(
        div()
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .child(SharedString::from(query.to_owned())),
    );
    if !focused {
        return field;
    }
    field.child(
        div()
            .w(px(1.5))
            .h(px(14.0))
            .flex_shrink_0()
            .bg(theme.colors.cursor),
    )
}

/// Renders the strictly **100% opaque** (`#26282a` + top-rim specular + `chrome_shadows()`,
/// ZERO backdrop blur) floating top-right terminal search bar.
#[must_use]
pub fn render_find_bar(
    theme: &TermothTheme,
    state: &FindState,
    has_pane_header: bool,
    actions: &FindBarActions,
) -> AnyElement {
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let on_focus = Rc::clone(&actions.on_focus);
    let on_case = Rc::clone(&actions.on_toggle_case);
    let on_prev = Rc::clone(&actions.on_prev);
    let on_next = Rc::clone(&actions.on_next);
    let on_close = Rc::clone(&actions.on_close);

    let hover_bg = theme.colors.papel.alpha(0.10);
    let hover_fg = theme.colors.papel;

    let query_box = render_query_box(theme, &state.query, "Find in terminal…", true).w(px(184.0));

    let mut case_btn = div()
        .id("find-bar-toggle-case")
        .w(px(26.0))
        .h(px(24.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .font(metric_font.clone())
        .text_size(px(11.0))
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_case(window, cx);
        })
        .child("Aa");

    if state.case_sensitive {
        case_btn = case_btn
            .bg(theme.colors.dobra)
            .text_color(theme.colors.papel);
    } else {
        case_btn = case_btn
            .text_color(theme.colors.apagado)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg));
    }

    let icon_btn = |id: &'static str, symbol: &'static str, handler: UiAction| {
        div()
            .id(id)
            .w(px(24.0))
            .h(px(24.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.0))
            .text_size(px(12.0))
            .text_color(theme.colors.apagado)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                handler(window, cx);
            })
            .child(symbol)
    };

    // Fixed minimum width on match counter prevents horizontal CLS as counts change.
    let counter = div()
        .min_w(px(52.0))
        .flex_shrink_0()
        .px(px(4.0))
        .flex()
        .items_center()
        .justify_center()
        .font(metric_font)
        .text_size(metric_size)
        .line_height(metric_lh)
        .text_color(if state.total_matches == 0 && !state.query.is_empty() {
            theme.colors.erro
        } else {
            theme.colors.apagado
        })
        .child(state.counter_label());

    let top_inset = if has_pane_header { px(36.0) } else { px(10.0) };

    let bar = div()
        .id("termoth-find-bar")
        .absolute()
        .top(top_inset)
        .right(px(18.0))
        .h(px(38.0))
        .px(px(5.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(px(10.0))
        .shadow(theme.overlay_shadows())
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_focus(window, cx);
        })
        .child(query_box)
        .child(counter)
        .child(
            // The search reads the screen, not the history.
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_size(px(11.0))
                .text_color(theme.colors.apagado)
                .child("visible rows"),
        )
        .child(case_btn)
        .child(icon_btn("find-bar-prev", "↑", on_prev))
        .child(icon_btn("find-bar-next", "↓", on_next))
        .child(icon_btn("find-bar-close", "×", on_close));

    if theme.source.reduced_motion {
        bar.into_any_element()
    } else {
        bar.with_animation(
            SharedString::from(format!("find-bar-enter-{}", state.open_generation)),
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            |el, raw_t| {
                let t = if raw_t.is_finite() {
                    raw_t.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                el.mt(px(4.0 * (1.0 - t))).opacity(t)
            },
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_state_caps_and_strips_disallowed_query_chars_and_formats_summary() {
        let mut state = FindState::default();
        let hostile_query = format!("\u{202E}\u{200B}\x07{}", "x".repeat(MAX_QUERY_CHARS + 50));
        assert!(state.push_str(&hostile_query));
        assert_eq!(state.query.chars().count(), MAX_QUERY_CHARS);
        assert!(!state.query.chars().any(is_disallowed_ui_char));

        state.sync_summary((0, 0));
        assert_eq!(state.counter_label().as_ref(), "0 / 0");

        state.sync_summary((3, 7));
        assert_eq!(state.counter_label().as_ref(), "3 / 7");

        state.sync_summary((99, 7));
        assert_eq!(state.counter_label().as_ref(), "7 / 7");

        state.close();
        assert!(!state.open);
        assert_eq!(state.active_index, 0);
        assert_eq!(state.total_matches, 0);
    }
}
