//! The corner card that says a question between agents needs the person. It only goes there or away:
//! its text is an agent's, so nothing here answers or approves.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, ease_out_quint, px,
    relative,
};
use termoth_ui::TermothTheme;

use crate::chrome::steady_press::steady_press;
use crate::chrome::{UiAction, ui_label_font};

/// Set, so that the card can be kept off the line being typed and nothing in it moves.
pub const MTHOP_NOTICE_HEIGHT_PX: f32 = 112.0;
pub const MTHOP_NOTICE_WIDTH_PX: f32 = 320.0;
/// The room between the card and what is around it.
pub const MTHOP_NOTICE_GAP_PX: f32 = 8.0;

/// Under the names.
#[derive(Debug)]
pub enum MthopNoticeWords {
    /// The first line of the one question.
    Quoted(SharedString),
    /// How many share the card with the one named.
    More(SharedString),
}

#[derive(Debug)]
pub struct MthopNoticeModel {
    /// How many questions the card holds, when more than one.
    pub count: Option<SharedString>,
    pub asker: SharedString,
    pub asked: SharedString,
    pub words: MthopNoticeWords,
    /// Why the person is needed.
    pub why: SharedString,
    /// Of the card's top edge in the window.
    pub top: f32,
    pub width: f32,
    /// Each names the card and what the button does, for [`steady_press`].
    pub open_id: SharedString,
    pub close_id: SharedString,
    /// Changes each time the card appears, so that it fades in then and only then.
    pub serial: u64,
}

fn button(
    theme: &TermothTheme,
    id: SharedString,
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
        .border_1()
        .border_color(theme.colors.asa.alpha(0.0))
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
        // The card comes by itself: a click meant for what is under it must not count.
        .child(steady_press())
}

/// A name an agent chose, boxed and cut on its own so that it cannot pass for the app's words.
fn name(theme: &TermothTheme, name: SharedString) -> Div {
    div()
        .min_w(px(0.0))
        .max_w(relative(0.4))
        .px(px(4.0))
        .truncate()
        .rounded(theme.geometry.radius_control)
        .bg(theme.colors.linha)
        .text_color(theme.colors.texto)
        .child(name)
}

fn words(theme: &TermothTheme, words: MthopNoticeWords) -> Div {
    let row = div()
        .w_full()
        .flex()
        .items_center()
        .text_color(theme.colors.apagado);
    match words {
        // Empty quotes would say nothing.
        MthopNoticeWords::Quoted(line) if line.trim().is_empty() => {
            row.child("No text in the question")
        }
        MthopNoticeWords::Quoted(line) => row
            .child(div().flex_shrink_0().child("\u{201c}"))
            .child(div().min_w(px(0.0)).truncate().child(line))
            .child(div().flex_shrink_0().child("\u{201d}")),
        MthopNoticeWords::More(more) => row.child(more),
    }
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
                        .flex_shrink_0()
                        .text_color(theme.colors.papel)
                        .child("Between agents"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_color(theme.colors.apagado)
                        .children(model.count),
                )
                .child(button(theme, model.close_id, "\u{d7}", on_close)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(name(theme, model.asker))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(theme.colors.apagado)
                        .child("asks"),
                )
                .child(name(theme, model.asked)),
        )
        .child(words(theme, model.words))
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
                    model.open_id,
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
