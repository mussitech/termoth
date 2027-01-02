//! The parts of a sidebar tab row, shared by the terminal tabs and the Settings tab.

use gpui::{
    BoxShadow, Div, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels, SharedString,
    Stateful, Styled, div, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::{
    caption_font, mono_metric_font, overlay_hairline, ui_body_font, ui_label_font,
};

pub(crate) const TAB_ROW_HEIGHT: f32 = 46.0;
const ACTION_BUTTON_SIZE: f32 = 18.0;

/// The fixed slot at the end of a row, holding its shortcut or its actions.
pub(crate) fn tab_right_slot_width() -> Pixels {
    if cfg!(target_os = "macos") {
        px(52.0)
    } else {
        px(64.0)
    }
}

/// The box of a row, without its surface and what it does.
pub(crate) fn tab_row_frame(
    id: impl Into<SharedString>,
    pad_left: f32,
    pad_right: f32,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .w_full()
        .h(px(TAB_ROW_HEIGHT))
        .flex_shrink_0()
        .pl(px(pad_left))
        .pr(px(pad_right))
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
}

/// The two lines of a row, between its badge and its end slot.
pub(crate) fn tab_middle_column() -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(1.0))
}

/// What a row holds: badge, lines and end slot.
pub(crate) fn tab_content(badge: impl IntoElement, middle: Div, slot: Option<Div>) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(badge)
        .child(middle)
        .children(slot)
}

/// The box of the end slot.
pub(crate) fn tab_right_slot(height: f32) -> Div {
    div()
        .w(tab_right_slot_width())
        .h(px(height))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_end()
}

/// The shortcut a row shows at its end while not hovered.
pub(crate) fn tab_hint(theme: &TermothTheme, hint: SharedString, ink: Hsla) -> Div {
    let (metric_font, _, _) = mono_metric_font(theme);
    div()
        .flex_shrink_0()
        .font(metric_font)
        .text_size(px(10.0))
        .line_height(px(14.0))
        .text_color(ink)
        .child(hint)
}

/// The selected look of a row, or its hover.
pub(crate) fn tab_row_surface(
    theme: &TermothTheme,
    row: Stateful<Div>,
    active: bool,
    active_surface: Hsla,
    hover_surface: Hsla,
) -> Stateful<Div> {
    if active {
        row.bg(active_surface).shadow(vec![
            BoxShadow::new(px(0.0), px(1.0), theme.colors.papel.alpha(0.07)).inset(),
        ])
    } else {
        row.hover(move |s| s.bg(hover_surface))
    }
}

pub(crate) fn tab_title(theme: &TermothTheme, title: SharedString, active: bool) -> Div {
    let (label_font, _, _) = ui_label_font(theme);
    let (body_font, _, _) = ui_body_font(theme);
    div()
        .w_full()
        .h(px(20.0))
        .flex()
        .items_center()
        .overflow_hidden()
        .child(
            div()
                .w_full()
                .truncate()
                .font(if active { label_font } else { body_font })
                .text_size(px(12.5))
                .line_height(px(16.0))
                .text_color(if active {
                    theme.colors.papel
                } else {
                    theme.colors.texto
                })
                .child(title),
        )
}

/// The second line of a row.
pub(crate) fn tab_detail(theme: &TermothTheme, detail: SharedString, ink: Hsla) -> Div {
    let (cap_font, _, _) = caption_font(theme);
    div()
        .w_full()
        .h(px(14.0))
        .flex()
        .items_center()
        .overflow_hidden()
        .child(
            div()
                .w_full()
                .truncate()
                .font(cap_font)
                .text_size(px(10.5))
                .line_height(px(13.0))
                .text_color(ink)
                .child(detail),
        )
}

/// The opaque pill a hovered row shows its actions in.
pub(crate) fn tab_action_pill(theme: &TermothTheme) -> Div {
    div()
        .h(px(22.0))
        .px(px(2.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .rounded(px(5.0))
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
}

/// A square action of a row; its glyph, ink and hover are the caller's.
pub(crate) fn tab_action_button(
    theme: &TermothTheme,
    id: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .w(px(ACTION_BUTTON_SIZE))
        .h(px(ACTION_BUTTON_SIZE))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.geometry.radius_compact)
        .cursor_pointer()
}

/// The `×` that closes a tab.
pub(crate) fn tab_close_button(theme: &TermothTheme, id: impl Into<SharedString>) -> Stateful<Div> {
    let hover_bg = theme.colors.erro.alpha(0.22);
    let hover_fg = theme.colors.erro;
    tab_action_button(theme, id)
        .text_size(px(12.0))
        .text_color(theme.colors.apagado)
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .child("×")
}
