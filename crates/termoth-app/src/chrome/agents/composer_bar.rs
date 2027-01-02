//! The message box docked under the page.

use std::rc::Rc;

use gpui::{
    Div, FontWeight, InteractiveElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};
use termoth_ui::{TermothTheme, mono_font};

use super::{AgentViewActions, AgentViewModel, AgentsPage, NARROW_PX, PAGE_MAX_PX};
use crate::chrome::{caption_font, chrome_hairline, mono_metric_font};

/// The message box under the page, `width` wide: the pane it goes to, the draft and `Send`.
pub(super) fn composer_bar(
    theme: &TermothTheme,
    model: &AgentViewModel,
    width: f32,
    actions: &AgentViewActions,
) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let input_font = mono_font(FontWeight::NORMAL);

    let narrow = width < NARROW_PX;
    let has_target = model.composer_target_pane.is_some();
    let input_enabled = has_target && model.daemon_connected && model.redactor_available;
    let send_hover_bg = theme.colors.dobra;

    let target_chip = match model.composer_target_label.as_ref() {
        Some(label) => div()
            .max_w(if narrow { px(96.0) } else { px(170.0) })
            .h(px(32.0))
            .px(px(7.0))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .rounded(px(8.0))
            .bg(theme.colors.noite)
            .border_1()
            .border_color(chrome_hairline(theme))
            .font(metric_font.clone())
            .text_size(px(11.0))
            .line_height(px(14.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme.colors.asa)
                    .child("→"),
            )
            .child(
                div()
                    .truncate()
                    .text_color(theme.colors.texto)
                    .child(label.clone()),
            ),
        None => div()
            .h(px(32.0))
            .px(px(7.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .rounded(px(8.0))
            .bg(theme.colors.noite)
            .border_1()
            .border_color(chrome_hairline(theme))
            .font(metric_font)
            .text_size(px(11.0))
            .line_height(px(14.0))
            .text_color(theme.colors.apagado)
            .child("No active pane"),
    };

    let caret = div()
        .w(px(1.5))
        .h(px(13.0))
        .flex_shrink_0()
        .rounded(px(1.0))
        .bg(theme.colors.asa);

    let placeholder: SharedString = if !model.redactor_available {
        SharedString::from("Composer unavailable (redactor offline)")
    } else if !model.daemon_connected {
        SharedString::from("Daemon disconnected — composer unavailable")
    } else if let Some(label) = model.composer_target_label.as_ref() {
        SharedString::from(format!("Send command or reply to {label}… (Enter to send)"))
    } else {
        SharedString::from("Open a terminal pane to send commands…")
    };

    let input_inner = if model.composer_draft.is_empty() {
        let mut row = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(3.0))
            .overflow_hidden();
        if model.composer_focused && input_enabled {
            row = row.child(caret);
        }
        row.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .font(input_font)
                .text_size(px(12.5))
                .line_height(px(16.0))
                .text_color(theme.colors.apagado)
                .child(placeholder),
        )
    } else {
        let mut row = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .font(input_font)
                    .text_size(px(12.5))
                    .line_height(px(16.0))
                    .text_color(theme.colors.papel)
                    .child(model.composer_draft.clone()),
            );
        if model.composer_focused && input_enabled {
            row = row.child(caret.ml(px(1.0)));
        }
        row
    };

    let mut input_box = div()
        .id("agent-view-composer-input")
        .flex_1()
        .min_w(px(0.0))
        .h(px(32.0))
        .px(px(10.0))
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(8.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(if model.composer_focused && input_enabled {
            theme.colors.asa
        } else {
            chrome_hairline(theme)
        })
        .overflow_hidden()
        .child(input_inner);

    if input_enabled {
        let on_focus = Rc::clone(&actions.on_focus_composer);
        input_box =
            input_box
                .cursor_text()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_focus(window, cx);
                });
    } else {
        let on_blur_disabled = Rc::clone(&actions.on_blur_composer);
        input_box = input_box.on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_disabled(window, cx);
        });
    }

    let mut send_btn = div()
        .id("agent-view-composer-send")
        .w(px(72.0))
        .h(px(32.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .border_1()
        .font(cap_font.clone())
        .text_size(cap_size)
        .line_height(cap_lh)
        .child("Send ↵");

    if model.composer_can_send
        && let Some(target_pane) = model.composer_target_pane
    {
        let on_send = Rc::clone(&actions.on_send_composer);
        send_btn = send_btn
            .bg(theme.colors.dobra.alpha(0.82))
            .border_color(theme.colors.asa.alpha(0.55))
            .text_color(theme.colors.papel)
            .cursor_pointer()
            .hover(move |s| s.bg(send_hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_send(target_pane, window, cx);
            });
    } else {
        let on_blur_send = Rc::clone(&actions.on_blur_composer);
        send_btn = send_btn
            .bg(theme.colors.noite)
            .border_color(chrome_hairline(theme))
            .text_color(theme.colors.apagado.alpha(0.55))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_blur_send(window, cx);
            });
    }

    let on_blur_bar = Rc::clone(&actions.on_blur_composer);
    let line = div()
        .w_full()
        .max_w(px(PAGE_MAX_PX))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex_shrink_0()
                .font(mono_font(FontWeight::SEMIBOLD))
                .text_size(px(13.0))
                .line_height(px(16.0))
                .text_color(if model.composer_focused && input_enabled {
                    theme.colors.asa
                } else {
                    theme.colors.apagado
                })
                .child("❯"),
        )
        // A narrow bar names the target in the box alone, except on a terminal's page, which
        // has to keep saying where it sends.
        .children(
            (!narrow
                || model.composer_target_label.is_none()
                || matches!(model.page, AgentsPage::Agent(_)))
            .then_some(target_chip),
        )
        .child(input_box)
        .child(send_btn);
    let bar = div()
        .w_full()
        .h(px(52.0))
        .px(px(if narrow { 16.0 } else { 32.0 }))
        .flex_shrink_0()
        .flex()
        .justify_center()
        .items_center()
        .bg(theme.colors.carvao)
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_bar(window, cx);
        })
        .child(line);

    if let Some(notice) = model.composer_notice.as_ref() {
        div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(4.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .bg(theme.colors.cursor.alpha(0.12))
                    .border_t_1()
                    .border_color(theme.colors.cursor.alpha(0.36))
                    .child(
                        div()
                            .w(px(5.0))
                            .h(px(5.0))
                            .flex_shrink_0()
                            .rounded(theme.geometry.radius_pill)
                            .bg(theme.colors.cursor),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .font(cap_font)
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .text_color(theme.colors.cursor)
                            .child(notice.clone()),
                    ),
            )
            .child(bar)
    } else {
        bar
    }
}
