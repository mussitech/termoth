//! A row of Settings and the cards the rows sit on.

use gpui::{
    AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    SharedString, Stateful, Styled, div, px, relative,
};
use termoth_ui::{TermothTheme, ui_font};

use super::controls::{asks, segmented, stepper, switch};
use super::dropdown::dropdown;
use super::registry::{Setting, SettingKind};
use super::{RowState, SettingsActions, SettingsCommand};
use crate::chrome::{UiCallback, chrome_hairline, overlay_hairline, ui_body_font};

const CARD_RADIUS: f32 = 14.0;

/// The card a row or a group of rows sits on.
pub(crate) fn card(theme: &TermothTheme) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .rounded(px(CARD_RADIUS))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(chrome_hairline(theme))
        .flex()
        .flex_col()
}

/// One row's slice of a card shared with its neighbours, so that every row stays a child of the
/// page of its own. The line on top is the card's edge or the hairline between two rows.
pub(crate) fn card_part(theme: &TermothTheme, row: Div, first: bool, last: bool) -> Div {
    let mut part = div()
        .w_full()
        .bg(theme.colors.carvao)
        .border_l_1()
        .border_r_1()
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .child(row);
    if first {
        part = part.rounded_t(px(CARD_RADIUS));
    }
    if last {
        part = part.rounded_b(px(CARD_RADIUS)).border_b_1();
    }
    part
}

pub(crate) fn card_title(theme: &TermothTheme, title: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .px(px(2.0))
        .font(ui_font(FontWeight::MEDIUM, false))
        .text_size(px(13.0))
        .line_height(px(18.0))
        .text_color(theme.colors.apagado)
        .child(title.into())
}

/// One titled card of rows, divided by hairlines.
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
        .pt(px(8.0))
        .gap(px(10.0))
        .child(card_title(theme, title))
        .child(rows)
}

/// A title, and under it an optional note. The caller adds the value or control on the right,
/// which goes to a line of its own where there is no room for both.
pub(crate) fn settings_row(
    theme: &TermothTheme,
    title: impl Into<SharedString>,
    note: Option<(SharedString, Hsla)>,
) -> Div {
    frame(theme, title, None, note, None, [None, None])
}

/// `over` takes the place of the note. The two share one spot and the taller one sets its height,
/// so that nothing moves unless `over` needs more lines. `below` lines are added under it.
fn frame(
    theme: &TermothTheme,
    title: impl Into<SharedString>,
    beside_title: Option<AnyElement>,
    note: Option<(SharedString, Hsla)>,
    over: Option<(SharedString, Hsla)>,
    below: [Option<(SharedString, Hsla)>; 2],
) -> Div {
    let (body_font, _, _) = ui_body_font(theme);
    let small = |text: SharedString, color: Hsla| {
        div()
            .font(body_font.clone())
            .text_size(px(12.0))
            .line_height(px(17.0))
            .text_color(color)
            .child(text)
    };
    let mut text = div()
        .flex_1()
        .min_w(px(200.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .min_w(px(0.0))
                        .font(ui_font(FontWeight::MEDIUM, false))
                        .text_size(px(13.5))
                        .line_height(px(18.0))
                        .text_color(theme.colors.papel)
                        .child(title.into()),
                )
                .children(beside_title),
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
        .min_h(px(62.0))
        .px(px(18.0))
        .py(px(12.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(text)
}

/// A read-only value on the right of a row, with an optional status dot.
pub(crate) fn settings_value(theme: &TermothTheme, dot: Option<Hsla>, value: SharedString) -> Div {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let mut right = div()
        .max_w_full()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0));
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
            .font(body_font)
            .text_size(body_size)
            .line_height(body_lh)
            .text_color(if dot.is_some() {
                theme.colors.texto
            } else {
                theme.colors.apagado
            })
            .child(value),
    )
}

/// A small secondary button on the right of a row. Every state is styled here: an element takes
/// one hover style only, so a caller must not add its own.
pub(crate) fn row_button(
    theme: &TermothTheme,
    id: &'static str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    let hover_bg = theme.colors.papel.alpha(0.12);
    let hover_fg = theme.colors.papel;
    div()
        .id(id)
        .h(px(32.0))
        .px(px(14.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(theme.colors.papel.alpha(0.07))
        .border_1()
        .border_color(overlay_hairline(theme))
        .font(ui_font(FontWeight::MEDIUM, false))
        .text_size(px(12.5))
        .line_height(px(16.0))
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .child(label.into())
}

/// `Reset`, for a setting that has a default. It keeps its room while hidden, so that choosing a
/// value moves nothing.
pub(super) fn reset_link(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    on_command: &UiCallback<SettingsCommand>,
) -> Option<AnyElement> {
    setting.default.as_ref()?;
    let hover_bg = theme.colors.papel.alpha(0.08);
    let hover_fg = theme.colors.papel;
    let reset = div()
        .id((setting.key, usize::MAX))
        .flex_shrink_0()
        .px(px(6.0))
        .rounded(px(5.0))
        .font(ui_font(FontWeight::MEDIUM, false))
        .text_size(px(11.5))
        .line_height(px(18.0))
        .text_color(theme.colors.apagado)
        .child("Reset");
    Some(match state.reset.clone() {
        Some(command) => asks(
            reset
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg)),
            command,
            on_command,
        )
        .into_any_element(),
        None => reset.invisible().into_any_element(),
    })
}

/// The row of one setting: its name with `Reset` while it differs from the default, its sentence
/// and its control.
pub(super) fn setting_row(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    wrap: bool,
    actions: &SettingsActions,
) -> Div {
    let on_command = &actions.on_command;
    let over = state.problem.clone().map(|line| (line, theme.colors.erro));
    let warning = state
        .warning
        .clone()
        .map(|line| (line, theme.colors.cursor));
    let info = state.info.clone().map(|line| (line, theme.colors.apagado));

    let reset = reset_link(theme, setting, state, on_command);

    let control: Option<AnyElement> = match setting.kind {
        SettingKind::Switch => {
            Some(switch(theme, setting, state, focused, on_command).into_any_element())
        }
        SettingKind::Segmented => {
            Some(segmented(theme, setting, state, focused, wrap, on_command).into_any_element())
        }
        SettingKind::Stepper => {
            Some(stepper(theme, setting, state, focused, on_command).into_any_element())
        }
        SettingKind::Select => {
            Some(dropdown(theme, setting, state, focused, actions).into_any_element())
        }
        // Drawn as cards of their own, by [`super::levels`].
        SettingKind::Choices => None,
        SettingKind::ReadOnly => state.options.first().map(|option| {
            let dot = state.healthy.map(|healthy| {
                if healthy {
                    theme.colors.luz
                } else {
                    theme.colors.cursor
                }
            });
            settings_value(theme, dot, option.label.clone()).into_any_element()
        }),
    };
    frame(
        theme,
        setting.name,
        reset,
        Some((
            state
                .note
                .clone()
                .unwrap_or_else(|| setting.sentence.into()),
            theme.colors.apagado,
        )),
        over,
        [warning, info],
    )
    // At the right edge on a line of its own too.
    .children(control.map(|control| div().ml_auto().max_w_full().child(control)))
}
