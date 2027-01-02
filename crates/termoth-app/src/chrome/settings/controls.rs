//! The controls of a setting's row: switch, segments, choices and stepper.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, Div, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, Stateful, StatefulInteractiveElement,
    Styled, div, ease_out_quint, point, px,
};
use termoth_ui::{TermothTheme, ui_font};

use super::registry::Setting;
use super::{RowState, SettingsCommand};
use crate::chrome::{UiCallback, chrome_hairline, overlay_hairline, ui_body_font};

/// A detail line reads at 4.5:1 or more, also on the surface of the chosen option.
pub(super) fn detail_color(theme: &TermothTheme, chosen: bool) -> Hsla {
    if chosen {
        theme.colors.texto
    } else {
        theme.colors.apagado
    }
}

/// A ring that is always there, so that focus moves nothing.
pub(super) fn focus_ring(theme: &TermothTheme, focused: bool, radius: f32) -> Div {
    div()
        .p(px(1.0))
        .border_1()
        .rounded(px(radius + 2.0))
        .border_color(if focused {
            theme.colors.asa
        } else {
            theme.colors.asa.alpha(0.0)
        })
}

/// The recessed track segments, steps and choices sit in.
fn track(theme: &TermothTheme) -> Div {
    div()
        .p(px(3.0))
        .rounded(px(10.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(chrome_hairline(theme))
}

/// The neutral surface of what is chosen in a track.
fn raised<E: Styled>(theme: &TermothTheme, element: E) -> E {
    element
        .bg(theme.colors.linha.alpha(0.8))
        .text_color(theme.colors.papel)
        .shadow(vec![BoxShadow {
            color: gpui::black().alpha(0.25),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
            inset: false,
        }])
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
    const TRAVEL: f32 = 16.0;
    let on = state.selected == Some(1);
    let thumb = div()
        .w(px(16.0))
        .h(px(16.0))
        .flex_shrink_0()
        .rounded(theme.geometry.radius_pill)
        .bg(if on {
            theme.colors.noite
        } else {
            theme.colors.papel
        })
        .shadow(vec![BoxShadow {
            color: gpui::black().alpha(0.3),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
            inset: false,
        }]);
    let at = if on { TRAVEL } else { 0.0 };
    let thumb: AnyElement = match state.moved {
        Some(times) if !theme.source.reduced_motion => thumb
            .with_animation(
                SharedString::from(format!("{}-{times}", setting.key)),
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                move |thumb, t| thumb.ml(px(if on { TRAVEL * t } else { TRAVEL * (1.0 - t) })),
            )
            .into_any_element(),
        _ => thumb.ml(px(at)).into_any_element(),
    };
    let mut track = div()
        .id(setting.key)
        .w(px(36.0))
        .h(px(20.0))
        .p(px(2.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .rounded(theme.geometry.radius_pill)
        .bg(if on {
            theme.colors.asa
        } else {
            theme.colors.papel.alpha(0.13)
        })
        .cursor_pointer()
        .child(thumb);
    let other = state.options.get(usize::from(!on));
    if let Some(command) = other.and_then(|option| option.command.clone()) {
        track = asks(track, command, on_command);
    }
    focus_ring(theme, focused, 10.0).child(track)
}

pub(super) fn segmented(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    let hover_fg = theme.colors.papel;
    let segments = state.options.iter().enumerate().map(|(index, option)| {
        let segment = div()
            .id((setting.key, index))
            .flex_auto()
            .h(px(30.0))
            .px(px(13.0))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .rounded(px(8.0))
            .font(ui_font(FontWeight::MEDIUM, true))
            .text_size(px(12.5))
            .line_height(px(16.0))
            .cursor_pointer()
            .child(option.label.clone());
        let segment = if state.selected == Some(index) {
            raised(theme, segment)
        } else {
            segment
                .text_color(theme.colors.apagado)
                .hover(move |s| s.text_color(hover_fg))
        };
        match option.command.clone() {
            Some(command) => asks(segment, command, on_command),
            None => segment,
        }
    });
    focus_ring(theme, focused, 10.0).max_w_full().child(
        track(theme)
            .min_w(px(236.0))
            .max_w_full()
            .flex()
            .flex_row()
            .children(segments),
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
    let hover_bg = theme.colors.papel.alpha(0.04);
    let lines = state.options.iter().enumerate().map(|(index, option)| {
        let chosen = state.selected == Some(index);
        let mark = div()
            .w(px(14.0))
            .h(px(14.0))
            .mt(px(2.0))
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
                    .font(ui_font(FontWeight::MEDIUM, false))
                    .text_size(body_size)
                    .line_height(body_lh)
                    .text_color(theme.colors.papel)
                    .child(option.label.clone()),
            )
            .children(option.detail.clone().map(|detail| {
                div()
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(detail_color(theme, chosen))
                    .child(detail)
            }));
        let line = div()
            .id((setting.key, index))
            .w_full()
            .px(px(10.0))
            .py(px(8.0))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(if focused && state.highlighted == Some(index) {
                theme.colors.asa
            } else if chosen {
                overlay_hairline(theme)
            } else {
                theme.colors.asa.alpha(0.0)
            })
            .font(body_font.clone())
            .cursor_pointer()
            .child(mark)
            .child(text);
        let line = if chosen {
            raised(theme, line)
        } else {
            line.hover(move |s| s.bg(hover_bg))
        };
        match option.command.clone() {
            Some(command) => asks(line, command, on_command),
            None => line,
        }
    });
    focus_ring(theme, focused, 10.0).w_full().child(
        track(theme)
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(lines),
    )
}

/// `−`, the value, `+`. A step with no command is drawn faded.
pub(super) fn stepper(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    let parts = state.options.iter().enumerate().map(|(index, option)| {
        if state.selected == Some(index) {
            return div()
                .w(px(46.0))
                .flex()
                .justify_center()
                .font(ui_font(FontWeight::MEDIUM, true))
                .text_size(px(13.0))
                .line_height(px(16.0))
                .text_color(theme.colors.papel)
                .child(option.label.clone())
                .into_any_element();
        }
        let button = div()
            .id((setting.key, index))
            .w(px(34.0))
            .h(px(30.0))
            .text_color(theme.colors.papel)
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .text_size(px(15.0))
            .line_height(px(18.0))
            .child(option.label.clone());
        match option.command.clone() {
            Some(command) => {
                let hover_bg = theme.colors.linha.alpha(0.8);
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
    focus_ring(theme, focused, 10.0).child(
        track(theme)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .children(parts),
    )
}
