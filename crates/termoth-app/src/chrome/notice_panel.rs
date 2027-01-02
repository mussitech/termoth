//! The footer's notices whole, over the terminal, and the `\u{d7}` that both places use.

use std::rc::Rc;

use gpui::{
    AnyElement, Hsla, InteractiveElement, IntoElement, ParentElement, ScrollHandle, SharedString,
    Size, StatefulInteractiveElement, Styled, div, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::context_menu::{popover_card, popover_scrim};
use crate::chrome::footer::{DismissAction, Notice, NoticeKind};
use crate::chrome::steady_press::steady_press;
use crate::chrome::{UiAction, ui_body_font};

const PANEL_WIDTH_PX: f32 = 480.0;
const PANEL_GAP_PX: f32 = 8.0;

#[must_use]
pub fn notice_color(theme: &TermothTheme, kind: NoticeKind) -> Hsla {
    match kind {
        NoticeKind::Error => theme.colors.erro,
        NoticeKind::Information => theme.colors.papel,
    }
}

/// The `\u{d7}` of one notice. Its id names the notice, so that a press made on another one never
/// counts for it: not one still held when this one arrived, nor the second of a double click.
pub fn dismiss_button(
    theme: &TermothTheme,
    place: &str,
    notice: &Notice,
    on_dismiss: &DismissAction,
) -> impl IntoElement {
    let id = SharedString::from(format!("{place}-{:?}-{}", notice.slot, notice.text));
    let on_dismiss = Rc::clone(on_dismiss);
    let notice = notice.clone();
    let hover = theme.colors.papel;
    div()
        .id(id)
        .flex_shrink_0()
        .px(px(4.0))
        .border_1()
        .border_color(theme.colors.papel.alpha(0.0))
        .cursor_pointer()
        .hover(move |style| style.text_color(hover))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss(&notice, window, cx);
        })
        .child("\u{d7}")
        .child(steady_press())
}

#[derive(Debug)]
pub struct NoticePanelModel<'a> {
    pub notices: &'a [Notice],
    /// The one the keys are on.
    pub focused: Option<&'a Notice>,
    pub viewport: Size<gpui::Pixels>,
}

#[must_use]
pub fn render_notice_panel(
    theme: &TermothTheme,
    model: &NoticePanelModel<'_>,
    scroll: &ScrollHandle,
    on_dismiss: &DismissAction,
    on_close: &UiAction,
) -> AnyElement {
    let (font, size, line_height) = ui_body_font(theme);
    let viewport_width = f32::from(model.viewport.width);
    let footer = f32::from(theme.geometry.footer_height);
    let width = PANEL_WIDTH_PX.min(viewport_width - 2.0 * PANEL_GAP_PX);
    // Under the titlebar, however many wait.
    let height = f32::from(model.viewport.height) - footer - 64.0;
    let rows = model.notices.iter().map(|notice| {
        let focused = model.focused == Some(notice);
        div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(8.0))
            .p(px(8.0))
            .rounded(theme.geometry.radius_control)
            .border_1()
            .border_color(theme.colors.papel.alpha(if focused { 0.28 } else { 0.0 }))
            .text_color(notice_color(theme, notice.kind))
            .child(div().flex_1().min_w(px(0.0)).child(notice.text.clone()))
            .child(dismiss_button(
                theme,
                "panel-notice-dismiss",
                notice,
                on_dismiss,
            ))
    });
    let card = popover_card(theme, "termoth-notice-panel")
        .left(px(PANEL_GAP_PX))
        .bottom(px(footer + PANEL_GAP_PX))
        .w(px(width))
        .max_h(px(height))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .font(font)
        .text_size(size)
        .line_height(line_height)
        .children(rows);
    // The second click of a double click on a `\u{d7}` can land outside the panel, which shrank.
    popover_scrim(card, on_close, true)
}
