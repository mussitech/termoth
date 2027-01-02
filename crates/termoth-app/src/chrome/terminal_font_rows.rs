//! The text size and font rows of Settings' `TERMINAL`.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement,
    Styled, div, ease_out_quint, px,
};
use termoth_ui::{MONO_FONT_FAMILY, TermothTheme, terminal_font};

use crate::chrome::settings_sheet::{row_button, settings_row};
use crate::chrome::{UiCallback, caption_font, mono_metric_font, overlay_hairline, ui_body_font};
use crate::terminal_font::{MAX_TERMINAL_TEXT_SIZE, MIN_TERMINAL_TEXT_SIZE};

const FONT_ROW_HEIGHT: f32 = 28.0;
/// The list keeps this height while it loads, so nothing below moves.
const FONT_ROWS_SHOWN: f32 = 5.0;
/// What a list adds to its rows: the ring, the hairline and the padding, above and below.
pub(crate) const LIST_CHROME: f32 = 8.0;

/// The control of the `TERMINAL` rows that the keyboard is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalControl {
    Size,
    Family,
    Shell,
    Folder,
    History,
    ApprovalWait,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontCommand {
    Bigger,
    Smaller,
    DefaultSize,
    Pick(SharedString),
}

#[derive(Debug, Clone)]
pub struct TerminalFontModel {
    pub size: u8,
    pub family: SharedString,
    /// The chosen family, when it is not installed.
    pub missing: Option<SharedString>,
    /// The family the keyboard is on, before it is applied.
    pub highlight: Option<SharedString>,
    /// `None` while the fonts are being looked for.
    pub installed: Option<Rc<[SharedString]>>,
    pub focus: Option<TerminalControl>,
    pub scroll: ScrollHandle,
}

fn step_button(
    theme: &TermothTheme,
    id: &'static str,
    glyph: &'static str,
    command: FontCommand,
    enabled: bool,
    on_command: &UiCallback<FontCommand>,
) -> Stateful<Div> {
    let button = row_button(theme, id, glyph, false).w(px(26.0));
    if !enabled {
        return button.opacity(0.4).cursor_default();
    }
    let on_command = Rc::clone(on_command);
    button
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_command(command.clone(), window, cx);
        })
}

/// A border that is always there, so that focus moves nothing.
pub(crate) fn focus_ring(theme: &TermothTheme, focused: bool) -> Div {
    div().border_1().rounded(px(8.0)).border_color(if focused {
        theme.colors.asa
    } else {
        theme.colors.asa.alpha(0.0)
    })
}

fn size_row(
    theme: &TermothTheme,
    model: &TerminalFontModel,
    on_command: &UiCallback<FontCommand>,
) -> Div {
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    let stepper = focus_ring(theme, model.focus == Some(TerminalControl::Size))
        .flex_shrink_0()
        .p(px(2.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(step_button(
            theme,
            "settings-font-smaller",
            "−",
            FontCommand::Smaller,
            model.size > MIN_TERMINAL_TEXT_SIZE,
            on_command,
        ))
        .child(
            div()
                .w(px(40.0))
                .flex()
                .justify_center()
                .font(metric_font)
                .text_size(metric_size)
                .line_height(metric_lh)
                .text_color(theme.colors.texto)
                .child(SharedString::from(format!("{}px", model.size))),
        )
        .child(step_button(
            theme,
            "settings-font-bigger",
            "+",
            FontCommand::Bigger,
            model.size < MAX_TERMINAL_TEXT_SIZE,
            on_command,
        ))
        .child(
            step_button(
                theme,
                "settings-font-default-size",
                "Default",
                FontCommand::DefaultSize,
                true,
                on_command,
            )
            .w(px(62.0)),
        );
    settings_row(
        theme,
        "Text Size",
        Some(("Terminal text only.".into(), theme.colors.apagado)),
    )
    .child(stepper)
}

fn family_list(
    theme: &TermothTheme,
    model: &TerminalFontModel,
    on_command: &UiCallback<FontCommand>,
) -> Div {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let default = [SharedString::new_static(MONO_FONT_FAMILY)];
    let families: &[SharedString] = model.installed.as_deref().unwrap_or(&default);
    let hover_bg = theme.colors.papel.alpha(0.06);

    let rows = families.iter().enumerate().map(|(index, family)| {
        let selected = family == model.highlight.as_ref().unwrap_or(&model.family);
        let on_command = Rc::clone(on_command);
        let picked = family.clone();
        let mut row = div()
            .id(("settings-font-family", index))
            .w_full()
            .h(px(FONT_ROW_HEIGHT))
            .flex_shrink_0()
            .px(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .rounded(px(5.0))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_command(FontCommand::Pick(picked.clone()), window, cx);
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .font(terminal_font(family.clone(), FontWeight::NORMAL))
                    .text_size(body_size)
                    .line_height(body_lh)
                    .text_color(theme.colors.papel)
                    .child(family.clone()),
            );
        if family.as_ref() == MONO_FONT_FAMILY {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .font(cap_font.clone())
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(theme.colors.apagado)
                    .child("Default"),
            );
        }
        if selected {
            row.bg(theme.colors.dobra.alpha(0.55))
        } else {
            row.hover(move |s| s.bg(hover_bg))
        }
    });

    let mut list = div()
        .id("settings-font-families")
        .track_scroll(&model.scroll)
        .size_full()
        .overflow_y_scroll()
        .p(px(2.0))
        .flex()
        .flex_col()
        .children(rows);
    if model.installed.is_none() {
        list = list.child(
            div()
                .h(px(FONT_ROW_HEIGHT))
                .flex_shrink_0()
                .px(px(8.0))
                .flex()
                .items_center()
                .font(body_font)
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(theme.colors.apagado)
                .child("Looking for monospaced fonts…"),
        );
    }
    let list: AnyElement = if model.installed.is_none() || theme.source.reduced_motion {
        list.into_any_element()
    } else {
        list.with_animation(
            "settings-font-families-enter",
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            |list, t| list.opacity(t.clamp(0.0, 1.0)),
        )
        .into_any_element()
    };

    // Keeps a wheel over a list that can scroll from also scrolling the sheet behind it.
    let scroll = model.scroll.clone();
    focus_ring(theme, model.focus == Some(TerminalControl::Family))
        .w_full()
        .h(px(FONT_ROW_HEIGHT * FONT_ROWS_SHOWN + LIST_CHROME))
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

pub(crate) fn terminal_font_rows(
    theme: &TermothTheme,
    model: &TerminalFontModel,
    on_command: &UiCallback<FontCommand>,
) -> [Div; 2] {
    let (note, color): (SharedString, _) = match &model.missing {
        Some(missing) => (
            format!("{missing} is not installed. Using {MONO_FONT_FAMILY}.").into(),
            theme.colors.cursor,
        ),
        None => (
            "Monospaced fonts installed on this machine. A new one appears after a restart.".into(),
            theme.colors.apagado,
        ),
    };
    let family_row = div()
        .w_full()
        .flex()
        .flex_col()
        .child(settings_row(theme, "Font", Some((note, color))))
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .pb(px(10.0))
                .child(family_list(theme, model, on_command)),
        );
    [size_row(theme, model, on_command), family_row]
}
