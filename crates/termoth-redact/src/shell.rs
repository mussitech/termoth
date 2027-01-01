//! Keeps a shell operator, and the command after it, out of a hidden shell value.

use std::borrow::Cow;

use crate::Redactor;

#[derive(Clone, Copy)]
enum Break {
    /// Ends a command: a space before it changes nothing that runs.
    Operator,
    /// Starts a command inside a word, where only an empty quote changes nothing that runs.
    Substitution,
}

enum Frame {
    Double,
    Backtick,
    Brace,
    /// `runs` is set for a subshell or substitution, whose `)` ends a command.
    Paren {
        runs: bool,
    },
}

impl Redactor {
    /// `script` with a break before each unquoted operator that the unquoted secret rule would
    /// read as part of an assigned value. Only for text a POSIX shell runs: elsewhere the same
    /// characters belong to the secret. Quotes, escapes, comments and here-document bodies are
    /// left alone.
    #[must_use]
    pub fn separate_shell_values<'a>(&self, script: &'a str) -> Cow<'a, str> {
        let mut out = String::new();
        let mut copied = 0usize;
        let mut from = 0usize;
        for (at, kind) in shell_breaks(script) {
            let segment = script.get(from..at).unwrap_or_default();
            from = at;
            if !self.open_env_value.is_match(segment) {
                continue;
            }
            let before = segment.trim_end();
            // After a bare `=` a space would not stop the value rule, which skips blanks.
            let (position, text) = if before.ends_with('=') {
                (at - segment.len() + before.len(), "''")
            } else if before.len() < segment.len() {
                continue;
            } else if matches!(kind, Break::Operator) {
                (at, " ")
            } else {
                (at, "''")
            };
            // A blank line after a bare `=` ends at the same `=`.
            if position < copied || (position == copied && !out.is_empty()) {
                continue;
            }
            out.push_str(script.get(copied..position).unwrap_or_default());
            out.push_str(text);
            copied = position;
        }
        if out.is_empty() {
            return Cow::Borrowed(script);
        }
        out.push_str(script.get(copied..).unwrap_or_default());
        Cow::Owned(out)
    }
}

/// Where each unquoted operator of a POSIX shell script starts, in one pass. In doubt there is
/// none, so that the text after stays part of the value.
fn shell_breaks(script: &str) -> Vec<(usize, Break)> {
    let bytes = script.as_bytes();
    let mut breaks = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut here_document = false;
    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        let next = bytes.get(i + 1).copied();
        let previous = i.checked_sub(1).and_then(|p| bytes.get(p)).copied();
        let double_quoted = matches!(stack.last(), Some(Frame::Double));
        let mut step = 1;
        match (b, next) {
            (b'\\', _) => step = 2,
            (b'$', Some(b'(')) if bytes.get(i + 2) == Some(&b'(') => {
                stack.extend([Frame::Paren { runs: false }, Frame::Paren { runs: false }]);
                step = 3;
            }
            (b'$', Some(b'(')) => {
                // Inside double quotes it is part of a quoted value, which stays hidden whole.
                if !double_quoted {
                    breaks.push((i, Break::Substitution));
                }
                stack.push(Frame::Paren { runs: true });
                step = 2;
            }
            (b'$', Some(b'{')) => {
                stack.push(Frame::Brace);
                step = 2;
            }
            (b'`', _) if matches!(stack.last(), Some(Frame::Backtick)) => {
                breaks.push((i, Break::Operator));
                stack.pop();
            }
            // A backtick with no partner is taken as part of the value.
            (b'`', _) if script.get(i + 1..).is_some_and(|rest| rest.contains('`')) => {
                if !double_quoted {
                    breaks.push((i, Break::Substitution));
                }
                stack.push(Frame::Backtick);
            }
            (b'"', _) if double_quoted => {
                stack.pop();
            }
            _ if double_quoted => {}
            (b'"', _) => stack.push(Frame::Double),
            (b'\'', _) => step = single_quoted_len(bytes, i, previous == Some(b'$')),
            (b'#', _) if previous.is_none_or(|p| b" \t\r\n;&|(".contains(&p)) => {
                step = bytes
                    .iter()
                    .skip(i)
                    .take_while(|&&c| !matches!(c, b'\r' | b'\n'))
                    .count();
            }
            (b'}', _) if matches!(stack.last(), Some(Frame::Brace)) => {
                stack.pop();
            }
            _ if matches!(stack.last(), Some(Frame::Brace)) => {}
            (b'<' | b'>', Some(b'(')) => {
                breaks.push((i, Break::Substitution));
                stack.push(Frame::Paren { runs: true });
                step = 2;
            }
            (b'<', Some(b'<')) if bytes.get(i + 2) == Some(&b'<') => step = 3,
            (b'<', Some(b'<')) => {
                here_document = true;
                step = 2;
            }
            (b'(', _) => {
                let runs = script.get(..i).is_some_and(|head| {
                    let head = head.trim_end_matches([' ', '\t']);
                    head.is_empty() || head.ends_with(['\n', ';', '&', '|', '('])
                });
                stack.push(Frame::Paren { runs });
            }
            (b')', _) => {
                if let Some(&Frame::Paren { runs }) = stack.last() {
                    if runs {
                        breaks.push((i, Break::Operator));
                    }
                    stack.pop();
                }
            }
            (b'\n', _) | (b'\r', Some(b'\n')) => {
                breaks.push((i, Break::Operator));
                // Every later line may be a here-document body.
                if here_document {
                    break;
                }
                step = if b == b'\r' { 2 } else { 1 };
            }
            (b';' | b'&' | b'|', _) => {
                let redirect = match b {
                    b'&' => matches!(previous, Some(b'<' | b'>')) || next == Some(b'>'),
                    b'|' => previous == Some(b'>'),
                    _ => false,
                };
                if !redirect {
                    breaks.push((i, Break::Operator));
                    step = if next == Some(b) { 2 } else { 1 };
                }
            }
            _ => {}
        }
        i = i.saturating_add(step);
    }
    breaks
}

/// Bytes of the single-quoted text opened at `start`, or of all that is left when never closed.
fn single_quoted_len(bytes: &[u8], start: usize, escapes: bool) -> usize {
    let mut i = start + 1;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'\\' if escapes => i += 2,
            b'\'' => return i + 1 - start,
            _ => i += 1,
        }
    }
    bytes.len() - start
}
