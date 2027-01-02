//! A row of Settings and the controls on it.

use gpui::{
    AnyElement, Div, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString, Stateful,
    Styled, div, px, relative,
};
use termoth_ui::TermothTheme;

use super::controls::{asks, choices, segmented, select_list, stepper, switch};
use super::registry::{Setting, SettingKind};
use super::{RowState, SettingsCommand};
use crate::chrome::{
    UiCallback, caption_font, chrome_hairline, mono_metric_font, overlay_hairline, ui_body_font,
    ui_label_font,
};

/// The card a row or a group of rows sits on.
pub(crate) fn card(theme: &TermothTheme) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .rounded(px(8.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(chrome_hairline(theme))
        .flex()
        .flex_col()
}

pub(crate) fn caption(theme: &TermothTheme, title: impl Into<SharedString>) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    div()
        .flex_shrink_0()
        .px(px(2.0))
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(theme.colors.apagado)
        .child(title.into())
}

/// One titled group of rows on a card, divided by hairlines.
pub(crate) fn settings_section(theme: &TermothTheme, title: &'static str, rows: Vec<Div>) -> Div {
    let rows = rows
        .into_iter()
        .enumerate()
        .fold(card(theme), |card, (index, row)| {
            card.child(if index == 0 {
                row
            } else {
                row.border_t_1().border_color(chrome_hairline(theme))
            })
        });
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(caption(theme, title))
        .child(rows)
}

/// A title, and under it an optional note. The caller adds the value or control on the right,
/// which goes to a line of its own where there is no room for both.
pub(crate) fn settings_row(
    theme: &TermothTheme,
    title: impl Into<SharedString>,
    note: Option<(SharedString, Hsla)>,
) -> Div {
    frame(theme, title, note, None, [None, None])
}

/// `over` takes the place of the note. The two share one spot and the taller one sets its height,
/// so that nothing moves unless `over` needs more lines. `below` lines are added under it.
fn frame(
    theme: &TermothTheme,
    title: impl Into<SharedString>,
    note: Option<(SharedString, Hsla)>,
    over: Option<(SharedString, Hsla)>,
    below: [Option<(SharedString, Hsla)>; 2],
) -> Div {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, _, _) = ui_body_font(theme);
    let small = |text: SharedString, color: Hsla| {
        div()
            .font(body_font.clone())
            .text_size(px(12.0))
            .line_height(px(16.0))
            .text_color(color)
            .child(text)
    };
    let mut text = div()
        .flex_1()
        .min_w(px(220.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .font(label_font)
                .text_size(label_size)
                .line_height(label_lh)
                .text_color(theme.colors.papel)
                .child(title.into()),
        );
    if let Some((note, color)) = note {
        text = text.child(match over {
            None => small(note, color),
            Some((over, over_color)) => div()
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .child(small(note, color.alpha(0.0)).w_full().flex_shrink_0())
                .child(
                    small(over, over_color)
                        .w_full()
                        .flex_shrink_0()
                        .ml(relative(-1.0)),
                ),
        });
    }
    for (line, color) in below.into_iter().flatten() {
        text = text.child(small(line, color));
    }
    div()
        .w_full()
        .px(px(12.0))
        .py(px(9.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(text)
}

/// A read-only value on the right of a row, with an optional status dot.
pub(crate) fn settings_value(theme: &TermothTheme, dot: Option<Hsla>, value: SharedString) -> Div {
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    let mut right = div()
        .max_w_full()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0));
    if let Some(color) = dot {
        right = right.child(
            div()
                .w(px(6.0))
                .h(px(6.0))
                .flex_shrink_0()
                .rounded(theme.geometry.radius_pill)
                .bg(color),
        );
    }
    right.child(
        div()
            .min_w(px(0.0))
            .font(metric_font)
            .text_size(metric_size)
            .line_height(metric_lh)
            .text_color(theme.colors.texto)
            .child(value),
    )
}

/// A small button on the right of a row; `on` draws a toggle that is on. Every state is styled
/// here: an element takes one hover style only, so a caller must not add its own.
pub(crate) fn row_button(
    theme: &TermothTheme,
    id: &'static str,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (bg, border, fg, hover_bg) = if on {
        (
            theme.colors.dobra.alpha(0.80),
            theme.colors.asa.alpha(0.65),
            theme.colors.papel,
            theme.colors.dobra,
        )
    } else {
        (
            theme.colors.grafite,
            overlay_hairline(theme),
            theme.colors.texto,
            theme.colors.papel.alpha(0.10),
        )
    };
    let hover_fg = theme.colors.papel;
    div()
        .id(id)
        .w(px(62.0))
        .h(px(26.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .child(label.into())
}

/// The card of one setting: its name, its sentence, `Reset` while it differs from the default,
/// and its control.
pub(super) fn setting_row(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    on_command: &UiCallback<SettingsCommand>,
) -> Div {
    let over = state.problem.clone().map(|line| (line, theme.colors.erro));
    let warning = state
        .warning
        .clone()
        .map(|line| (line, theme.colors.cursor));
    let info = state.info.clone().map(|line| (line, theme.colors.apagado));
    let header = frame(
        theme,
        setting.name,
        Some((setting.sentence.into(), theme.colors.apagado)),
        over,
        [warning, info],
    );

    // Keeps its room while hidden, so that choosing a value moves nothing.
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let link_hover = theme.colors.luz;
    let mut reset = div()
        .id((setting.key, usize::MAX))
        .flex_shrink_0()
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(theme.colors.asa)
        .child("Reset");
    reset = match state.reset.clone() {
        Some(command) => asks(
            reset
                .cursor_pointer()
                .hover(move |s| s.text_color(link_hover)),
            command,
            on_command,
        ),
        None => reset.invisible(),
    };

    let control: Option<AnyElement> = match setting.kind {
        SettingKind::Switch => {
            Some(switch(theme, setting, state, focused, on_command).into_any_element())
        }
        SettingKind::Segmented => {
            Some(segmented(theme, setting, state, focused, on_command).into_any_element())
        }
        SettingKind::Stepper => {
            Some(stepper(theme, setting, state, focused, on_command).into_any_element())
        }
        SettingKind::Select | SettingKind::Choices => None,
        SettingKind::ReadOnly => state
            .options
            .first()
            .map(|option| settings_value(theme, None, option.label.clone()).into_any_element()),
    };
    // At the right edge on a line of its own too, whatever room the hidden `Reset` keeps.
    let mut right = div()
        .ml_auto()
        .max_w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0));
    if setting.default.is_some() {
        right = right.child(reset);
    }
    let header = header.child(right.children(control));

    let card = card(theme).child(header);
    let below = match setting.kind {
        SettingKind::Select => select_list(theme, setting, state, focused, on_command),
        SettingKind::Choices => choices(theme, setting, state, focused, on_command),
        _ => return card,
    };
    card.child(div().w_full().px(px(10.0)).pb(px(10.0)).child(below))
}
