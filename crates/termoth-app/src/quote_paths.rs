//! Paths written for a shell's command line, as when files are dropped on a terminal.
//!
//! Nothing here ever writes a line break: what is typed waits for the person to run it.

use std::path::PathBuf;

/// How the shell at the prompt reads a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quoting {
    /// `sh`, `bash`, `zsh` and `fish` alike.
    Posix,
    PowerShell,
    Cmd,
}

impl Quoting {
    /// From a program's name or path. A shell that is not known reads as the system's does.
    #[must_use]
    pub fn of_program(program: &str) -> Self {
        Self::of_shell(program).unwrap_or(if cfg!(windows) {
            Self::PowerShell
        } else {
            Self::Posix
        })
    }

    /// `None` for a program that is not a known shell.
    #[must_use]
    pub fn of_shell(program: &str) -> Option<Self> {
        let file = program.rsplit(['/', '\\']).next().unwrap_or_default();
        let name = file.trim_start_matches('-').to_ascii_lowercase();
        match name.strip_suffix(".exe").unwrap_or(&name) {
            "pwsh" | "powershell" => Some(Self::PowerShell),
            "cmd" => Some(Self::Cmd),
            "sh" | "bash" | "zsh" | "fish" | "dash" => Some(Self::Posix),
            _ => None,
        }
    }
}

/// The paths as one line, each followed by a space, and how many were left out: a name with a
/// line break or another control character is never typed, nor one that cannot be written
/// whole.
#[must_use]
pub fn quoted_paths(paths: &[PathBuf], quoting: Quoting) -> (String, usize) {
    let mut line = String::new();
    let mut left_out = 0;
    for path in paths {
        match path.to_str().and_then(|path| quoted(path, quoting)) {
            Some(word) => {
                line.push_str(&word);
                line.push(' ');
            }
            None => left_out += 1,
        }
    }
    (line, left_out)
}

/// As [`quoted_paths`] when what reads the line is not a known shell: a name that some shell
/// would not take as written is left out, whatever quotes `guess` puts around it.
#[must_use]
pub fn quoted_paths_for_unknown_shell(paths: &[PathBuf], guess: Quoting) -> (String, usize) {
    // A backslash separates folders on Windows, where `cmd` does not know single quotes.
    let special = if cfg!(windows) {
        "'\"`$%!&|<>^"
    } else {
        "'\"`$%!\\"
    };
    let safe: Vec<PathBuf> = paths
        .iter()
        .filter(|path| {
            path.to_str().is_some_and(|path| {
                !path.contains(|ch| special.contains(ch) || matches!(ch, '\u{2018}'..='\u{201f}'))
            })
        })
        .cloned()
        .collect();
    let (line, left_out) = quoted_paths(&safe, guess);
    (line, left_out + paths.len() - safe.len())
}

fn quoted(path: &str, quoting: Quoting) -> Option<String> {
    let acts = |ch: char| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}');
    // `cmd` expands `%NAME%` even inside quotes.
    let unwritable = quoting == Quoting::Cmd && path.contains(['%', '"']);
    if path.is_empty() || path.chars().any(acts) || unwritable {
        return None;
    }
    let plain = |ch: char| {
        ch.is_ascii_alphanumeric()
            || "/._-".contains(ch)
            || (quoting != Quoting::Posix && "\\:".contains(ch))
    };
    if path.chars().all(plain) {
        return Some(path.to_owned());
    }
    Some(match quoting {
        // A quote and a backslash stand outside the quotes: `fish` reads both as escapes inside.
        Quoting::Posix => {
            let mut word = String::from("'");
            for ch in path.chars() {
                match ch {
                    '\'' => word.push_str("'\\''"),
                    '\\' => word.push_str("'\\\\'"),
                    _ => word.push(ch),
                }
            }
            word.push('\'');
            word
        }
        // PowerShell ends the string at typographic quotes too.
        Quoting::PowerShell => {
            let mut word = String::from("'");
            for ch in path.chars() {
                if matches!(ch, '\'' | '\u{2018}'..='\u{201b}') {
                    word.push(ch);
                }
                word.push(ch);
            }
            word.push('\'');
            word
        }
        Quoting::Cmd => format!("\"{path}\""),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(path: &str, quoting: Quoting) -> String {
        quoted_paths(&[PathBuf::from(path)], quoting).0
    }

    #[test]
    fn a_dropped_name_stays_one_word_and_never_runs() {
        assert_eq!(
            line("/a/$(rm x);'b\\c", Quoting::Posix),
            "'/a/$(rm x);'\\''b'\\\\'c' "
        );
        assert_eq!(
            line("C:\\it's ’$x", Quoting::PowerShell),
            "'C:\\it''s ’’$x' "
        );
        assert_eq!(line("C:\\a & b", Quoting::Cmd), "\"C:\\a & b\" ");
        let names = [PathBuf::from("a b"), PathBuf::from("it's $(x)")];
        let (typed, left_out) = quoted_paths_for_unknown_shell(&names, Quoting::Posix);
        assert_eq!((typed.as_str(), left_out), ("'a b' ", 1));
        for quoting in [Quoting::Posix, Quoting::PowerShell, Quoting::Cmd] {
            let (typed, left_out) = quoted_paths(&[PathBuf::from("a\nrm x")], quoting);
            assert_eq!((typed.as_str(), left_out), ("", 1));
        }
    }
}
