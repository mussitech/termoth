//! Splits unredacted text into pieces to draw, so that no character vanishes from the screen or is
//! drawn out of the order it runs in.

use core::fmt::Write as _;
use std::borrow::Cow;

use crate::is_unsafe_invisible_or_control;

/// Why a character is drawn as a mark with its code point instead of as itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkedKind {
    /// C0 or C1 control, tab and carriage return included.
    Control,
    /// Changes the direction text is drawn in: a control, or a right-to-left letter or digit.
    Bidi,
    /// Draws nothing, looks like a plain space without being one, or is drawn across the character
    /// before it.
    Invisible,
}

/// One piece of text to draw, in order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TextPiece<'a> {
    /// Holds no control, bidirectional, right-to-left or invisible character, and no overlaying
    /// mark, so it is drawn left to right in the order given. Other combining marks are kept: they
    /// are drawn on the character before them and many of them can crowd it.
    Text(&'a str),
    /// A `\n`. A `\r` before it is a [`Self::Marked`] of its own.
    LineBreak,
    /// Draw its code point (`U+XXXX`), never the character.
    Marked { kind: MarkedKind, ch: char },
}

impl core::fmt::Debug for TextPiece<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Text(text) => write!(f, "Text({} bytes)", text.len()),
            Self::LineBreak => f.write_str("LineBreak"),
            Self::Marked { kind, .. } => write!(f, "Marked({kind:?})"),
        }
    }
}

pub(crate) fn marked_kind(ch: char) -> Option<MarkedKind> {
    match ch {
        '\u{061C}'
        | '\u{200E}'
        | '\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2066}'..='\u{2069}' => Some(MarkedKind::Bidi),
        _ if ch.is_control() => Some(MarkedKind::Control),
        // U+2800 is the blank braille pattern.
        _ if is_unsafe_invisible_or_control(ch)
            || ch == '\u{2800}'
            || ch != ' ' && ch.is_whitespace() =>
        {
            Some(MarkedKind::Invisible)
        }
        // The right-to-left blocks, whole: Hebrew, Arabic and the other scripts of their kind.
        '\u{0590}'..='\u{08FF}'
        | '\u{FB1D}'..='\u{FDFF}'
        | '\u{FE70}'..='\u{FEFF}'
        | '\u{10800}'..='\u{10FFF}'
        | '\u{1E800}'..='\u{1EFFF}' => Some(MarkedKind::Bidi),
        // Combining class 1, the overlays: they can turn `=` into a sign that reads otherwise.
        '\u{0334}'..='\u{0338}'
        | '\u{1CD4}'
        | '\u{1CE2}'..='\u{1CE8}'
        | '\u{20D2}'..='\u{20D3}'
        | '\u{20D8}'..='\u{20DA}'
        | '\u{20E5}'..='\u{20E6}'
        | '\u{20EA}'..='\u{20EB}'
        | '\u{16AF0}'..='\u{16AF4}'
        | '\u{1BC9E}'
        | '\u{1D167}'..='\u{1D169}' => Some(MarkedKind::Invisible),
        _ => None,
    }
}

/// The visible form of a [`TextPiece::Marked`] character inside a string.
pub(crate) fn push_mark(out: &mut String, ch: char) {
    // Writing to a `String` cannot fail.
    let _ = write!(out, "\u{27e8}U+{:04X}\u{27e9}", u32::from(ch));
}

/// Whether text a person reads shows `ch` as a mark. A tab and a line feed lay it out instead.
pub(crate) fn is_marked(ch: char) -> bool {
    !matches!(ch, '\t' | '\n') && marked_kind(ch).is_some()
}

/// The character a mark at the start of `text` stands for, and the mark's length in bytes. Only what
/// [`push_mark`] writes is one: the opening bracket, which a literal `\u{27e8}U+` is written with,
/// and the marked characters.
fn mark_at(text: &str) -> Option<(usize, char)> {
    let body = text.strip_prefix("\u{27e8}U+")?;
    let digits = body
        .bytes()
        .take(7)
        .take_while(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
        .count();
    if !(4..=6).contains(&digits) || !body.get(digits..)?.starts_with('\u{27e9}') {
        return None;
    }
    let ch = char::from_u32(u32::from_str_radix(body.get(..digits)?, 16).ok()?)?;
    let len = text.len() - body.len() + digits + '\u{27e9}'.len_utf8();
    (ch == '\u{27e8}' || is_marked(ch)).then_some((len, ch))
}

/// Marked text read back: each mark replaced by a character that reads as the marked one does.
pub(crate) struct Unmarked {
    pub(crate) text: String,
    /// Where `text` holds a stand-in, with the character it stands for, in order.
    pub(crate) stand_ins: Vec<(usize, char)>,
}

/// `None` when `text` holds no mark. Linear in its length.
///
/// An escape introducer would take the text after its mark with it, and a line separator would add a
/// break to the one that follows its mark, so both have a stand-in.
pub(crate) fn unmark(text: &str) -> Option<Unmarked> {
    let mut out = String::new();
    let mut stand_ins = Vec::new();
    let mut copied = 0;
    for (start, _) in text.match_indices('\u{27e8}') {
        let Some((len, ch)) = text.get(start..).and_then(mark_at) else {
            continue;
        };
        out.push_str(text.get(copied..start).unwrap_or_default());
        copied = start + len;
        let stand_in = match ch {
            '\r' | '\u{85}' | '\u{2028}' | '\u{2029}'
                if text
                    .get(copied..)
                    .is_some_and(|rest| rest.starts_with('\n')) =>
            {
                copied += 1;
                '\u{2028}'
            }
            '\r'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{1b}'
            | '\u{90}'
            | '\u{98}'
            | '\u{9b}'
            | '\u{9d}'..='\u{9f}' => '\u{1}',
            _ => ch,
        };
        if stand_in != ch {
            stand_ins.push((out.len(), ch));
        }
        out.push(stand_in);
    }
    if copied == 0 {
        return None;
    }
    out.push_str(text.get(copied..).unwrap_or_default());
    Some(Unmarked {
        text: out,
        stand_ins,
    })
}

/// `text` with each mark read back as a character that acts as the marked one, for rating it.
pub(crate) fn unmarked(text: &str) -> Cow<'_, str> {
    unmark(text).map_or(Cow::Borrowed(text), |found| Cow::Owned(found.text))
}

/// Whether marked text would hold a mark for `text`: a control, bidirectional, right-to-left or
/// invisible character other than a tab, a line feed and the `\r\n` of a line break.
#[must_use]
pub fn has_marked_characters(text: &str) -> bool {
    text.split("\r\n").any(|part| part.chars().any(is_marked))
}

/// The start of `text` in at most `max_bytes`, cut between characters and never inside a mark.
#[must_use]
pub fn truncate_at_mark(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = text.floor_char_boundary(max_bytes);
    let head = text.get(..end).unwrap_or_default();
    if let Some(start) = head.rfind('\u{27e8}')
        && text
            .get(start..)
            .and_then(mark_at)
            .is_some_and(|(len, _)| start + len > end)
    {
        end = start;
    }
    text.get(..end).unwrap_or_default()
}

/// Every character of `text` is in exactly one piece, in order. Linear in its length.
#[must_use]
pub fn display_pieces(text: &str) -> Vec<TextPiece<'_>> {
    let mut pieces = Vec::new();
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        let piece = if ch == '\n' {
            TextPiece::LineBreak
        } else if let Some(kind) = marked_kind(ch) {
            TextPiece::Marked { kind, ch }
        } else {
            continue;
        };
        if let Some(plain) = text.get(start..index).filter(|plain| !plain.is_empty()) {
            pieces.push(TextPiece::Text(plain));
        }
        pieces.push(piece);
        start = index + ch.len_utf8();
    }
    if let Some(plain) = text.get(start..).filter(|plain| !plain.is_empty()) {
        pieces.push(TextPiece::Text(plain));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Redactor;

    #[test]
    fn marked_text_passes_again_unchanged_and_is_never_cut_inside_a_mark()
    -> Result<(), crate::RedactError> {
        let redactor = Redactor::new()?;
        let raw =
            "a\r\n\rb\r\r\n\u{2028}\u{1b}[31m[x]\u{9b}y \u{1b}]z\u{7} \u{27e8}U+200B\u{27e9}\u{a0}";
        let (marked, _) = redactor.redact_and_mark(raw);
        assert_eq!(
            redactor.redact_and_sanitize(&marked, false, usize::MAX),
            marked
        );
        for max in 0..=marked.len() {
            let cut = truncate_at_mark(&marked, max);
            let last = cut.rfind('\u{27e8}').and_then(|at| cut.get(at..));
            assert!(last.is_none_or(|tail| tail.contains('\u{27e9}')), "{max}");
        }
        Ok(())
    }

    #[test]
    fn the_pieces_lose_no_character_and_plain_text_holds_nothing_hidden() {
        let every_char: String = (0..=u32::from(char::MAX))
            .filter_map(char::from_u32)
            .collect();
        for text in [
            every_char.as_str(),
            "a\r\nb\t\u{202e}c\u{200b}\u{1b}[2J\u{a0}",
            "a \u{5d0} \u{627}\u{660} \u{10800} =\u{338}",
            "",
        ] {
            let mut rebuilt = String::new();
            for piece in display_pieces(text) {
                match piece {
                    TextPiece::Text(plain) => {
                        assert!(!plain.chars().any(|ch| {
                            is_unsafe_invisible_or_control(ch)
                                || matches!(
                                    ch,
                                    '\u{338}' | '\u{5d0}' | '\u{627}' | '\u{660}' | '\u{10800}'
                                )
                        }));
                        rebuilt.push_str(plain);
                    }
                    TextPiece::LineBreak => rebuilt.push('\n'),
                    TextPiece::Marked { ch, .. } => rebuilt.push(ch),
                }
            }
            assert!(rebuilt == text);
        }
    }
}
