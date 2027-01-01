//! The exact command of an open approval: what will run, with nothing hidden or altered.
//!
//! It lives only in memory while the approval is open. No type here has `Display`, and `Debug`
//! prints sizes only, so the text cannot reach a log or the store by mistake.

use core::fmt;

use serde::{Deserialize, Serialize};

/// First `Pong` `proto_minor` of a daemon that answers
/// [`crate::ClientMessage::GetExactCommand`]. Same rule as [`crate::DAEMON_INFO_MIN_MINOR`].
pub const EXACT_COMMAND_MIN_MINOR: u16 = 8;

/// Most text bytes kept of one exact command. The rest is counted in
/// [`ExactCommand::missing_bytes`].
pub const MAX_EXACT_COMMAND_BYTES: usize = 64 * 1024;

/// Most strings kept of one exact command, which bounds a list of empty arguments.
pub const MAX_EXACT_WORDS: usize = 4096;

const MAX_EXACT_FIELD_BYTES: usize = 32;

/// Unredacted text. Never write it to a terminal, a log, a file or a notification.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactText(String);

impl ExactText {
    #[must_use]
    pub const fn new(text: String) -> Self {
        Self(text)
    }

    /// The raw text, to be drawn through `termoth_redact::display_pieces`.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ExactText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ExactText({} bytes)", self.0.len())
    }
}

/// One field of the tool call that holds a command or its arguments.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactPart {
    /// The field name in the hook payload, such as `command` or `args`.
    pub field: String,
    /// `words` are the items of a list; otherwise it holds one string.
    pub argv: bool,
    pub words: Vec<ExactText>,
}

impl fmt::Debug for ExactPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExactPart")
            .field("field_len", &self.field.len())
            .field("argv", &self.argv)
            .field("words", &self.words)
            .finish()
    }
}

/// The command fields of one tool call, byte for byte.
///
/// It covers command and argument fields only. Anything else that changes what runs, such as the
/// environment, the shell or the working folder, is not in it: a screen that shows it must keep the
/// approval's "not shown" and "conflicting" notices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactCommand {
    pub parts: Vec<ExactPart>,
    /// Text bytes that were cut off.
    pub missing_bytes: u64,
    /// Whole strings that were left out.
    pub missing_words: u64,
}

impl ExactCommand {
    /// `false` when anything was cut: never present it as the whole command then.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.missing_bytes == 0 && self.missing_words == 0
    }

    /// Applies the size limits, counting what they remove. What is kept is copied into exactly
    /// sized allocations, so that nothing of the removed text stays held. `None` for a field name
    /// that is not a plain identifier, or when there is nothing to show or to report as missing.
    #[must_use]
    pub fn bounded(self) -> Option<Self> {
        let mut bytes_left = MAX_EXACT_COMMAND_BYTES;
        let mut words_left = MAX_EXACT_WORDS;
        let mut full = false;
        let (mut missing_bytes, mut missing_words) = (0_usize, 0_usize);
        let mut parts = Vec::new();
        for part in self.parts {
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
            if part.field.len() > MAX_EXACT_FIELD_BYTES || !part.field.bytes().all(plain) {
                return None;
            }
            let mut words = Vec::new();
            for word in part.words {
                let len = word.0.len();
                if !full && words_left > 0 {
                    let end = word.0.floor_char_boundary(bytes_left.min(len));
                    full = end < len;
                    if (end > 0 || !full)
                        && let Some(kept) = word.0.get(..end)
                    {
                        bytes_left -= end;
                        words_left -= 1;
                        missing_bytes += len - end;
                        words.push(ExactText(kept.to_owned()));
                        continue;
                    }
                }
                full = true;
                missing_bytes += len;
                missing_words += 1;
            }
            // An empty list from the start is not a command.
            if !words.is_empty() {
                parts.push(ExactPart {
                    field: part.field.as_str().to_owned(),
                    argv: part.argv,
                    words: words.into_boxed_slice().into_vec(),
                });
            }
        }
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let bounded = Self {
            parts: parts.into_boxed_slice().into_vec(),
            missing_bytes: self.missing_bytes.saturating_add(count(missing_bytes)),
            missing_words: self.missing_words.saturating_add(count(missing_words)),
        };
        (!bounded.parts.is_empty() || !bounded.is_complete()).then_some(bounded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_the_limits_is_incomplete_and_holds_no_more_than_them() {
        const LONG: usize = 4 * MAX_EXACT_COMMAND_BYTES;
        // Words, their length, and the words and bytes reported as missing.
        let cases = [
            (1, LONG, 0, LONG - MAX_EXACT_COMMAND_BYTES),
            (4 * MAX_EXACT_WORDS, 0, 3 * MAX_EXACT_WORDS, 0),
            (3, MAX_EXACT_COMMAND_BYTES, 2, 2 * MAX_EXACT_COMMAND_BYTES),
        ];
        for (words, len, missing_words, missing_bytes) in cases {
            let part = ExactPart {
                field: "args".to_owned(),
                argv: true,
                words: vec![ExactText::new("a".repeat(len)); words],
            };
            let command = ExactCommand {
                parts: vec![part],
                missing_bytes: 0,
                missing_words: 0,
            };
            let Some(bounded) = command.bounded() else {
                panic!("nothing kept of {words} words");
            };
            assert!(!bounded.is_complete());
            assert_eq!(bounded.missing_words, missing_words as u64);
            assert_eq!(bounded.missing_bytes, missing_bytes as u64);
            assert!(bounded.parts.capacity() == 1);
            for part in &bounded.parts {
                assert!(part.words.capacity() <= MAX_EXACT_WORDS);
                let held: usize = part.words.iter().map(|word| word.0.capacity()).sum();
                assert!(held <= MAX_EXACT_COMMAND_BYTES);
            }
        }
    }
}
