//! The `Settings` line at the foot of the app's sidebar, drawn as a selected tab while open.

use std::rc::Rc;

use gpui::{
    Div, InteractiveElement, MouseButton, ParentElement, StatefulInteractiveElement, Styled, div,
    px,
};
use termoth_ui::TermothTheme;

use crate::chrome::{
    UiAction, chrome_hairline, format_primary_shortcut, keycap_badge, ui_label_font,
};

#[must_use]
pub fn render_settings_entry(theme: &TermothTheme, open: bool, on_toggle: &UiAction) -> Div {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let on_toggle = Rc::clone(on_toggle);
    let hover_bg = theme.colors.papel.alpha(0.06);
    let row = div()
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
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_toggle(window, cx);
        })
        .child("Settings")
        .child(keycap_badge(theme, format_primary_shortcut(",")));
    let row = if open {
        row.bg(theme.colors.dobra.alpha(0.55))
            .text_color(theme.colors.papel)
    } else {
        row.text_color(theme.colors.texto)
            .hover(move |s| s.bg(hover_bg))
    };
    div()
        .w_full()
        .flex_shrink_0()
        .p(px(6.0))
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .child(row)
}
