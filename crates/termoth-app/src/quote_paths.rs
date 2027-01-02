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

/// The line for files dropped where `program` reads: quoted for it when it is a known shell.
/// Anything else, as an agent or `ssh`, and no answer, gets only names that every shell reads
/// as written.
#[must_use]
pub fn dropped_paths(paths: &[PathBuf], program: Option<&str>) -> (String, usize) {
    match program.and_then(Quoting::of_shell) {
        Some(quoting) => quoted_paths(paths, quoting),
        None => quoted_paths_for_unknown_shell(paths),
    }
}

/// Leaves out a name that some shell would not take as written inside the quotes.
fn quoted_paths_for_unknown_shell(paths: &[PathBuf]) -> (String, usize) {
    // A backslash separates folders on Windows, where `cmd` does not know single quotes and
    // every shell reads double quotes. Elsewhere every shell reads single quotes.
    let (special, quoting) = if cfg!(windows) {
        ("'\"`$%!&|<>^", Quoting::Cmd)
    } else {
        ("'\"`$%!\\", Quoting::Posix)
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
        for quoting in [Quoting::Posix, Quoting::PowerShell, Quoting::Cmd] {
            let (typed, left_out) = quoted_paths(&[PathBuf::from("a\nrm x")], quoting);
            assert_eq!((typed.as_str(), left_out), ("", 1));
        }
    }

    /// Quoting for one shell lets a crafted name run in another: who reads is asked at the
    /// drop, and an unsure answer types only what is safe everywhere.
    #[test]
    fn a_drop_is_quoted_for_the_program_in_front() {
        use termoth_daemon::{Front, FrontProcess, program_in_front};

        // (pid, parent, group, name); the pane's first process is 10.
        type Case = (
            &'static str,
            &'static [(u32, u32, u32, &'static str)],
            Front,
            Option<&'static str>,
        );
        let cases: [Case; 11] = [
            (
                "single shell",
                &[(10, 1, 10, "zsh")],
                Front::Group(10),
                Some("zsh"),
            ),
            (
                "helpers and a background job",
                &[
                    (10, 1, 10, "zsh"),
                    (11, 10, 11, "gitstatusd"),
                    (12, 10, 12, "sleep"),
                ],
                Front::Group(10),
                Some("zsh"),
            ),
            (
                "nested shell",
                &[(10, 1, 10, "zsh"), (11, 10, 11, "pwsh")],
                Front::Group(11),
                Some("pwsh"),
            ),
            (
                "program in front",
                &[(10, 1, 10, "zsh"), (11, 10, 11, "ssh")],
                Front::Group(11),
                Some("ssh"),
            ),
            (
                "script running a program",
                &[
                    (10, 1, 10, "zsh"),
                    (11, 10, 11, "bash"),
                    (12, 11, 11, "ssh"),
                ],
                Front::Group(11),
                None,
            ),
            ("leader gone", &[(10, 1, 10, "zsh")], Front::Group(99), None),
            (
                "windows single shell",
                &[(10, 1, 0, "pwsh.exe")],
                Front::Tree,
                Some("pwsh.exe"),
            ),
            (
                "windows nested shell",
                &[
                    (10, 1, 0, "pwsh.exe"),
                    (11, 10, 0, "cmd.exe"),
                    (12, 10, 0, "conhost.exe"),
                ],
                Front::Tree,
                Some("cmd.exe"),
            ),
            (
                "windows program in front",
                &[(10, 1, 0, "cmd.exe"), (11, 10, 0, "ssh.exe")],
                Front::Tree,
                Some("ssh.exe"),
            ),
            (
                "windows program with a shell of its own",
                &[
                    (10, 1, 0, "pwsh.exe"),
                    (11, 10, 0, "ssh.exe"),
                    (12, 11, 0, "cmd.exe"),
                ],
                Front::Tree,
                None,
            ),
            (
                "windows two children",
                &[
                    (10, 1, 0, "pwsh.exe"),
                    (11, 10, 0, "cmd.exe"),
                    (12, 10, 0, "node.exe"),
                ],
                Front::Tree,
                None,
            ),
        ];
        for (case, rows, front, expected) in cases {
            let processes: Vec<FrontProcess> = rows
                .iter()
                .map(|&(pid, parent, group, _)| FrontProcess {
                    pid,
                    parent: Some(parent),
                    group: Some(group),
                    start: u64::from(pid),
                })
                .collect();
            let name = |wanted| {
                let row = rows.iter().find(|row| row.0 == wanted)?;
                Some(row.3.to_owned())
            };
            let found = program_in_front(&processes, 10, front, name);
            assert_eq!(found.as_deref(), expected, "{case}");
        }
        let names = [PathBuf::from("a b"), PathBuf::from("it's $(x)")];
        let everywhere = if cfg!(windows) { "\"a b\" " } else { "'a b' " };
        for program in [None, Some("ssh"), Some("claude")] {
            let (typed, left_out) = dropped_paths(&names, program);
            assert_eq!((typed.as_str(), left_out), (everywhere, 1), "{program:?}");
        }
        assert_eq!(dropped_paths(&names, Some("-zsh")).1, 0);
    }
}
