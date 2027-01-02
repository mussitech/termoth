//! Choosing one from a list: a closed field with the value, and the list floating over the page.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Anchor, Animation, AnimationExt, AnyElement, Bounds, Div, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, ScrollHandle, Stateful,
    StatefulInteractiveElement, Styled, anchored, canvas, deferred, div, ease_out_quint, px,
};
use termoth_ui::{TermothTheme, mono_font, terminal_font, ui_font};

use super::controls::{asks, detail_color, focus_ring};
use super::registry::Setting;
use super::{RowState, SettingOption, SettingsActions};
use crate::chrome::{chrome_hairline, overlay_hairline, text_tooltip};

const WIDTH: f32 = 232.0;
const LIST_WIDTH: f32 = 292.0;
const LINE_HEIGHT: f32 = 34.0;
/// Lines the list shows before it scrolls.
const LINES: f32 = 7.0;

fn label_font(option: &SettingOption) -> gpui::Font {
    if option.own_font {
        terminal_font(option.label.clone(), FontWeight::NORMAL)
    } else {
        ui_font(FontWeight::NORMAL, false)
    }
}

fn line(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    index: usize,
    option: &SettingOption,
    actions: &SettingsActions,
) -> Stateful<Div> {
    let chosen = state.selected == Some(index);
    let pointed = state.highlighted.or(state.selected) == Some(index);
    let hover_bg = theme.colors.papel.alpha(0.06);
    let mark = div()
        .w(px(14.0))
        .flex_shrink_0()
        .font(mono_font(FontWeight::NORMAL))
        .text_size(px(11.0))
        .text_color(theme.colors.luz)
        .children(chosen.then_some("\u{f00c}"));
    let mut line = div()
        .id((setting.key, index))
        .w_full()
        .h(px(LINE_HEIGHT))
        .flex_shrink_0()
        .px(px(10.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .rounded(px(8.0))
        .cursor_pointer()
        .child(
            div()
                .flex_1()
                .flex_shrink_0()
                .truncate()
                .font(label_font(option))
                .text_size(px(13.0))
                .line_height(px(18.0))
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
                .font(mono_font(FontWeight::NORMAL))
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(detail_color(theme, pointed))
                .child(detail),
        );
    }
    // After the detail, in a column of its own, so that choosing moves nothing.
    line = line.child(mark);
    let line = if pointed {
        line.bg(theme.colors.papel.alpha(0.09))
    } else {
        line.hover(move |s| s.bg(hover_bg))
    };
    match option.command.clone() {
        Some(command) => asks(line, command, &actions.on_command),
        None => line,
    }
}

fn list(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    field: Rc<std::cell::Cell<Bounds<Pixels>>>,
    actions: &SettingsActions,
) -> AnyElement {
    let scroll: ScrollHandle = state.list_scroll.clone().unwrap_or_default();
    let mut lines = div()
        .id(setting.key)
        .track_scroll(&scroll)
        .w_full()
        .max_h(px(LINE_HEIGHT * LINES))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .children(
            state
                .options
                .iter()
                .enumerate()
                .map(|(index, option)| line(theme, setting, state, index, option, actions)),
        );
    if let Some(loading) = state.loading.clone() {
        lines = lines.child(
            div()
                .h(px(LINE_HEIGHT))
                .flex_shrink_0()
                .px(px(8.0))
                .flex()
                .items_center()
                .font(ui_font(FontWeight::NORMAL, false))
                .text_size(px(12.0))
                .text_color(theme.colors.apagado)
                .child(loading),
        );
    }
    let on_list = Rc::clone(&actions.on_list);
    let floating = div()
        .w(px(LIST_WIDTH))
        .p(px(6.0))
        .rounded(px(14.0))
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .shadow(theme.overlay_shadows())
        // Nothing under it takes the pointer or the wheel.
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down_out(move |event, window, cx| {
            // A press on the field closes the list by itself.
            if !field.get().contains(&event.position) {
                on_list(None, window, cx);
            }
        })
        .child(lines);
    if theme.source.reduced_motion {
        return floating.into_any_element();
    }
    floating
        .with_animation(
            setting.key,
            Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
            |list, t| {
                list.relative()
                    .top(px(-6.0 * (1.0 - t)))
                    .opacity(t.clamp(0.0, 1.0))
            },
        )
        .into_any_element()
}

pub(super) fn dropdown(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    actions: &SettingsActions,
) -> Div {
    // A missing choice shows what is used in its place: the first line.
    let shown = state
        .selected
        .and_then(|at| state.options.get(at))
        .or_else(|| state.options.first());
    let field = Rc::new(std::cell::Cell::new(Bounds::default()));
    let measure = {
        let field = Rc::clone(&field);
        canvas(move |bounds, _, _| field.set(bounds), |_, (), _, _| {})
            .absolute()
            .size_full()
    };
    let on_list = Rc::clone(&actions.on_list);
    let next = (!state.open).then_some(setting.id);
    let hover_border = theme.colors.papel.alpha(0.16);
    let button = div()
        .id((setting.key, usize::MAX - 1))
        .relative()
        .w(px(WIDTH))
        .max_w_full()
        .h(px(36.0))
        .px(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .rounded(px(8.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(chrome_hairline(theme))
        .hover(move |s| s.border_color(hover_border))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_list(next, window, cx);
        })
        .child(measure)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .font(shown.map_or_else(|| ui_font(FontWeight::NORMAL, false), label_font))
                .text_size(px(13.0))
                .line_height(px(18.0))
                .text_color(theme.colors.papel)
                .children(shown.map(|option| option.label.clone())),
        )
        .child(
            div()
                .flex_shrink_0()
                .font(mono_font(FontWeight::NORMAL))
                .text_size(px(10.0))
                .text_color(theme.colors.apagado)
                .child("\u{f078}"),
        );
    let floating = state.open.then(|| {
        // Hangs from the field's lower right corner, above whatever follows it.
        div()
            .absolute()
            .bottom(px(-4.0))
            .right(px(2.0))
            .child(deferred(
                anchored()
                    .anchor(Anchor::TopRight)
                    .snap_to_window_with_margin(px(8.0))
                    .child(list(theme, setting, state, Rc::clone(&field), actions)),
            ))
    });
    focus_ring(theme, focused, 8.0)
        .relative()
        .max_w_full()
        .child(button)
        .children(floating)
}
