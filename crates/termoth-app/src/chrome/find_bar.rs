use std::sync::Arc;

use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use termoth_ui::{TermothTheme, ViewportRow};

use crate::chrome::{mono_metric_font, ui_body_font};

/// Single search match located inside the active pane's visible viewport rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub row_index: usize,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Interactive state for the `Cmd/Ctrl+F` floating terminal find bar.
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

    /// Appends text to the query and recomputes viewport matches.
    pub fn push_str(&mut self, text: &str, rows: &[ViewportRow]) {
        if text.is_empty() {
            return;
        }
        self.query.push_str(text);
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
        if self.matches.is_empty() {
            self.active_match = 0;
        } else if self.active_match >= self.matches.len() {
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

/// Searches visible terminal viewport rows safely without panicking on Unicode case-folding
/// byte-length differences.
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
            let text = row.trimmed_text();
            for (byte_start, matched) in text.match_indices(query) {
                results.push(SearchMatch {
                    row_index,
                    byte_start,
                    byte_end: byte_start.saturating_add(matched.len()),
                });
            }
        }
    } else {
        let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
        if needle.is_empty() {
            return Vec::new();
        }
        for (row_index, row) in rows.iter().enumerate() {
            let text = row.trimmed_text();
            let mut folded: Vec<(char, usize, usize)> = Vec::new();
            for (byte_idx, ch) in text.char_indices() {
                let end_idx = byte_idx.saturating_add(ch.len_utf8());
                for lower in ch.to_lowercase() {
                    folded.push((lower, byte_idx, end_idx));
                }
            }
            if folded.len() < needle.len() {
                continue;
            }
            let mut i = 0usize;
            while i + needle.len() <= folded.len() {
                let matched = needle.iter().enumerate().all(|(offset, expected)| {
                    folded.get(i + offset).is_some_and(|c| c.0 == *expected)
                });
                if matched {
                    if let (Some(first), Some(last)) =
                        (folded.get(i), folded.get(i + needle.len() - 1))
                    {
                        results.push(SearchMatch {
                            row_index,
                            byte_start: first.1,
                            byte_end: last.2,
                        });
                    }
                    i += needle.len();
                } else {
                    i += 1;
                }
            }
        }
    }
    results
}

/// Callbacks wired from the floating find bar into `WorkspaceView`.
pub struct FindBarActions {
    pub on_toggle_case: Arc<dyn Fn(&mut Window, &mut App)>,
    pub on_prev: Arc<dyn Fn(&mut Window, &mut App)>,
    pub on_next: Arc<dyn Fn(&mut Window, &mut App)>,
    pub on_close: Arc<dyn Fn(&mut Window, &mut App)>,
}

impl std::fmt::Debug for FindBarActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindBarActions").finish_non_exhaustive()
    }
}

/// Renders the strictly **100% opaque** (`#26282a` + top-rim specular + `chrome_shadows()`,
/// ZERO backdrop blur) floating top-right `Cmd/Ctrl+F` terminal search bar.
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
            .child(div().w(px(1.5)).h(px(14.0)).bg(theme.colors.cursor))
    };

    let mut case_btn = div()
        .id("find-bar-toggle-case")
        .w(px(26.0))
        .h(px(24.0))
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

    let icon_btn =
        |id: &'static str, symbol: &'static str, handler: Arc<dyn Fn(&mut Window, &mut App)>| {
            div()
                .id(id)
                .w(px(24.0))
                .h(px(24.0))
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
    fn find_matches_handles_case_sensitivity_and_unicode_safely() {
        let rows = vec![
            row_with_text("Hello world — HELLO"),
            row_with_text("İstanbul stress ß test"),
        ];

        let insensitive = find_matches_in_rows(&rows, "hello", false);
        assert_eq!(insensitive.len(), 2);
        assert_eq!(insensitive.first().map(|m| m.row_index), Some(0));

        let sensitive = find_matches_in_rows(&rows, "HELLO", true);
        assert_eq!(sensitive.len(), 1);

        let unicode = find_matches_in_rows(&rows, "istanbul", false);
        assert_eq!(unicode.len(), 1);
        assert_eq!(unicode.first().map(|m| m.row_index), Some(1));
    }
}
