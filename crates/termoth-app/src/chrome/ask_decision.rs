//! What a person reads next to Approve and Deny, shared by Pending Asks and Agent View: the
//! one-line form of agent text, the risk reason, whether the command is out of view, and the bar
//! that keeps the buttons of an expanded card outside its list.

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, Element, ElementId, Font, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, SharedString, Style, Styled,
    Window, canvas, div, px, relative, size,
};
use termoth_protocol::ApprovalRiskLevel;
use termoth_ui::TermothTheme;

use crate::chrome::asks_hub::{
    AsksHubAskItem, PAYLOAD_TRUNCATION_BYTE_THRESHOLD, badge_chip, risk_badge_spec,
};
use crate::chrome::card_preview::without_titled_notice;
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, caption_font, chrome_hairline, mono_metric_font, ui_label_font,
};
use crate::exact_view::{ExactContent, ExactSurface, OutOfView};

const LINE_BREAK_MARK: &str = " \u{21b5} ";
/// A mark the command typed itself, written out so that it is not read as a line break.
const TYPED_BREAK_MARK: &str = "\u{2039}U+21B5\u{203a}";
const CUT_NOTICE: &str = "INCOMPLETE \u{b7} the rest of it is not shown";
const NOTICE_LINE_PX: f32 = 14.0;
/// Between a collapsed preview and its notice.
const NOTICE_GAP_PX: f32 = 6.0;
/// The title line of the decision bar, and the deny reason field that takes its place.
pub(crate) const BAR_HEAD_PX: f32 = 22.0;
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
            '\u{21b5}' => out.push_str(TYPED_BREAK_MARK),
            ch => out.push(ch),
        }
    }
    if chars.next().is_some() {
        out.push('\u{2026}');
    }
    out
}

/// [`one_line`] for a title, where a run of blanks of any kind is one space, so that none of it
/// can be spread out to look like a line of the card.
#[must_use]
fn title_line(redacted: &str) -> String {
    // Blank on screen, though Unicode does not count them as white space.
    let blank = |ch: char| {
        ch != '\n'
            && (ch.is_whitespace()
                || matches!(
                    ch,
                    '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
                ))
    };
    let mut out = String::with_capacity(redacted.len());
    let mut in_run = false;
    for ch in redacted.chars() {
        if !blank(ch) {
            out.push(ch);
        } else if !in_run {
            out.push(' ');
        }
        in_run = blank(ch);
    }
    one_line(&out)
}

/// What a card says about its ask, from the daemon's title and detail.
pub(crate) struct CardText {
    pub title: String,
    pub reason: String,
    /// The collapsed preview of a hook approval.
    pub preview: String,
    pub detail: String,
    /// The text reached the daemon's size limit, so its end may be missing.
    pub cut: bool,
}

/// `redact` runs once over each text, before its lines are joined.
pub(crate) fn card_text(
    redact: impl Fn(&str) -> String,
    title: &str,
    detail: &str,
    is_hook: bool,
    known_cut: bool,
) -> CardText {
    let redacted = redact(detail);
    let cut = known_cut
        || detail.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD
        || redacted.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD;
    // The reason ends the detail, so a cut detail has lost it.
    let (command, reason) = match split_reason(&redacted) {
        _ if is_hook && cut => (redacted.as_str(), "not shown, the text was cut"),
        Some(split) if is_hook => split,
        _ => (redacted.as_str(), ""),
    };
    let title = redact(title);
    let command = without_titled_notice(&title, command);
    let preview = one_line(command);
    // The reason has an element of its own: in the opened text, a command could write a false one.
    let detail = match split_reason(&redacted) {
        Some((command, _)) if is_hook && !cut => command.to_owned(),
        _ => redacted.clone(),
    };
    CardText {
        title: title_line(&title),
        reason: one_line(reason),
        preview,
        cut,
        detail,
    }
}

/// Splits the detail of a hook approval, `command \u{2014} reason`. `None` when it has no reason.
#[must_use]
pub(crate) fn split_reason(detail: &str) -> Option<(&str, &str)> {
    detail
        .rsplit_once(" \u{2014} ")
        .filter(|(_, reason)| !reason.is_empty() && !reason.contains('\n'))
}

/// Lines of the risk reason on an opened card, more than a hook's reason takes.
pub(crate) const OPEN_REASON_LINES: usize = 64;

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

/// A collapsed preview with the line that says when the command is not all in it. The line takes
/// room only when it has something to say.
pub(crate) fn render_preview_with_notice(
    theme: &TermothTheme,
    preview_box: Div,
    preview: SharedString,
    cut: bool,
) -> Div {
    let (font, size, _) = mono_metric_font(theme);
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .child(preview_box)
        .child(PreviewNotice {
            preview,
            cut,
            font,
            size,
            caption: caption_font(theme).0,
            color: theme.colors.cursor,
        })
}

struct PreviewNotice {
    preview: SharedString,
    cut: bool,
    /// Of the preview, to know whether it fits.
    font: Font,
    size: Pixels,
    caption: Font,
    color: Hsla,
}

fn preview_notice(
    preview: &str,
    cut: bool,
    font: &Font,
    size: Pixels,
    width: Pixels,
    window: &Window,
) -> Option<&'static str> {
    if cut {
        return Some(CUT_NOTICE);
    }
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(font);
    let text: f32 = preview
        .chars()
        .map(|ch| f32::from(text_system.layout_width(font_id, size, ch)))
        .sum();
    (preview.ends_with('\u{2026}') || text > f32::from(width) - PREVIEW_SIDES_PX)
        .then_some("Preview is cut \u{b7} Inspect shows all of it")
}

/// Under a preview that should show the exact command, why it shows the redacted text instead.
/// The line stays, empty, once the command is there, so that the buttons do not move. Nothing
/// waits for it: the ask can be decided.
pub(crate) fn render_exact_state(theme: &TermothTheme, content: &ExactContent) -> Div {
    let text = match content {
        ExactContent::Ready(_) => "",
        ExactContent::Loading => "Exact command loading \u{b7} part of this text is hidden",
        ExactContent::Failed => {
            "Exact command could not be loaded \u{b7} part of this text is hidden"
        }
        ExactContent::Unavailable => {
            "Exact command not available \u{b7} part of this text is hidden"
        }
    };
    notice_line(caption_font(theme).0, theme.colors.cursor, text)
        .h(px(NOTICE_LINE_PX))
        .flex_shrink_0()
}

fn notice_line(font: Font, color: Hsla, text: &'static str) -> Div {
    div()
        .w_full()
        .truncate()
        .font(font)
        .text_size(px(10.5))
        .line_height(px(NOTICE_LINE_PX))
        .text_color(color)
        .child(text)
}

impl Element for PreviewNotice {
    type RequestLayoutState = ();
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut layout = Style::default();
        layout.size.width = relative(1.0).into();
        layout.flex_shrink = 0.0;
        let (preview, cut) = (self.preview.clone(), self.cut);
        let (font, font_size) = (self.font.clone(), self.size);
        let layout_id =
            window.request_measured_layout(layout, move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
                });
                let Some(width) = width else {
                    return size(px(0.0), px(0.0));
                };
                let said = preview_notice(&preview, cut, &font, font_size, width, window);
                let height = said.map_or(0.0, |_| NOTICE_GAP_PX + NOTICE_LINE_PX);
                size(width, px(height))
            });
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let width = bounds.size.width;
        let text = preview_notice(
            &self.preview,
            self.cut,
            &self.font,
            self.size,
            width,
            window,
        )?;
        let mut line = notice_line(self.caption.clone(), self.color, text)
            .pt(px(NOTICE_GAP_PX))
            .into_any_element();
        line.layout_as_root(bounds.size.map(AvailableSpace::Definite), window, cx);
        line.prepaint_at(bounds.origin, window, cx);
        Some(line)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        line: &mut Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(line) = line {
            line.paint(window, cx);
        }
    }
}

/// What the line over the buttons says. A cut command comes before anything else.
fn view_notice(content: &ExactContent, surface: ExactSurface, cut: bool) -> Option<&'static str> {
    match content {
        ExactContent::Ready(lines) if lines.missing_notice().is_some() => Some(CUT_NOTICE),
        ExactContent::Ready(lines) => lines.out_of_view(surface).map(|out| match out {
            OutOfView::Longer => "Longer than the preview \u{b7} PgUp PgDn to read all of it",
            OutOfView::ScrolledAway => "Scrolled out of view \u{b7} PgUp PgDn to read it",
        }),
        _ if cut => Some(CUT_NOTICE),
        ExactContent::Loading => Some("Exact text still loading"),
        ExactContent::Unavailable | ExactContent::Failed => {
            Some("No exact command \u{b7} only redacted text is shown")
        }
    }
}

/// Next to the buttons of an expanded card: says when the exact command is not all on screen. It
/// must be drawn after the card, which records what it showed. Its height is fixed, so that its
/// text never moves the buttons.
fn render_view_notice(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    surface: ExactSurface,
) -> impl IntoElement {
    let content = item.exact.clone().unwrap_or(ExactContent::Loading);
    let cut = item.payload_may_be_truncated;
    let font = caption_font(theme).0;
    let color = theme.colors.cursor;
    canvas(
        move |bounds, window: &mut Window, cx: &mut App| -> Option<AnyElement> {
            let text = view_notice(&content, surface, cut)?;
            let mut line = notice_line(font, color, text).into_any_element();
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

/// The bar under the list for the expanded card: which ask it is, why it is risky, what is out of
/// view, then `actions`. `deny_input` takes the place of the title line, so that opening it moves
/// neither the buttons nor the list.
pub(crate) fn render_decision_bar(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    surface: ExactSurface,
    actions: Div,
    deny_input: Option<Div>,
    // The window is too short for the reason here; the card then holds it.
    short: bool,
) -> Div {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (risk_label, risk_bg, risk_border, risk_fg) = risk_badge_spec(theme, item.risk_level);
    let mut bar = div()
        .w_full()
        .flex_shrink_0()
        .px(theme.geometry.spacing_md)
        .py(px(if short { 6.0 } else { 8.0 }))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .bg(theme.colors.carvao)
        .border_t_1()
        .border_color(chrome_hairline(theme));
    let head = deny_input.unwrap_or_else(|| {
        div()
            .w_full()
            .h(px(BAR_HEAD_PX))
            .flex_shrink_0()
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
            )
    });
    bar = bar.child(head);
    if !short && !item.reason.is_empty() {
        bar = bar.child(render_reason(theme, item, 2));
    }
    bar.child(render_view_notice(theme, item, surface))
        .child(actions)
}

#[cfg(test)]
mod tests {
    use termoth_protocol::{
        ApprovalId, ExactCommand, ExactPart, ExactText, MAX_PROTOCOL_TEXT_BYTES,
    };
    use termoth_redact::Redactor;

    use super::*;
    use crate::chrome::card_preview::{hides_text, one_line_of};
    use crate::exact_view::{ExactContent, ExactReply, ExactTarget, ExactViewState};

    #[test]
    fn the_exact_preview_quotes_arguments_and_names_its_fields() {
        let part = |field: &str, argv, words: &[&str]| ExactPart {
            field: field.to_owned(),
            argv,
            words: words
                .iter()
                .map(|word| ExactText::new((*word).to_owned()))
                .collect(),
        };
        let line = |parts| {
            let mut view = ExactViewState::default();
            let target = ExactTarget {
                approval_id: ApprovalId(1),
                digest: [1; 32],
                connection_generation: 1,
            };
            view.sync(Some(target));
            let command = ExactCommand {
                parts,
                missing_bytes: 0,
                missing_words: 0,
            };
            view.apply(target, ExactReply::Command(Box::new(command)));
            match view.content(ApprovalId(1)) {
                Some(ExactContent::Ready(lines)) => one_line_of(lines).0,
                _ => String::new(),
            }
        };
        let argv = part("command", true, &["rm", "-rf", "old backup", "it's"]);
        assert_eq!(line(vec![argv]), r"rm -rf 'old backup' 'it'\''s'");
        let shell = part("command", false, &["echo hi"]);
        assert_eq!(line(vec![shell.clone()]), "echo hi");
        let args = part("args", true, &["a b"]);
        assert_eq!(line(vec![shell, args]), "command: echo hi args: 'a b'");
    }

    #[test]
    fn card_lines_show_all_that_was_redacted_and_only_mark_real_line_breaks()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let redact =
            |text: &str| redactor.redact_and_sanitize(text, false, MAX_PROTOCOL_TEXT_BYTES);
        let command = "export PASSWORD=\"\nrm -rf build\n\"";
        let daemon = redact(command);
        // Redacting the joined lines again would hide some of what was shown.
        let joined = daemon.replace('\n', " ");
        assert_ne!(
            redactor.redact_and_sanitize(&joined, true, MAX_PROTOCOL_TEXT_BYTES),
            joined
        );

        let detail = format!("{daemon} \u{2014} risky");
        let card = card_text(redact, &daemon, &detail, true, false);
        let marked = redact(&daemon).replace('\n', " \u{21b5} ");
        assert_eq!(card.title, marked);
        assert_eq!(card.preview, marked);

        let forged = card_text(
            redact,
            "a\u{2003}\u{a0}\u{2800}b \u{21b5} c",
            "",
            true,
            false,
        );
        assert_eq!(forged.title, "a b \u{2039}U+21B5\u{203a} c");

        // The preview starts at the command: the title already opens with the notice.
        let notice = "[not shown: hidden text that may contain another command]";
        let detail = format!("{notice}\nTOKEN=x ./deploy.sh \u{2014} risky");
        let title = format!("{notice} Bash: TOKEN=x ./deploy.sh");
        let card = card_text(str::to_owned, &title, &detail, true, false);
        assert_eq!(card.preview, "TOKEN=x ./deploy.sh");
        assert!(hides_text(&card.detail));
        let untitled = card_text(str::to_owned, "Bash: ls", &detail, true, false);
        assert!(untitled.preview.starts_with(notice));
        Ok(())
    }

    #[test]
    fn a_cut_command_is_called_incomplete_by_the_buttons() {
        for (missing_bytes, cut) in [(0, false), (7, true)] {
            let target = ExactTarget {
                approval_id: ApprovalId(1),
                digest: [1; 32],
                connection_generation: 1,
            };
            let mut view = ExactViewState::default();
            view.sync(Some(target));
            view.apply(
                target,
                ExactReply::Command(Box::new(ExactCommand {
                    parts: vec![ExactPart {
                        field: "command".to_owned(),
                        argv: false,
                        words: vec![ExactText::new("ls".to_owned())],
                    }],
                    missing_bytes,
                    missing_words: 0,
                })),
            );
            let said = view
                .content(ApprovalId(1))
                .and_then(|content| view_notice(content, ExactSurface::AsksHub, false));
            assert_eq!(said, cut.then_some(CUT_NOTICE));
        }
    }
}
