//! The exact command of the one open approval card.
//!
//! This state is the only place the app keeps that unredacted text. It is dropped as soon as
//! [`ExactViewState::sync`] sees that the card is no longer the one on screen. `Debug` prints sizes
//! only, and nothing here has `Display`.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use termoth_protocol::{ApprovalId, ExactCommand};
use termoth_redact::{TextPiece, display_pieces};

/// One approval as the daemon knows it, on one connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExactTarget {
    pub approval_id: ApprovalId,
    pub digest: [u8; 32],
    pub connection_generation: u64,
}

/// The daemon's answer to one request.
#[derive(Debug)]
pub enum ExactReply {
    Command(Box<ExactCommand>),
    /// The daemon has no exact command for this approval.
    Unavailable,
    /// The request itself failed.
    Failed,
}

/// What one stretch of a drawn row is, so that a mark never reads as text of the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    Text,
    /// A character drawn as its code point.
    Mark,
    /// A sign added by the screen: the end of a real line, or an empty argument.
    Sign,
}

/// One row of the block.
#[derive(Clone, PartialEq, Eq)]
pub enum ExactRow {
    /// The payload field the next rows come from.
    Field(String),
    /// One string of the command. `number` is its place in an argument list.
    Word {
        number: Option<usize>,
        text: String,
        spans: Vec<(Range<usize>, SpanKind)>,
    },
}

impl fmt::Debug for ExactRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field(name) => write!(f, "Field({} bytes)", name.len()),
            Self::Word { text, .. } => write!(f, "Word({} bytes)", text.len()),
        }
    }
}

/// A command prepared for drawing.
#[derive(Debug, PartialEq, Eq)]
pub struct ExactLines {
    pub rows: Vec<ExactRow>,
    missing_bytes: u64,
    missing_words: u64,
}

impl ExactLines {
    fn new(command: &ExactCommand) -> Self {
        let mut rows = Vec::new();
        for part in &command.parts {
            let (name, _) = drawn(&part.field);
            rows.push(ExactRow::Field(name));
            for (index, word) in part.words.iter().enumerate() {
                let (text, spans) = drawn(word.expose());
                rows.push(ExactRow::Word {
                    number: part.argv.then_some(index + 1),
                    text,
                    spans,
                });
            }
        }
        Self {
            rows,
            missing_bytes: command.missing_bytes,
            missing_words: command.missing_words,
        }
    }

    /// The warning for a command that was cut, `None` only when all of it is here.
    #[must_use]
    pub fn missing_notice(&self) -> Option<String> {
        (self.missing_bytes > 0 || self.missing_words > 0).then(|| {
            format!(
                "INCOMPLETE, NOT THE WHOLE COMMAND: {} bytes not shown, {} arguments left out entirely",
                self.missing_bytes, self.missing_words
            )
        })
    }
}

/// `text` with every character that could hide or reorder something written out.
fn drawn(text: &str) -> (String, Vec<(Range<usize>, SpanKind)>) {
    let mut out = String::new();
    let mut spans = Vec::new();
    let mut push = |kind: SpanKind, piece: &str| {
        let start = out.len();
        out.push_str(piece);
        spans.push((start..out.len(), kind));
    };
    for piece in display_pieces(text) {
        match piece {
            TextPiece::Text(plain) => push(SpanKind::Text, plain),
            TextPiece::LineBreak => {
                push(SpanKind::Sign, "↵");
                push(SpanKind::Text, "\n");
            }
            TextPiece::Marked { ch, .. } => {
                push(SpanKind::Mark, &format!("‹U+{:04X}›", u32::from(ch)));
            }
        }
    }
    if text.is_empty() {
        push(SpanKind::Sign, "(empty)");
    }
    (out, spans)
}

/// What the open card shows in place of the exact command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExactContent {
    Loading,
    Ready(Arc<ExactLines>),
    Unavailable,
    Failed,
}

/// The exact command held for the open card, if any.
#[derive(Debug, Default)]
pub struct ExactViewState {
    held: Option<(ExactTarget, ExactContent)>,
}

impl ExactViewState {
    /// Makes the held command match the card on screen, dropping any other. Returns the target to
    /// request, when it is a new one.
    pub fn sync(&mut self, target: Option<ExactTarget>) -> Option<ExactTarget> {
        if self.held.as_ref().map(|(held, _)| *held) == target {
            return None;
        }
        self.held = target.map(|target| (target, ExactContent::Loading));
        target
    }

    /// Takes a reply only for the card still waiting for it; a late one is ignored.
    pub fn apply(&mut self, target: ExactTarget, reply: ExactReply) {
        if let Some((held, content)) = self.held.as_mut()
            && *held == target
            && *content == ExactContent::Loading
        {
            *content = match reply {
                ExactReply::Command(command) => {
                    ExactContent::Ready(Arc::new(ExactLines::new(&command)))
                }
                ExactReply::Unavailable => ExactContent::Unavailable,
                ExactReply::Failed => ExactContent::Failed,
            };
        }
    }

    /// The content for `approval_id`, if it is the one held.
    #[must_use]
    pub fn content(&self, approval_id: ApprovalId) -> Option<&ExactContent> {
        self.held
            .as_ref()
            .filter(|(held, _)| held.approval_id == approval_id)
            .map(|(_, content)| content)
    }
}

#[cfg(test)]
mod tests {
    use termoth_protocol::{ExactPart, ExactText};

    use super::*;

    fn target(id: u64) -> ExactTarget {
        ExactTarget {
            approval_id: ApprovalId(id),
            digest: [1; 32],
            connection_generation: 1,
        }
    }

    fn reply(missing_bytes: u64) -> ExactReply {
        ExactReply::Command(Box::new(ExactCommand {
            parts: vec![ExactPart {
                field: "command".to_owned(),
                argv: false,
                words: vec![ExactText::new("ls".to_owned())],
            }],
            missing_bytes,
            missing_words: 0,
        }))
    }

    #[test]
    fn a_late_reply_is_ignored_and_the_text_goes_with_the_card() {
        let mut view = ExactViewState::default();
        view.sync(Some(target(1)));
        view.sync(Some(target(2)));
        view.apply(target(1), reply(0));
        assert_eq!(view.content(ApprovalId(2)), Some(&ExactContent::Loading));
        assert_eq!(view.content(ApprovalId(1)), None);

        view.apply(target(2), reply(0));
        view.sync(None);
        view.apply(target(2), reply(0));
        assert_eq!(view.content(ApprovalId(2)), None);
    }

    #[test]
    fn a_cut_command_always_carries_its_warning() {
        for (missing_bytes, warned) in [(0, false), (7, true)] {
            let mut view = ExactViewState::default();
            view.sync(Some(target(1)));
            view.apply(target(1), reply(missing_bytes));
            let Some(ExactContent::Ready(lines)) = view.content(ApprovalId(1)) else {
                panic!("no command held");
            };
            assert_eq!(lines.missing_notice().is_some(), warned);
        }
    }
}
