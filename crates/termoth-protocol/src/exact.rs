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

    /// Applies the size limits, counting what they remove. `None` for a field name that is not a
    /// plain identifier, or when there is nothing to show or to report as missing.
    #[must_use]
    pub fn bounded(mut self) -> Option<Self> {
        let mut bytes_left = MAX_EXACT_COMMAND_BYTES;
        let mut words_left = MAX_EXACT_WORDS;
        let mut full = false;
        let (mut missing_bytes, mut missing_words) = (0_usize, 0_usize);
        for part in &mut self.parts {
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
            if part.field.len() > MAX_EXACT_FIELD_BYTES || !part.field.bytes().all(plain) {
                return None;
            }
            part.words.retain_mut(|word| {
                let len = word.0.len();
                if !full && words_left > 0 {
                    if len <= bytes_left {
                        bytes_left -= len;
                        words_left -= 1;
                        return true;
                    }
                    full = true;
                    let end = word.0.floor_char_boundary(bytes_left);
                    if end > 0 {
                        word.0.truncate(end);
                        missing_bytes += len - end;
                        return true;
                    }
                }
                full = true;
                missing_bytes += len;
                missing_words += 1;
                false
            });
        }
        // An empty list from the start is not a command.
        self.parts.retain(|part| !part.words.is_empty());
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        self.missing_bytes = self.missing_bytes.saturating_add(count(missing_bytes));
        self.missing_words = self.missing_words.saturating_add(count(missing_words));
        (!self.parts.is_empty() || !self.is_complete()).then_some(self)
    }
}
