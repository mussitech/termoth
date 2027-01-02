//! The controls of a setting's row: switch, segments and stepper.

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, Div, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, Stateful, StatefulInteractiveElement,
    Styled, div, ease_out_quint, point, px,
};
use termoth_ui::{TermothTheme, icon, icon_svg, ui_font};

use super::registry::Setting;
use super::{RowState, SettingsCommand};
use crate::chrome::{UiCallback, chrome_hairline};

/// A detail line reads at 4.5:1 or more, also on the surface of the chosen option.
pub(super) fn detail_color(theme: &TermothTheme, chosen: bool) -> Hsla {
    if chosen {
        theme.colors.texto
    } else {
        theme.colors.apagado
    }
}

/// A ring that is always there, so that focus moves nothing. It lies over the edge and takes no
/// room, so that every control ends on the card's own line.
pub(super) fn focus_ring(theme: &TermothTheme, focused: bool, radius: f32) -> Div {
    let ring = div()
        .absolute()
        .top(px(-2.0))
        .left(px(-2.0))
        .right(px(-2.0))
        .bottom(px(-2.0))
        .border_1()
        .rounded(px(radius + 2.0))
        .border_color(if focused {
            theme.colors.asa
        } else {
            theme.colors.asa.alpha(0.0)
        });
    div().relative().flex().justify_end().child(ring)
}

/// The recessed track segments and steps sit in.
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
    wrap: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    let hover_fg = theme.colors.papel;
    let segments = state.options.iter().enumerate().map(|(index, option)| {
        let segment = div()
            .id((setting.key, index))
            .flex_auto()
            .h(px(30.0))
            // A track that may wrap is a narrow one: the labels sit closer to stay on a line.
            .px(px(if wrap { 7.0 } else { 13.0 }))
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
            // Hover stays registered, so gpui forgets the pointer once it leaves (see nav.rs).
            raised(theme, segment).hover(move |s| s.text_color(hover_fg))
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
    focus_ring(theme, focused, 10.0)
        .min_w(px(0.0))
        .max_w_full()
        .child(
            track(theme)
                .min_w(px(236.0))
                .max_w_full()
                .flex()
                .flex_row()
                // A narrow window takes a second line over a cut label.
                .when(wrap, Div::flex_wrap)
                .children(segments),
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
            .child(icon_svg(
                if index == 0 { icon::MINUS } else { icon::PLUS },
                15.0,
                theme.colors.papel,
            ));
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
