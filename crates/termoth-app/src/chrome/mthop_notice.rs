//! The corner card that says a question between agents needs the person. It only goes there or away:
//! its text is an agent's, so nothing here answers or approves.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, ease_out_quint, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::{UiAction, ui_label_font};

/// Set, so that the card can be kept off the line being typed and nothing in it moves.
pub const MTHOP_NOTICE_HEIGHT_PX: f32 = 96.0;
pub const MTHOP_NOTICE_WIDTH_PX: f32 = 320.0;
/// The room between the card and what is around it.
pub const MTHOP_NOTICE_GAP_PX: f32 = 8.0;

#[derive(Debug)]
pub struct MthopNoticeModel {
    pub heading: SharedString,
    pub words: SharedString,
    /// Why the person is needed.
    pub why: SharedString,
    /// Of the card's top edge in the window.
    pub top: f32,
    pub width: f32,
    /// Changes each time the card appears, so that it fades in then and only then.
    pub serial: u64,
}

fn button(
    theme: &TermothTheme,
    id: &'static str,
    label: &'static str,
    action: &UiAction,
) -> impl IntoElement {
    let action = Rc::clone(action);
    let hover = theme.colors.asa.alpha(0.24);
    div()
        .id(id)
        .h(px(24.0))
        .min_w(px(24.0))
        .flex_shrink_0()
        .px(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.geometry.radius_control)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        // The keyboard stays where it is.
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            action(window, cx);
        })
        .child(label)
}

#[must_use]
pub fn render_mthop_notice(
    theme: &TermothTheme,
    model: MthopNoticeModel,
    on_open: &UiAction,
    on_close: &UiAction,
) -> AnyElement {
    let (font, size, line_height) = ui_label_font(theme);
    let card = div()
        .id("mthop-notice")
        .absolute()
        .occlude()
        .top(px(model.top))
        .right(px(MTHOP_NOTICE_GAP_PX))
        .w(px(model.width))
        .h(px(MTHOP_NOTICE_HEIGHT_PX))
        .p(px(10.0))
        .flex()
        .flex_col()
        .justify_between()
        .overflow_hidden()
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(theme.colors.linha)
        .rounded(theme.geometry.radius_overlay)
        .shadow(theme.overlay_shadows())
        .font(font)
        .text_size(size)
        .line_height(line_height)
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(theme.colors.papel)
                        .child(model.heading),
                )
                .child(button(theme, "mthop-notice-close", "\u{d7}", on_close)),
        )
        .child(
            div()
                .w_full()
                .truncate()
                .text_color(theme.colors.apagado)
                .child(model.words),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(theme.colors.texto)
                        .child(model.why),
                )
                .child(div().text_color(theme.colors.asa).child(button(
                    theme,
                    "mthop-notice-open",
                    "Go and see",
                    on_open,
                ))),
        );
    if theme.source.reduced_motion {
        return card.into_any_element();
    }
    card.with_animation(
        ("mthop-notice-in", model.serial),
        Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
        |el, t| el.opacity(t),
    )
    .into_any_element()
}
