//! Splits unredacted text into pieces to draw, so that no character vanishes from the screen or is
//! drawn out of the order it runs in.

use core::fmt::Write as _;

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
