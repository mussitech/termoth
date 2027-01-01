//! Splits unredacted text into pieces to draw, so that no character vanishes on screen.

use crate::is_unsafe_invisible_or_control;

/// Why a character is drawn as a mark with its code point instead of as itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkedKind {
    /// C0 or C1 control, tab and carriage return included.
    Control,
    /// Changes the direction text is drawn in.
    Bidi,
    /// Draws nothing, or looks like a plain space without being one.
    Invisible,
}

/// One piece of text to draw, in order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TextPiece<'a> {
    /// Holds no control, bidirectional or invisible character.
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

fn marked_kind(ch: char) -> Option<MarkedKind> {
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
        _ => None,
    }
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
            "",
        ] {
            let mut rebuilt = String::new();
            for piece in display_pieces(text) {
                match piece {
                    TextPiece::Text(plain) => {
                        assert!(!plain.chars().any(is_unsafe_invisible_or_control));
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
