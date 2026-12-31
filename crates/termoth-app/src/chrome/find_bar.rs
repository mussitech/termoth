use std::sync::Arc;

use gpui::{
    AnyElement, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};
use termoth_ui::{TermothTheme, ViewportRow};

use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, UiAction, is_disallowed_ui_char, mono_metric_font, ui_body_font,
};

/// Maximum number of characters allowed in the terminal find query input.
pub const MAX_QUERY_CHARS: usize = DEFAULT_MAX_DISPLAY_CHARS;

/// Upper bound on recorded search matches per viewport pass.
pub const MAX_FIND_MATCHES: usize = 2048;

/// Single search match located inside the active pane's visible viewport rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub row_index: usize,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Interactive state for the floating terminal find bar.
#[derive(Debug, Clone, Default)]
pub struct FindState {
    pub open: bool,
    pub query: String,
    pub case_sensitive: bool,
    pub matches: Vec<SearchMatch>,
    pub active_match: usize,
}

impl FindState {
    /// Opens the find bar and refreshes matches against `rows`.
    pub fn open_with_rows(&mut self, rows: &[ViewportRow]) {
        self.open = true;
        self.recompute_matches(rows);
    }

    /// Closes the find bar while preserving the last query for fast re-open.
    pub fn close(&mut self) {
        self.open = false;
        self.matches.clear();
        self.active_match = 0;
    }

    /// Toggles the find bar open/closed.
    pub fn toggle(&mut self, rows: &[ViewportRow]) {
        if self.open {
            self.close();
        } else {
            self.open_with_rows(rows);
        }
    }

    /// Appends filtered text (capped at [`MAX_QUERY_CHARS`]) to the query and recomputes matches.
    pub fn push_str(&mut self, text: &str, rows: &[ViewportRow]) {
        let mut current_chars = self.query.chars().count();
        let mut appended = false;
        for ch in text.chars() {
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
        if !appended {
            return;
        }
        self.active_match = 0;
        self.recompute_matches(rows);
    }

    /// Deletes the trailing character from the query and recomputes viewport matches.
    pub fn pop_char(&mut self, rows: &[ViewportRow]) {
        self.query.pop();
        self.active_match = 0;
        self.recompute_matches(rows);
    }

    /// Toggles case sensitivity and recomputes viewport matches.
    pub fn toggle_case_sensitive(&mut self, rows: &[ViewportRow]) {
        self.case_sensitive = !self.case_sensitive;
        self.active_match = 0;
        self.recompute_matches(rows);
    }

    /// Advances to the next match (wrapping around).
    pub fn next_match(&mut self) {
        if self.matches.is_empty() {
            self.active_match = 0;
            return;
        }
        self.active_match = (self.active_match + 1) % self.matches.len();
    }

    /// Steps backward to the previous match (wrapping around).
    pub fn prev_match(&mut self) {
        if self.matches.is_empty() {
            self.active_match = 0;
            return;
        }
        if self.active_match == 0 {
            self.active_match = self.matches.len() - 1;
        } else {
            self.active_match = self.active_match.saturating_sub(1);
        }
    }

    /// Recomputes all visible viewport matches for the current query and case setting.
    pub fn recompute_matches(&mut self, rows: &[ViewportRow]) {
        self.matches = find_matches_in_rows(rows, &self.query, self.case_sensitive);
        if self.matches.is_empty() || self.active_match >= self.matches.len() {
            self.active_match = 0;
        }
    }

    /// Returns the active highlighted [`SearchMatch`], if any.
    #[must_use]
    pub fn current_match(&self) -> Option<SearchMatch> {
        self.matches.get(self.active_match).copied()
    }

    /// Returns `true` if `row_index` contains at least one search match.
    #[must_use]
    pub fn row_has_match(&self, row_index: usize) -> bool {
        self.open && self.matches.iter().any(|m| m.row_index == row_index)
    }

    /// Returns `true` if `row_index` contains the currently active search match.
    #[must_use]
    pub fn row_is_active_match(&self, row_index: usize) -> bool {
        self.open
            && self
                .current_match()
                .is_some_and(|m| m.row_index == row_index)
    }

    /// Formats the `tabular-nums` counter string (`"0 / 0"` or `"1 / 7"`).
    #[must_use]
    pub fn counter_label(&self) -> SharedString {
        if self.matches.is_empty() {
            SharedString::from("0 / 0")
        } else {
            SharedString::from(format!(
                "{} / {}",
                self.active_match + 1,
                self.matches.len()
            ))
        }
    }
}

/// Searches visible terminal viewport rows in linear time per row without panicking on Unicode
/// case-folding byte-length differences, capped at [`MAX_FIND_MATCHES`].
#[must_use]
pub fn find_matches_in_rows(
    rows: &[ViewportRow],
    query: &str,
    case_sensitive: bool,
) -> Vec<SearchMatch> {
    if query.is_empty() {
        return Vec::new();
    }

    let mut results = Vec::new();
    if case_sensitive {
        for (row_index, row) in rows.iter().enumerate() {
            if results.len() >= MAX_FIND_MATCHES {
                break;
            }
            let text = row.trimmed_text();
            for (byte_start, matched) in text.match_indices(query) {
                if results.len() >= MAX_FIND_MATCHES {
                    break;
                }
                results.push(SearchMatch {
                    row_index,
                    byte_start,
                    byte_end: byte_start.saturating_add(matched.len()),
                });
            }
        }
    } else {
        let needle_lower = query.to_lowercase();
        if needle_lower.is_empty() {
            return Vec::new();
        }
        for (row_index, row) in rows.iter().enumerate() {
            if results.len() >= MAX_FIND_MATCHES {
                break;
            }
            let text = row.trimmed_text();
            let mut lower = String::with_capacity(text.len());
            // Maps each byte position in `lower` back to `(orig_start, orig_end)` in `text` so
            // multi-char / variable-byte Unicode case folding (e.g. `'İ'` -> `"i\u{0307}"`,
            // `'ẞ'` -> `'ß'`) never shifts or splits UTF-8 character boundaries.
            let mut orig_spans: Vec<(usize, usize)> = Vec::with_capacity(text.len());
            for (orig_start, ch) in text.char_indices() {
                let orig_end = orig_start.saturating_add(ch.len_utf8());
                for lc in ch.to_lowercase() {
                    let prev_len = lower.len();
                    lower.push(lc);
                    let added_bytes = lower.len().saturating_sub(prev_len);
                    for _ in 0..added_bytes {
                        orig_spans.push((orig_start, orig_end));
                    }
                }
            }
            if lower.len() < needle_lower.len() {
                continue;
            }
            for (match_start, matched) in lower.match_indices(&needle_lower) {
                if results.len() >= MAX_FIND_MATCHES {
                    break;
                }
                let Some(last_byte_idx) = match_start.saturating_add(matched.len()).checked_sub(1)
                else {
                    continue;
                };
                if let (Some(&(byte_start, _)), Some(&(_, byte_end))) =
                    (orig_spans.get(match_start), orig_spans.get(last_byte_idx))
                {
                    results.push(SearchMatch {
                        row_index,
                        byte_start,
                        byte_end,
                    });
                }
            }
        }
    }
    results
}

/// Callbacks wired from the floating find bar into `WorkspaceView`.
pub struct FindBarActions {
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

/// Renders the strictly **100% opaque** (`#26282a` + top-rim specular + `chrome_shadows()`,
/// ZERO backdrop blur) floating top-right terminal search bar.
#[must_use]
pub fn render_find_bar(
    theme: &TermothTheme,
    state: &FindState,
    actions: &FindBarActions,
) -> AnyElement {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let on_case = Arc::clone(&actions.on_toggle_case);
    let on_prev = Arc::clone(&actions.on_prev);
    let on_next = Arc::clone(&actions.on_next);
    let on_close = Arc::clone(&actions.on_close);

    let hover_bg = theme.colors.linha.alpha(0.45);
    let hover_fg = theme.colors.papel;

    let query_box = if state.query.is_empty() {
        div()
            .w(px(184.0))
            .h(px(26.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .rounded(theme.geometry.radius_compact)
            .bg(theme.colors.noite)
            .border_1()
            .border_color(theme.colors.asa)
            .font(body_font)
            .text_size(body_size)
            .line_height(body_lh)
            .text_color(theme.colors.apagado)
            .child("Find in terminal…")
    } else {
        div()
            .w(px(184.0))
            .h(px(26.0))
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .rounded(theme.geometry.radius_compact)
            .bg(theme.colors.noite)
            .border_1()
            .border_color(theme.colors.asa)
            .font(body_font)
            .text_size(body_size)
            .line_height(body_lh)
            .text_color(theme.colors.papel)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .child(SharedString::from(state.query.clone())),
            )
            .child(
                div()
                    .w(px(1.5))
                    .h(px(14.0))
                    .flex_shrink_0()
                    .bg(theme.colors.cursor),
            )
    };

    let mut case_btn = div()
        .id("find-bar-toggle-case")
        .w(px(26.0))
        .h(px(24.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.geometry.radius_compact)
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
            .rounded(theme.geometry.radius_compact)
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
        .text_color(if state.matches.is_empty() && !state.query.is_empty() {
            theme.colors.erro
        } else {
            theme.colors.apagado
        })
        .child(state.counter_label());

    div()
        .id("termoth-find-bar")
        .absolute()
        .top(px(10.0))
        .right(px(14.0))
        .h(px(38.0))
        .px(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(theme.colors.linha)
        .rounded(theme.geometry.radius_control)
        .shadow(theme.chrome_shadows())
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(query_box)
        .child(counter)
        .child(case_btn)
        .child(icon_btn("find-bar-prev", "↑", on_prev))
        .child(icon_btn("find-bar-next", "↓", on_next))
        .child(icon_btn("find-bar-close", "×", on_close))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use termoth_vt::{CellRun, CellStyle, SemanticKind};

    use super::*;

    fn row_with_text(text: &str) -> ViewportRow {
        ViewportRow {
            row_id: [0, 0],
            soft_wrapped: false,
            wrap_continuation: false,
            semantic_prompt: None,
            runs: vec![CellRun {
                start_col: 0,
                cell_span: u16::try_from(text.chars().count()).unwrap_or(u16::MAX),
                text: text.to_owned(),
                style: CellStyle::default(),
                hyperlink: None,
                semantic: SemanticKind::Output,
                selected: false,
            }],
        }
    }

    #[test]
    fn find_matches_handles_case_sensitivity_unicode_and_caps_safely() {
        let row1_text = "Café ÜBER İstanbul STRAẞE";
        let rows = vec![
            row_with_text("Hello world — HELLO"),
            row_with_text(row1_text),
        ];

        let insensitive = find_matches_in_rows(&rows, "hello", false);
        assert_eq!(insensitive.len(), 2);
        assert_eq!(insensitive.first().map(|m| m.row_index), Some(0));

        let sensitive = find_matches_in_rows(&rows, "HELLO", true);
        assert_eq!(sensitive.len(), 1);

        // Accented Unicode, multi-char expansion (`'İ'` -> `"i\u{0307}"`), and byte-length
        // shrinking (`'ẞ'` -> `'ß'`) all map back to exact UTF-8 char boundaries.
        for (query, expected_slice) in [
            ("café", "Café"),
            ("über", "ÜBER"),
            ("İSTANBUL", "İstanbul"),
            ("stan", "stan"),
            ("straße", "STRAẞE"),
        ] {
            let found = find_matches_in_rows(&rows, query, false);
            assert_eq!(found.len(), 1, "expected 1 match for query `{query}`");
            let m = found.first().copied();
            assert_eq!(m.map(|hit| hit.row_index), Some(1));
            if let Some(hit) = m {
                assert_eq!(
                    row1_text.get(hit.byte_start..hit.byte_end),
                    Some(expected_slice)
                );
            }
        }

        // Result count and query length are strictly capped and Bidi/control chars stripped.
        let dense = vec![row_with_text(&"a".repeat(MAX_FIND_MATCHES + 500))];
        assert_eq!(
            find_matches_in_rows(&dense, "a", false).len(),
            MAX_FIND_MATCHES
        );

        let mut state = FindState::default();
        let hostile_query = format!("\u{202E}\u{200B}\x07{}", "x".repeat(MAX_QUERY_CHARS + 50));
        state.push_str(&hostile_query, &rows);
        assert_eq!(state.query.chars().count(), MAX_QUERY_CHARS);
        assert!(!state.query.chars().any(is_disallowed_ui_char));
    }
}
