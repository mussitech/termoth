//! What the collapsed card of an approval previews, and what it says about why it waits.

use std::ops::Range;

use gpui::{Div, HighlightStyle, ParentElement, SharedString, Styled, StyledText, div};
use termoth_protocol::QUESTION_TOOLS;
use termoth_ui::TermothTheme;

use crate::chrome::asks_hub::ask_preview_box;
use crate::chrome::{mono_metric_font, without_ligatures};
use crate::exact_view::{ExactLines, SegmentKind, SpanKind};

/// Whether the redacted text of an approval leaves out part of what runs, so that only the exact
/// command says what is approved.
#[must_use]
pub(crate) fn hides_text(redacted: &str) -> bool {
    redacted.contains("[REDACTED:")
        || redacted.contains("hidden text that may contain another command")
}

/// `command` without the notice line that `title` already opens with, so that the one line of a
/// preview reaches the command.
#[must_use]
pub(crate) fn without_titled_notice<'a>(title: &str, command: &'a str) -> &'a str {
    match command.split_once('\n') {
        Some((notice, rest))
            if notice.starts_with("[not shown: ")
                && title.starts_with(notice)
                && !rest.trim().is_empty() =>
        {
            rest
        }
        _ => command,
    }
}

/// Whether the title of a hook approval says that its tool is the one that asks for a plan to be
/// approved: `<event> ExitPlanMode`, or `ExitPlanMode: <description>`, after any notices.
#[must_use]
pub(crate) fn is_plan_title(title: &str) -> bool {
    let mut words = after_notices(title).split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("ExitPlanMode:"), _, _) => true,
        (Some(event), Some("ExitPlanMode"), None) => !event.ends_with(':'),
        _ => false,
    }
}

/// `title` without the notices that lead it. A folder in one may hold brackets of its own.
fn after_notices(mut title: &str) -> &str {
    while title.starts_with('[') {
        let mut depth = 0usize;
        let end = title.char_indices().find(|(_, ch)| {
            match ch {
                '[' => depth += 1,
                ']' => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0
        });
        let Some(rest) = end.and_then(|(at, _)| title.get(at + 1..)) else {
            break;
        };
        title = rest.trim_start();
    }
    title
}

/// Whether a title names a tool that asks the person something, which no level answers for them.
#[must_use]
pub(crate) fn is_question_title(title: &str) -> bool {
    let named = match title.split_once("] ") {
        Some((_, rest)) if title.starts_with('[') => rest,
        _ => title,
    };
    named
        .split_whitespace()
        .take(2)
        .any(|word| QUESTION_TOOLS.contains(&word.trim_end_matches(':')))
}

/// The exact command on one line, as the redacted text writes one: arguments quoted as a shell
/// reads them, and each part led by its field when there are several.
pub(crate) fn one_line_of(lines: &ExactLines) -> (String, Vec<(Range<usize>, SpanKind)>) {
    let mut text = String::new();
    let mut spans = Vec::new();
    let fields = lines
        .segments
        .iter()
        .filter(|segment| segment.kind == SegmentKind::Field)
        .count();
    for segment in &lines.segments {
        let word = match segment.kind {
            SegmentKind::Field if fields < 2 => continue,
            SegmentKind::Field => None,
            SegmentKind::Word(place) => Some(place),
        };
        if !text.is_empty() {
            text.push(' ');
        }
        // An empty argument reads as in the redacted text, not as the card's `(empty)` sign.
        if word.flatten().is_some()
            && segment.text == "(empty)"
            && matches!(segment.spans.as_slice(), [(_, SpanKind::Sign)])
        {
            text.push_str("''");
            continue;
        }
        let quoted = word.flatten().is_some()
            && (segment.text.is_empty() || !segment.text.bytes().all(is_safe_unquoted));
        if quoted {
            text.push('\'');
        }
        for (span, kind) in &segment.spans {
            let start = text.len();
            let piece = segment.text.get(span.clone()).unwrap_or_default();
            let piece = piece.replace('\n', " ");
            if quoted {
                text.push_str(&piece.replace('\'', "'\\''"));
            } else {
                text.push_str(&piece);
            }
            spans.push((start..text.len(), *kind));
        }
        if quoted {
            text.push('\'');
        }
        if word.is_none() {
            text.push(':');
        }
    }
    (text, spans)
}

/// What a POSIX shell reads as itself, as the hook quotes an argument list.
const fn is_safe_unquoted(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b',' | b'='
        )
}

/// The preview box holding the exact command, with its hidden characters marked, and the line it
/// shows.
pub(crate) fn render_exact_preview(
    theme: &TermothTheme,
    lines: &ExactLines,
) -> (Div, SharedString) {
    let (line, spans) = one_line_of(lines);
    let line = SharedString::from(line);
    let highlights: Vec<_> = spans
        .into_iter()
        .filter_map(|(span, kind)| {
            let (color, background) = match kind {
                SpanKind::Text => return None,
                SpanKind::Mark => (theme.colors.erro, Some(theme.colors.erro.alpha(0.18))),
                SpanKind::Sign => (theme.colors.apagado, None),
            };
            let highlight = HighlightStyle {
                color: Some(color),
                background_color: background,
                ..HighlightStyle::default()
            };
            Some((span, highlight))
        })
        .collect();
    // A ligature would draw `!=` and its like as signs that are not in the command.
    let font = without_ligatures(mono_metric_font(theme).0);
    let text = StyledText::new(line.clone()).with_highlights(highlights);
    let preview = ask_preview_box(theme)
        .font(font)
        .child(div().w_full().truncate().child(text));
    (preview, line)
}
