//! A drawing of a terminal with the chosen font and size. No shell and no pane: sample text only.

use gpui::prelude::FluentBuilder;
use gpui::{Div, FontWeight, Hsla, ParentElement, SharedString, Styled, div, px};
use termoth_ui::{TermothTheme, icon, icon_svg, terminal_font, terminal_line_height, ui_font};

use crate::chrome::chrome_hairline;

/// Fixed, so that a size change moves nothing below.
const BODY_HEIGHT: f32 = 196.0;
const BODY_PADDING: f32 = 18.0;
const LINES: f32 = 7.0;

/// What the terminals are drawn with.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalSample {
    pub family: SharedString,
    pub size: f32,
}

pub(super) fn preview(theme: &TermothTheme, sample: &TerminalSample) -> Div {
    let colors = &theme.colors;
    let line_height = terminal_line_height(sample.size);
    let line = |parts: Vec<(&'static str, Hsla)>| {
        div()
            .h(px(line_height))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .whitespace_nowrap()
            .children(
                parts
                    .into_iter()
                    .map(|(text, color)| div().text_color(color).child(text)),
            )
    };
    let cursor = div()
        .w(px((sample.size * 0.6).round()))
        .h(px(line_height))
        .bg(colors.cursor);
    let body = div()
        .h(px(BODY_HEIGHT))
        .px(px(20.0))
        .py(px(BODY_PADDING))
        .overflow_hidden()
        .flex()
        .flex_col()
        // Too tall for the box, it shows its end, as a terminal does.
        .when(
            line_height * LINES > BODY_HEIGHT - 2.0 * BODY_PADDING,
            Div::justify_end,
        )
        .font(terminal_font(sample.family.clone(), FontWeight::NORMAL))
        .text_size(px(sample.size))
        .line_height(px(line_height))
        .child(line(vec![
            ("~/website ", colors.luz),
            ("on ", colors.apagado),
            ("main", colors.texto),
        ]))
        .child(line(vec![("\u{276f} npm run build", colors.papel)]))
        .child(line(vec![(
            "vite building for production\u{2026}",
            colors.apagado,
        )]))
        .child(line(vec![
            ("\u{2713} ", colors.luz),
            ("214 modules transformed", colors.texto),
        ]))
        .child(line(vec![
            ("\u{2713} ", colors.luz),
            ("built in ", colors.texto),
            ("1.84s", colors.cursor),
        ]))
        .child(line(Vec::new()))
        .child(line(vec![("\u{276f} ", colors.papel)]).child(cursor));
    div()
        .w_full()
        .overflow_hidden()
        .rounded(px(14.0))
        .bg(colors.noite)
        .border_1()
        .border_color(chrome_hairline(theme))
        .child(
            div()
                .h(px(36.0))
                // A child is not clipped to its parent's corners.
                .rounded_t(px(13.0))
                .px(px(14.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .bg(colors.carvao)
                .border_b_1()
                .border_color(chrome_hairline(theme))
                .font(ui_font(FontWeight::NORMAL, false))
                .text_size(px(12.0))
                .text_color(colors.apagado)
                .child(icon_svg(icon::TERMINAL, 13.0, colors.apagado))
                .child("Preview"),
        )
        .child(body)
}
