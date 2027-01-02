//! Paths written for a shell's command line, as when files are dropped on a terminal.
//!
//! Nothing here ever writes a line break: what is typed waits for the person to run it.

use std::path::PathBuf;

pub use termoth_protocol::Quoting;
use termoth_protocol::{may_host_an_agent, reads_dropped_paths};

/// The paths as one line, each followed by a space, and how many were left out: a name with a
/// line break or another control character is never typed, nor one that cannot be written
/// whole.
#[must_use]
pub fn quoted_paths(paths: &[PathBuf], quoting: Quoting) -> (String, usize) {
    typed(paths, |path| quoted(path, quoting))
}

/// The line for files dropped where `program` reads: quoted for a known shell, escaped as a
/// terminal does for an agent. `agent` is the app's own word that the terminal runs one, which
/// names a runtime or a version number; `node` that turned on bracketed paste counts too. Anything
/// else, as an editor or `ssh`, and no answer, gets only names that every shell reads as written.
#[must_use]
pub fn dropped_paths(
    paths: &[PathBuf],
    program: Option<&str>,
    agent: bool,
    bracketed: bool,
) -> (String, usize) {
    let Some(program) = program else {
        return quoted_paths_for_unknown_shell(paths);
    };
    if let Some(quoting) = Quoting::of_shell(program) {
        quoted_paths(paths, quoting)
    } else if reads_dropped_paths(program)
        || (agent && may_host_an_agent(program))
        || (bracketed && is_node(program))
    {
        typed(paths, for_program)
    } else {
        quoted_paths_for_unknown_shell(paths)
    }
}

/// Agents installed through `npm` run as `node`, and take pasted text. No escaped or quoted name
/// can call anything in JavaScript, should it be a REPL instead. Not `bun` or `deno`: no such
/// agent is known, and their prompts may take pasted text too.
fn is_node(program: &str) -> bool {
    program.eq_ignore_ascii_case("node") || program.eq_ignore_ascii_case("node.exe")
}

fn typed(paths: &[PathBuf], word: impl Fn(&str) -> Option<String>) -> (String, usize) {
    let mut line = String::new();
    let mut left_out = 0;
    for path in paths {
        match path.to_str().filter(|path| writable(path)).and_then(&word) {
            Some(word) => {
                line.push_str(&word);
                line.push(' ');
            }
            None => left_out += 1,
        }
    }
    (line, left_out)
}

fn writable(path: &str) -> bool {
    let acts = |ch: char| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}');
    !path.is_empty() && !path.chars().any(acts)
}

/// A backslash before each character a shell would act on, as a macOS terminal types a drop.
#[cfg(not(windows))]
fn for_program(path: &str) -> Option<String> {
    let mut word = String::new();
    for ch in path.chars() {
        if " \\\"'`$%&|;<>()[]{}*?!#~^".contains(ch) {
            word.push('\\');
        }
        word.push(ch);
    }
    Some(word)
}

/// Double quotes, as a Windows terminal types a drop. Nothing that would run were a shell to
/// read it after all: a subexpression, a backtick, a quote that closes, or `cmd`'s `%NAME%`.
#[cfg(windows)]
fn for_program(path: &str) -> Option<String> {
    let closes = path.contains(['"', '`', '\u{201c}', '\u{201d}', '\u{201e}']);
    if closes || path.contains("$(") || path.matches('%').count() > 1 {
        return None;
    }
    let plain = |ch: char| ch.is_ascii_alphanumeric() || "/\\:._-".contains(ch);
    Some(if path.chars().all(plain) {
        path.to_owned()
    } else {
        format!("\"{path}\"")
    })
}

/// Leaves out a name that some shell would not take as written inside the quotes.
fn quoted_paths_for_unknown_shell(paths: &[PathBuf]) -> (String, usize) {
    // A backslash separates folders on Windows, where `cmd` does not know single quotes and
    // every shell reads double quotes. Elsewhere every shell reads single quotes, but a remote
    // `cmd`, as behind `ssh`, runs what follows `&` and its like.
    let (special, quoting) = if cfg!(windows) {
        ("'\"`$%!&|<>^", Quoting::Cmd)
    } else {
        ("'\"`$%!\\&|<>^", Quoting::Posix)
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
    let (line, left_out) = quoted_paths(&safe, quoting);
    (line, left_out + paths.len() - safe.len())
}

fn quoted(path: &str, quoting: Quoting) -> Option<String> {
    // `cmd` expands `%NAME%` even inside quotes.
    if quoting == Quoting::Cmd && path.contains(['%', '"']) {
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
        for quoting in [Quoting::Posix, Quoting::PowerShell, Quoting::Cmd] {
            let (typed, left_out) = quoted_paths(&[PathBuf::from("a\nrm x")], quoting);
            assert_eq!((typed.as_str(), left_out), ("", 1));
        }
    }

    /// Quoting for one shell lets a crafted name run in another: only a known reader gets a
    /// name with anything a shell acts on.
    #[test]
    fn a_drop_is_typed_for_who_reads_it() {
        const NAMES: [&str; 6] = [
            "Bob's notes.pdf",
            "Tom & Jerry.pdf",
            "100%.png",
            "Preço $5 (1).png",
            "a b",
            "a\nrm x",
        ];
        let paths: Vec<PathBuf> = NAMES.iter().map(PathBuf::from).collect();
        // What a program that is no shell gets: every name but the one with a line break.
        let program = if cfg!(windows) {
            "\"Bob's notes.pdf\" \"Tom & Jerry.pdf\" \"100%.png\" \"Preço $5 (1).png\" \"a b\" "
        } else {
            "Bob\\'s\\ notes.pdf Tom\\ \\&\\ Jerry.pdf 100\\%.png Preço\\ \\$5\\ \\(1\\).png a\\ b "
        };
        let unsure = if cfg!(windows) { "\"a b\" " } else { "'a b' " };
        // (in front, the app sees an agent, bracketed paste is on, typed, left out)
        let cases = [
            (Some("claude"), false, false, program, 1),
            (Some("codex.exe"), false, false, program, 1),
            (Some("agy"), false, false, program, 1),
            (Some("gemini"), false, false, program, 1),
            (Some("node"), true, false, program, 1),
            (Some("2.1.5"), true, false, program, 1),
            (Some("node"), false, true, program, 1),
            (Some("node.exe"), false, true, program, 1),
            (Some("node"), false, false, unsure, 5),
            (Some("bun"), false, true, unsure, 5),
            (Some("deno"), false, true, unsure, 5),
            (Some("vim"), true, true, unsure, 5),
            (Some("emacs"), false, true, unsure, 5),
            (Some("ssh"), true, true, unsure, 5),
            (Some("tmux"), false, true, unsure, 5),
            (None, true, true, unsure, 5),
        ];
        for (front, agent, bracketed, expected, left_out) in cases {
            let typed = dropped_paths(&paths, front, agent, bracketed);
            assert_eq!(
                (typed.0.as_str(), typed.1),
                (expected, left_out),
                "{front:?} {agent} {bracketed}"
            );
        }
        assert_eq!(dropped_paths(&paths, Some("-zsh"), false, false).1, 1);
        for name in ["a & b", "a | b", "a < b", "a > b", "a ^ b"] {
            assert_eq!(
                dropped_paths(&[PathBuf::from(name)], Some("ssh"), false, false).1,
                1,
                "{name}"
            );
        }
    }
}
