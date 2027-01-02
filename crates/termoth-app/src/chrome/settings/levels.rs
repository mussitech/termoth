//! The approval levels as three cards: what each one lets run, and what it keeps for the person.

use gpui::{
    Div, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, Stateful,
    Styled, div, px,
};
use termoth_protocol::ApprovalLevel;
use termoth_ui::{TermothTheme, icon, icon_svg, ui_font};

use super::controls::{asks, focus_ring};
use super::registry::Setting;
use super::row::reset_link;
use super::{RowState, SettingsActions};
use crate::chrome::{chrome_hairline, ui_body_font};

/// A request, and what becomes of it at each of [`ApprovalLevel::ALL`]. The daemon's
/// `approval_policy` decides it: keep these true to it.
const EXAMPLES: [(&str, [&str; 3]); 3] = [
    ("Read a project file", ["asks", "runs", "runs"]),
    ("Edit and build", ["asks", "you or an agent", "runs"]),
    ("Force push", ["asks", "asks", "runs"]),
];

fn level_card(
    theme: &TermothTheme,
    index: usize,
    level: ApprovalLevel,
    chosen: bool,
    card: Stateful<Div>,
) -> Stateful<Div> {
    let (body_font, _, _) = ui_body_font(theme);
    let mark = div()
        .w(px(16.0))
        .h(px(16.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.geometry.radius_pill);
    let mark = if chosen {
        mark.bg(theme.colors.asa)
            .child(icon_svg(icon::CHECK_BOLD, 10.0, theme.colors.noite))
    } else {
        mark.border_1().border_color(theme.colors.linha)
    };
    let lanes = EXAMPLES.iter().map(|(request, outcomes)| {
        let outcome = outcomes[index];
        div()
            .flex()
            .flex_row()
            .justify_between()
            .gap(px(8.0))
            .text_color(theme.colors.texto)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(SharedString::from(*request)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(if outcome == "runs" {
                        theme.colors.luz
                    } else {
                        theme.colors.cursor
                    })
                    .child(SharedString::from(outcome)),
            )
    });
    // The chosen card's thicker border takes its half pixel from the padding.
    let inset = if chosen { 0.5 } else { 0.0 };
    let card = card
        .w_full()
        .h_full()
        .min_w(px(0.0))
        .px(px(16.0 - inset))
        .pt(px(16.0 - inset))
        .pb(px(14.0 - inset))
        .flex()
        .flex_col()
        .gap(px(14.0))
        .rounded(px(14.0))
        .font(body_font)
        .text_size(px(12.0))
        .line_height(px(17.0))
        .cursor_pointer()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font(ui_font(FontWeight::SEMIBOLD, false))
                        .text_size(px(14.0))
                        .line_height(px(18.0))
                        .text_color(theme.colors.papel)
                        .child(level.label()),
                )
                .child(mark),
        )
        .child(div().flex().flex_col().gap(px(8.0)).children(lanes))
        .child(
            div()
                .pt(px(12.0))
                .border_t_1()
                .border_color(chrome_hairline(theme))
                .text_color(theme.colors.apagado)
                .child(level.summary()),
        );
    if chosen {
        card.bg(theme.colors.carvao.blend(theme.colors.asa.alpha(0.08)))
            .border(px(1.5))
            .border_color(theme.colors.asa)
    } else {
        let hover_bg = theme.colors.carvao.blend(theme.colors.papel.alpha(0.02));
        card.bg(theme.colors.carvao)
            .border_1()
            .border_color(chrome_hairline(theme))
            .hover(move |s| s.bg(hover_bg))
    }
}

/// The cards side by side, or `stacked` where the page is narrow, and under them whether the level
/// is in force.
pub(super) fn levels(
    theme: &TermothTheme,
    setting: &Setting,
    state: &RowState,
    focused: bool,
    stacked: bool,
    actions: &SettingsActions,
) -> Div {
    let pointed = state.highlighted.or(state.selected);
    let cards = ApprovalLevel::ALL
        .into_iter()
        .zip(&state.options)
        .enumerate()
        .map(|(index, (level, option))| {
            let chosen = state.selected == Some(index);
            let card = div().id((setting.key, index));
            let card = match option.command.clone() {
                Some(command) => asks(card, command, &actions.on_command),
                None => card,
            };
            let card = level_card(theme, index, level, chosen, card);
            let ring = focus_ring(theme, focused && pointed == Some(index), 14.0).child(card);
            if stacked {
                // Stretched by the column: a width would leave out the ring's negative margin.
                ring
            } else {
                ring.flex_1().min_w(px(0.0))
            }
        });
    let row = div().w_full().flex().gap(px(12.0));
    let row = if stacked {
        row.flex_col()
    } else {
        row.flex_row().items_stretch()
    };
    let mut lines = div().flex_1().min_w(px(0.0)).flex().flex_col();
    for (line, color) in [
        (state.problem.clone(), theme.colors.erro),
        (state.warning.clone(), theme.colors.cursor),
        (state.info.clone(), theme.colors.apagado),
    ] {
        if let Some(line) = line {
            lines = lines.child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(color)
                    .child(line),
            );
        }
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(row.children(cards))
        .child(
            div()
                .w_full()
                .px(px(2.0))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(12.0))
                .font(ui_body_font(theme).0)
                .child(lines)
                .children(
                    reset_link(theme, setting, state, &actions.on_command)
                        .map(IntoElement::into_any_element),
                ),
        )
}
