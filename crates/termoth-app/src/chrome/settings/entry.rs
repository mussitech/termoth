//! Settings at the foot of the app's sidebar: a quiet line while closed, a tab while open.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, ease_out_quint, px,
};
use termoth_theme::WorkspaceColor;
use termoth_ui::TermothTheme;

use super::SettingsSection;
use crate::chrome::sidebar::{TAB_ROW_PAD_LEFT, TAB_ROW_PAD_RIGHT, tab_row_insets};
use crate::chrome::tab_row::{
    TAB_ROW_HEIGHT, tab_action_pill, tab_close_button, tab_detail, tab_right_slot_width,
    tab_row_frame, tab_row_surface, tab_title,
};
use crate::chrome::{
    UiAction, chrome_hairline, format_primary_shortcut, keycap_badge, mono_metric_font,
    quiet_glyph_badge, ui_label_font, workspace_active_muted, workspace_active_surface,
    workspace_hover_surface, workspace_muted,
};

const FOOT_PAD: f32 = 6.0;
const HOVER_GROUP: &str = "sidebar-settings-tab";

#[derive(Debug, Clone, Copy)]
pub struct SettingsEntry {
    /// It has a tab.
    pub open: bool,
    /// Its screen is the one on screen.
    pub shown: bool,
    pub section: SettingsSection,
}

pub struct SettingsEntryActions {
    /// Opens Settings, or brings its tab forward.
    pub on_show: UiAction,
    pub on_close: UiAction,
}

impl std::fmt::Debug for SettingsEntryActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsEntryActions")
            .finish_non_exhaustive()
    }
}

/// The foot keeps one height, so that opening and closing moves nothing.
#[must_use]
pub fn render_settings_entry(
    theme: &TermothTheme,
    entry: SettingsEntry,
    actions: &SettingsEntryActions,
) -> Div {
    let content = if entry.open {
        tab(theme, entry, actions)
    } else {
        quiet_line(theme, &actions.on_show)
    };
    let (left, right) = tab_row_insets(theme);
    div()
        .w_full()
        .h(px(TAB_ROW_HEIGHT + FOOT_PAD * 2.0))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .justify_center()
        .py(px(FOOT_PAD))
        .pl(left)
        .pr(right)
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .child(content)
}

fn quiet_line(theme: &TermothTheme, on_show: &UiAction) -> AnyElement {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let on_show = Rc::clone(on_show);
    let hover_bg = theme.colors.papel.alpha(0.06);
    div()
        .id("sidebar-settings")
        .w_full()
        .h(px(30.0))
        .px(px(10.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .rounded(px(6.0))
        .font(label_font)
        .text_size(label_size)
        .line_height(label_lh)
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            // The second click of a double-click on the tab's `×` must not open it again.
            if ev.click_count() <= 1 {
                on_show(window, cx);
            }
        })
        .child("Settings")
        .child(keycap_badge(theme, format_primary_shortcut(",")))
        .into_any_element()
}

fn tab(theme: &TermothTheme, entry: SettingsEntry, actions: &SettingsEntryActions) -> AnyElement {
    // The colours of a terminal tab in a workspace with no colour of its own.
    let color = WorkspaceColor::Default;
    let active_surface = workspace_active_surface(theme, color);
    let hover_surface = workspace_hover_surface(theme, color);
    let (ink, detail_ink, ring) = if entry.shown {
        (
            theme.colors.papel,
            workspace_active_muted(theme),
            active_surface,
        )
    } else {
        (
            theme.colors.texto,
            workspace_muted(theme, color),
            theme.colors.carvao,
        )
    };
    let (metric_font, _, _) = mono_metric_font(theme);

    let on_show = Rc::clone(&actions.on_show);
    let on_close = Rc::clone(&actions.on_close);
    let hint = div()
        .absolute()
        .right_0()
        .font(metric_font)
        .text_size(px(10.0))
        .line_height(px(14.0))
        .text_color(detail_ink)
        .group_hover(HOVER_GROUP, |s| s.invisible())
        .child(format_primary_shortcut(","));
    let close = tab_close_button(theme, "sidebar-settings-close")
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            // The second click of a double-click on the quiet line must not close what the
            // first one opened.
            if ev.click_count() <= 1 {
                on_close(window, cx);
            }
        });
    let pill = div()
        .absolute()
        .right_0()
        .invisible()
        .group_hover(HOVER_GROUP, |s| s.visible())
        .child(tab_action_pill(theme).child(close));
    let right_slot = div()
        .relative()
        .w(tab_right_slot_width())
        .h(px(24.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_end()
        .child(hint)
        .child(pill);

    let middle = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(1.0))
        .child(tab_title(theme, "Settings".into(), entry.shown))
        .child(tab_detail(theme, entry.section.title().into(), detail_ink));

    let row = tab_row_frame("sidebar-settings-tab", TAB_ROW_PAD_LEFT, TAB_ROW_PAD_RIGHT)
        .group(HOVER_GROUP)
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_show(window, cx);
        })
        .child(quiet_glyph_badge(theme, "\u{f013}", ring, 22.0, ink))
        .child(middle)
        .child(right_slot);
    let row = tab_row_surface(theme, row, entry.shown, active_surface, hover_surface);

    if theme.source.reduced_motion {
        return row.into_any_element();
    }
    row.with_animation(
        SharedString::from("sidebar-settings-tab-enter"),
        Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
        |row, t| row.opacity(t.clamp(0.0, 1.0)),
    )
    .into_any_element()
}
