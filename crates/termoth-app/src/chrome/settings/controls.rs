//! The controls of a setting's row.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Stateful, StatefulInteractiveElement, Styled, div, ease_out_quint,
    px,
};
use termoth_ui::{TermothTheme, terminal_font};

use super::registry::Setting;
use super::row::row_button;
use super::{RowState, SettingsCommand};
use crate::chrome::segmented::segmented_choices;
use crate::chrome::{
    UiCallback, caption_font, mono_metric_font, overlay_hairline, text_tooltip, ui_body_font,
};

const LIST_ROW_HEIGHT: f32 = 28.0;
/// What a list adds to its rows: the ring, the hairline and the padding, above and below.
const LIST_CHROME: f32 = 8.0;

/// A detail line reads at 4.5:1 or more, also on the tint of the chosen option.
fn detail_color(theme: &TermothTheme, chosen: bool) -> Hsla {
    if chosen {
        theme.colors.texto
    } else {
        theme.colors.apagado
    }
}

/// A border that is always there, so that focus moves nothing.
fn focus_ring(theme: &TermothTheme, focused: bool) -> Div {
    div().border_1().rounded(px(8.0)).border_color(if focused {
        theme.colors.asa
    } else {
        theme.colors.asa.alpha(0.0)
    })
}

/// Makes `element` ask for `command` when pressed.
pub(super) fn asks(
    element: Stateful<Div>,
    command: SettingsCommand,
    on_command: &UiCallback<SettingsCommand>,
) -> Stateful<Div> {
    let on_command = Rc::clone(on_command);
    element
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_command(command.clone(), window, cx);
        })
}

pub(super) fn switch(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    let on = state.selected == Some(1);
    let mut button = row_button(theme, setting.key, if on { "On" } else { "Off" }, on);
    let other = state.options.get(usize::from(!on));
    if let Some(command) = other.and_then(|option| option.command.clone()) {
        button = asks(button, command, on_command);
    }
    focus_ring(theme, focused).p(px(1.0)).child(button)
}

pub(super) fn segmented(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    segmented_choices(
        theme,
        focused,
        setting.key,
        state
            .options
            .iter()
            .enumerate()
            .filter_map(|(index, option)| {
                let command = option.command.clone()?;
                Some((option.label.clone(), state.selected == Some(index), command))
            }),
        on_command,
    )
}

/// A few choices one under the other, each with what it does in full.
pub(super) fn choices(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let hover_bg = theme.colors.papel.alpha(0.06);
    let lines = state.options.iter().enumerate().map(|(index, option)| {
        let chosen = state.selected == Some(index);
        let mark = div()
            .w(px(12.0))
            .h(px(12.0))
            .mt(px(3.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.geometry.radius_pill)
            .border_1()
            .border_color(if chosen {
                theme.colors.asa
            } else {
                theme.colors.apagado
            })
            .children(chosen.then(|| {
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .rounded(theme.geometry.radius_pill)
                    .bg(theme.colors.asa)
            }));
        let text = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(body_size)
                    .line_height(body_lh)
                    .text_color(theme.colors.papel)
                    .child(option.label.clone()),
            )
            .children(option.detail.clone().map(|detail| {
                div()
                    .text_size(px(12.0))
                    .line_height(px(16.0))
                    .text_color(detail_color(theme, chosen))
                    .child(detail)
            }));
        let line = div()
            .id((setting.key, index))
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(8.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(if focused && state.highlighted == Some(index) {
                theme.colors.asa
            } else {
                theme.colors.asa.alpha(0.0)
            })
            .font(body_font.clone())
            .cursor_pointer()
            .child(mark)
            .child(text);
        let line = if chosen {
            line.bg(theme.colors.dobra.alpha(0.55))
        } else {
            line.hover(move |s| s.bg(hover_bg))
        };
        match option.command.clone() {
            Some(command) => asks(line, command, on_command),
            None => line,
        }
    });
    focus_ring(theme, focused)
        .w_full()
        .p(px(2.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(lines)
}

/// `−`, the value, `+`. A step with no command is drawn faded.
pub(super) fn stepper(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    let parts = state.options.iter().enumerate().map(|(index, option)| {
        if state.selected == Some(index) {
            return div()
                .w(px(44.0))
                .flex()
                .justify_center()
                .font(metric_font.clone())
                .text_size(metric_size)
                .line_height(metric_lh)
                .text_color(theme.colors.texto)
                .child(option.label.clone())
                .into_any_element();
        }
        let button = div()
            .id((setting.key, index))
            .w(px(26.0))
            .h(px(26.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .bg(theme.colors.grafite)
            .border_1()
            .border_color(overlay_hairline(theme))
            .text_color(theme.colors.texto)
            .child(option.label.clone());
        match option.command.clone() {
            Some(command) => {
                let hover_bg = theme.colors.papel.alpha(0.10);
                asks(
                    button.cursor_pointer().hover(move |s| s.bg(hover_bg)),
                    command,
                    on_command,
                )
                .into_any_element()
            }
            None => button.opacity(0.4).into_any_element(),
        }
    });
    focus_ring(theme, focused)
        .p(px(2.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .children(parts)
}

/// A list to pick one line from, a few lines tall and scrolling inside.
pub(super) fn select_list(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let hover_bg = theme.colors.papel.alpha(0.06);

    let lines = state.options.iter().enumerate().map(|(index, option)| {
        let font = if option.own_font {
            terminal_font(option.label.clone(), FontWeight::NORMAL)
        } else {
            body_font.clone()
        };
        let mut line = div()
            .id((setting.key, index))
            .w_full()
            .h(px(LIST_ROW_HEIGHT))
            .flex_shrink_0()
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .rounded(px(5.0))
            .cursor_pointer()
            .child(
                div()
                    .flex_shrink_0()
                    .max_w_full()
                    .truncate()
                    .font(font)
                    .text_size(body_size)
                    .line_height(body_lh)
                    .text_color(theme.colors.papel)
                    .child(option.label.clone()),
            );
        if let Some(detail) = option.detail.clone() {
            // A path may be cut; the tooltip has all of it.
            if !option.own_font {
                line = line.tooltip(text_tooltip(theme, vec![detail.clone()]));
            }
            line = line.child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .font(cap_font.clone())
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(detail_color(theme, state.selected == Some(index)))
                    .child(detail),
            );
        }
        let line = if state.selected == Some(index) {
            line.bg(theme.colors.dobra.alpha(0.55))
        } else {
            line.hover(move |s| s.bg(hover_bg))
        };
        match option.command.clone() {
            Some(command) => asks(line, command, on_command),
            None => line,
        }
    });

    let scroll = state.list_scroll.clone().unwrap_or_default();
    let mut list = div()
        .id(setting.key)
        .track_scroll(&scroll)
        .size_full()
        .overflow_y_scroll()
        .p(px(2.0))
        .flex()
        .flex_col()
        .children(lines);
    if let Some(loading) = state.loading.clone() {
        list = list.child(
            div()
                .h(px(LIST_ROW_HEIGHT))
                .flex_shrink_0()
                .px(px(8.0))
                .flex()
                .items_center()
                .font(body_font)
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(theme.colors.apagado)
                .child(loading),
        );
    }
    let list: AnyElement = if state.loading.is_some() || theme.source.reduced_motion {
        list.into_any_element()
    } else {
        list.with_animation(
            setting.key,
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            |list, t| list.opacity(t.clamp(0.0, 1.0)),
        )
        .into_any_element()
    };

    // Keeps a wheel over a list that can scroll from also scrolling the page behind it.
    focus_ring(theme, focused)
        .w_full()
        .h(px(LIST_ROW_HEIGHT * state.list_rows as f32 + LIST_CHROME))
        .bg(theme.colors.noite)
        .on_scroll(move |_, _, cx| {
            if scroll.max_offset().y > px(0.0) {
                cx.stop_propagation();
            }
        })
        .child(
            div()
                .size_full()
                .rounded(px(7.0))
                .border_1()
                .border_color(overlay_hairline(theme))
                .child(list),
        )
}
