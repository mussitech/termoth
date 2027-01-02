//! The segmented control: a recessed track of options, one of them on.

use std::rc::Rc;

use gpui::{
    Div, ElementId, InteractiveElement, MouseButton, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::{UiCallback, caption_font, chrome_hairline, srgb};

/// The track the segments sit in; its border shows keyboard focus.
pub(crate) fn segmented_track(theme: &TermothTheme, focused: bool) -> Div {
    div()
        .h(px(26.0))
        .p(px(2.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .rounded(px(6.0))
        .bg(srgb(0x14, 0x15, 0x17))
        .border_1()
        .border_color(if focused {
            theme.colors.asa
        } else {
            chrome_hairline(theme)
        })
}

/// One option. The caller says what a press on it does.
pub(crate) fn segment(
    theme: &TermothTheme,
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    let hover_fg = theme.colors.texto;
    let el = div()
        .id(id)
        .h(px(22.0))
        .px(px(10.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .font(caption_font(theme).0)
        .text_size(px(11.5))
        .line_height(px(14.0))
        .cursor_pointer()
        .child(title.into());
    if active {
        el.bg(theme.colors.grafite).text_color(theme.colors.papel)
    } else {
        // Only the chosen one is filled: a pointed one brightens its text.
        el.text_color(theme.colors.apagado)
            .hover(move |s| s.text_color(hover_fg))
    }
}

/// A track of one segment per `(title, on, command)`; a press asks for its command.
pub(crate) fn segmented_choices<C: Clone + 'static>(
    theme: &TermothTheme,
    focused: bool,
    id: &'static str,
    choices: impl IntoIterator<Item = (SharedString, bool, C)>,
    on_command: &UiCallback<C>,
) -> Div {
    choices.into_iter().enumerate().fold(
        segmented_track(theme, focused),
        |track, (index, (title, active, command))| {
            let on_command = Rc::clone(on_command);
            track.child(
                segment(theme, (id, index), title, active)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_command(command.clone(), window, cx);
                    }),
            )
        },
    )
}
