//! What a person reads next to Approve and Deny, shared by Pending Asks and Agent View: the
//! one-line form of agent text, the risk reason, whether the command is out of view, and the bar
//! that keeps the buttons of an expanded card outside its list.

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, IntoElement, ParentElement, Pixels, SharedString,
    Styled, Window, canvas, div, px,
};
use termoth_protocol::ApprovalRiskLevel;
use termoth_ui::TermothTheme;

use crate::chrome::asks_hub::{AsksHubAskItem, badge_chip, risk_badge_spec};
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, caption_font, chrome_hairline, mono_metric_font, ui_label_font,
};
use crate::exact_view::{ExactContent, ExactSurface, OutOfView};

const LINE_BREAK_MARK: &str = " \u{21b5} ";
const NOTICE_LINE_PX: f32 = 14.0;
/// Padding and border on both sides of the collapsed preview.
const PREVIEW_SIDES_PX: f32 = 18.0;

/// Already redacted text on one line, with a mark where it had a line break. It is not redacted
/// again: joined lines would match differently and hide text that was shown.
#[must_use]
pub(crate) fn one_line(redacted: &str) -> String {
    let mut chars = redacted.chars();
    let mut out = String::new();
    for ch in chars.by_ref().take(DEFAULT_MAX_DISPLAY_CHARS) {
        match ch {
            '\n' => out.push_str(LINE_BREAK_MARK),
            '\t' => out.push(' '),
            ch => out.push(ch),
        }
    }
    if chars.next().is_some() {
        out.push('\u{2026}');
    }
    out
}

/// Splits the detail of a hook approval, `command \u{2014} reason`. `None` when it has no reason.
#[must_use]
pub(crate) fn split_reason(detail: &str) -> Option<(&str, &str)> {
    detail
        .rsplit_once(" \u{2014} ")
        .filter(|(_, reason)| !reason.is_empty() && !reason.contains('\n'))
}

/// The risk reason on its own, cut after `lines` lines.
pub(crate) fn render_reason(theme: &TermothTheme, item: &AsksHubAskItem, lines: usize) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let color = match item.risk_level {
        ApprovalRiskLevel::Critical => theme.colors.erro,
        ApprovalRiskLevel::Elevated => theme.colors.cursor,
        ApprovalRiskLevel::Normal => theme.colors.texto,
    };
    div()
        .w_full()
        .flex_shrink_0()
        .overflow_hidden()
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(color)
        .child(
            div()
                .w_full()
                .text_ellipsis()
                .line_clamp(lines)
                .child(SharedString::from(format!("Risk reason: {}", item.reason))),
        )
}

/// A line of fixed height whose text is known only once the frame is laid out, so that it never
/// moves what is around it.
fn late_line(
    theme: &TermothTheme,
    text: impl FnOnce(Bounds<Pixels>, &mut Window) -> Option<&'static str> + 'static,
) -> impl IntoElement {
    let (font, _, _) = caption_font(theme);
    let color = theme.colors.cursor;
    canvas(
        move |bounds, window: &mut Window, cx: &mut App| -> Option<AnyElement> {
            let text = text(bounds, window)?;
            let mut line = div()
                .w_full()
                .truncate()
                .font(font)
                .text_size(px(10.5))
                .line_height(px(NOTICE_LINE_PX))
                .text_color(color)
                .child(text)
                .into_any_element();
            line.layout_as_root(bounds.size.map(AvailableSpace::Definite), window, cx);
            line.prepaint_at(bounds.origin, window, cx);
            Some(line)
        },
        |_, line, window, cx| {
            if let Some(mut line) = line {
                line.paint(window, cx);
            }
        },
    )
    .w_full()
    .h(px(NOTICE_LINE_PX))
    .flex_shrink_0()
}

/// Under a collapsed preview: says when the command does not fit in it.
pub(crate) fn render_preview_notice(
    theme: &TermothTheme,
    preview: SharedString,
) -> impl IntoElement {
    let (font, size, _) = mono_metric_font(theme);
    late_line(theme, move |bounds, window| {
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&font);
        let width: f32 = preview
            .chars()
            .map(|ch| f32::from(text_system.layout_width(font_id, size, ch)))
            .sum();
        (preview.ends_with('\u{2026}') || width > f32::from(bounds.size.width) - PREVIEW_SIDES_PX)
            .then_some("Command is longer than this preview \u{b7} Inspect shows it exactly")
    })
}

/// Next to the buttons of an expanded card: says when the exact command is not all on screen. It
/// must be drawn after the card, which records what it showed.
fn render_view_notice(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    surface: ExactSurface,
) -> impl IntoElement {
    let content = item.exact.clone().unwrap_or(ExactContent::Loading);
    late_line(theme, move |_, _| match content {
        ExactContent::Loading => Some("Exact command still loading"),
        ExactContent::Unavailable | ExactContent::Failed => {
            Some("Exact command not available \u{b7} only redacted text is shown")
        }
        ExactContent::Ready(lines) => lines.out_of_view(surface).map(|out| match out {
            OutOfView::Longer => {
                "Command is longer than the preview \u{b7} PgUp PgDn to read all of it"
            }
            OutOfView::ScrolledAway => {
                "Command is scrolled out of view \u{b7} PgUp PgDn to read it"
            }
        }),
    })
}

/// The bar under the list for the expanded card: which ask it is, why it is risky, what is out of
/// view, then `actions`.
pub(crate) fn render_decision_bar(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    surface: ExactSurface,
    actions: Div,
) -> Div {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (risk_label, risk_bg, risk_border, risk_fg) = risk_badge_spec(theme, item.risk_level);
    let mut bar = div()
        .w_full()
        .flex_shrink_0()
        .px(theme.geometry.spacing_md)
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .bg(theme.colors.carvao)
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(badge_chip(
                    theme,
                    SharedString::from(risk_label),
                    risk_bg,
                    risk_border,
                    risk_fg,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .font(label_font)
                        .text_size(label_size)
                        .line_height(label_lh)
                        .text_color(theme.colors.papel)
                        .child(item.title.clone()),
                ),
        );
    if !item.reason.is_empty() {
        bar = bar.child(render_reason(theme, item, 2));
    }
    bar.child(render_view_notice(theme, item, surface))
        .child(actions)
}

#[cfg(test)]
mod tests {
    use termoth_protocol::MAX_PROTOCOL_TEXT_BYTES;
    use termoth_redact::Redactor;

    use super::*;

    #[test]
    fn one_line_marks_line_breaks_and_shows_all_of_the_daemon_text()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let redact =
            |text: &str| redactor.redact_and_sanitize(text, false, MAX_PROTOCOL_TEXT_BYTES);
        let daemon = redact("mysql --password\nrm -rf build");
        assert_eq!(
            one_line(&redact(&daemon)),
            daemon.replace('\n', " \u{21b5} ")
        );
        assert!(one_line(&daemon).contains('\u{21b5}'));
        Ok(())
    }
}
