//! The exact-command block of an expanded approval card, shared by Pending Asks and Agent View.
//!
//! Its height is fixed, so nothing moves when the reply arrives. No tooltip, menu or copy reaches
//! the text.

use std::sync::Arc;

use gpui::{
    Div, FontFeatures, HighlightStyle, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledText, div, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::{caption_font, chrome_hairline, mono_metric_font};
use crate::exact_view::{ExactContent, ExactRow, SpanKind};

const BLOCK_HEIGHT_PX: f32 = 132.0;
const NUMBER_GUTTER_PX: f32 = 30.0;

/// Draws `content` under a status line that stays in place while the command scrolls.
pub(crate) fn render_exact_command_block(
    theme: &TermothTheme,
    content: &ExactContent,
    id: SharedString,
) -> Div {
    let (cap_font, _, _) = caption_font(theme);
    let (mut metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    // A ligature would draw `!=` and its like as signs that are not in the command.
    metric_font.features = FontFeatures(Arc::new(vec![
        ("calt".to_owned(), 0),
        ("liga".to_owned(), 0),
        ("tnum".to_owned(), 1),
    ]));

    let (status, accent): (SharedString, _) = match content {
        ExactContent::Loading => ("Loading exact command…".into(), theme.colors.apagado),
        ExactContent::Ready(lines) => match lines.missing_notice() {
            Some(notice) => (notice.into(), theme.colors.cursor),
            None => (
                "EXACT COMMAND · NOT REDACTED, MAY SHOW SECRETS".into(),
                theme.colors.apagado,
            ),
        },
        ExactContent::Unavailable => ("Exact command not available".into(), theme.colors.cursor),
        ExactContent::Failed => (
            "Exact command not available: the request to the daemon failed".into(),
            theme.colors.erro,
        ),
    };

    let mut body = div()
        .id(id)
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .whitespace_normal()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .font(metric_font)
        .text_size(metric_size)
        .line_height(metric_lh)
        .text_color(theme.colors.texto);

    match content {
        ExactContent::Ready(lines) => {
            for row in &lines.rows {
                body = body.child(render_row(theme, row));
            }
        }
        ExactContent::Unavailable | ExactContent::Failed => {
            body = body.child(
                div()
                    .text_color(theme.colors.apagado)
                    .child("Only the redacted text below is shown."),
            );
        }
        ExactContent::Loading => {}
    }

    div()
        .w_full()
        .h(px(BLOCK_HEIGHT_PX))
        .flex_shrink_0()
        .p(px(8.0))
        .rounded(px(6.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(if accent == theme.colors.apagado {
            chrome_hairline(theme)
        } else {
            accent.alpha(0.42)
        })
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .w_full()
                .flex_shrink_0()
                .font(cap_font)
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(accent)
                .child(status),
        )
        .child(body)
}

fn render_row(theme: &TermothTheme, row: &ExactRow) -> Div {
    let row_box = div().w_full().flex_shrink_0().flex().flex_row();
    match row {
        ExactRow::Field(name) => row_box
            .text_color(theme.colors.apagado)
            .child(SharedString::from(name.clone())),
        ExactRow::Word {
            number,
            text,
            spans,
        } => {
            let highlights = spans.iter().filter_map(|(range, kind)| {
                let style = match kind {
                    // The tint shows where an argument starts and ends, spaces included.
                    SpanKind::Text if number.is_some() => HighlightStyle {
                        background_color: Some(theme.colors.papel.alpha(0.08)),
                        ..HighlightStyle::default()
                    },
                    SpanKind::Text => return None,
                    SpanKind::Mark => HighlightStyle {
                        color: Some(theme.colors.erro),
                        background_color: Some(theme.colors.erro.alpha(0.18)),
                        ..HighlightStyle::default()
                    },
                    SpanKind::Sign => HighlightStyle {
                        color: Some(theme.colors.apagado),
                        ..HighlightStyle::default()
                    },
                };
                Some((range.clone(), style))
            });
            let word = div().flex_1().min_w(px(0.0)).child(
                StyledText::new(SharedString::from(text.clone())).with_highlights(highlights),
            );
            match number {
                Some(number) => row_box
                    .child(
                        div()
                            .w(px(NUMBER_GUTTER_PX))
                            .flex_shrink_0()
                            .text_color(theme.colors.apagado)
                            .child(SharedString::from(number.to_string())),
                    )
                    .child(word),
                None => row_box.child(word),
            }
        }
    }
}
