//! The shell commands Termoth knows to be harmless. The risk rating only names known dangers, so
//! "not flagged" is not "safe": a command is approved without a person only when it is one of the
//! few below, read strictly. Anything else, and anything this cannot read, waits.
//!
//! shortcut: a fixed list, grow it when a common harmless command keeps waiting.

use termoth_protocol::{ExactCommand, ExactPart};
use termoth_redact::RiskClassifier;

/// Tools that hand their command to a POSIX shell. PowerShell reads a line differently, and
/// `Monitor` runs on in the background.
const SHELL_TOOLS: [&str; 6] = [
    "Bash",
    "shell",
    "local_shell",
    "shell_command",
    "exec_command",
    "run_command",
];
const COMMAND_FIELDS: [&str; 3] = ["command", "cmd", "CommandLine"];
const SHELLS: [&str; 6] = ["bash", "sh", "zsh", "/bin/bash", "/bin/sh", "/bin/zsh"];
/// With letters and digits, every character a word may hold: no quote, escape, variable,
/// substitution, redirection, chaining, glob or line break.
const PUNCTUATION: &str = "_./=:,@+-~";

/// Whether the call of `tool` runs exactly one command that is known to change nothing.
pub(crate) fn is_read_only(tool: &str, exact: &ExactCommand, classifier: &RiskClassifier) -> bool {
    if !SHELL_TOOLS.contains(&tool) || !exact.is_complete() {
        return false;
    }
    let [part] = exact.parts.as_slice() else {
        return false;
    };
    if !COMMAND_FIELDS.contains(&part.field.as_str()) {
        return false;
    }
    words_of(part).is_some_and(|words| harmless(&words, classifier))
}

/// The words the command runs with, `None` unless they are plain.
fn words_of(part: &ExactPart) -> Option<Vec<&str>> {
    let listed: Vec<&str> = part.words.iter().map(|word| word.expose()).collect();
    let words: Vec<&str> = match (part.argv, listed.as_slice()) {
        (false, [line]) => line.split(' ').filter(|word| !word.is_empty()).collect(),
        (true, [shell, "-c" | "-lc", line]) if SHELLS.contains(shell) => {
            line.split(' ').filter(|word| !word.is_empty()).collect()
        }
        (true, _) => listed,
        (false, _) => return None,
    };
    words.iter().all(|word| is_plain(word)).then_some(words)
}

fn is_plain(word: &str) -> bool {
    // A leading `~` is a home folder and a leading `=` a path lookup in zsh.
    !word.is_empty()
        && !word.starts_with(['~', '='])
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || PUNCTUATION.contains(c))
}

/// The options a command may take: single letters that may be joined, whole words, and the ones
/// followed by a number.
struct Options {
    letters: &'static str,
    words: &'static [&'static str],
    counts: &'static [&'static str],
}

const NONE: Options = options("", &[]);

const fn options(letters: &'static str, words: &'static [&'static str]) -> Options {
    Options {
        letters,
        words,
        counts: &[],
    }
}

/// What the words that are not options are.
enum Operands {
    No,
    /// Only printed or looked up.
    Words,
    /// Read from disk, so held to [`is_open_path`].
    Paths,
}

fn harmless(words: &[&str], classifier: &RiskClassifier) -> bool {
    let (rest, options, operands) = match words {
        ["pwd", rest @ ..] => (rest, options("LP", &[]), Operands::No),
        ["whoami", rest @ ..] => (rest, NONE, Operands::No),
        ["date", rest @ ..] => (rest, options("u", &[]), Operands::No),
        ["which", rest @ ..] => (rest, options("a", &[]), Operands::Words),
        ["echo", rest @ ..] => (rest, options("n", &[]), Operands::Words),
        ["ls", rest @ ..] => (rest, options("1aAdhlrRtSF", &[]), Operands::Paths),
        ["cat", rest @ ..] => (rest, options("n", &[]), Operands::Paths),
        ["wc", rest @ ..] => (rest, options("lwcm", &[]), Operands::Paths),
        ["head" | "tail", rest @ ..] => (
            rest,
            Options {
                counts: &["-n", "-c"],
                ..NONE
            },
            Operands::Paths,
        ),
        ["git", "status", rest @ ..] => (
            rest,
            options("sb", &["--short", "--branch", "--porcelain"]),
            Operands::Paths,
        ),
        ["git", "log", rest @ ..] => (
            rest,
            Options {
                counts: &["-n"],
                ..options(
                    "p",
                    &[
                        "--oneline",
                        "--stat",
                        "--patch",
                        "--graph",
                        "--all",
                        "--decorate",
                        "--name-only",
                        "--name-status",
                    ],
                )
            },
            Operands::Paths,
        ),
        ["git", "diff", rest @ ..] => (
            rest,
            options(
                "",
                &[
                    "--stat",
                    "--cached",
                    "--staged",
                    "--name-only",
                    "--name-status",
                    "--shortstat",
                    "--numstat",
                ],
            ),
            Operands::Paths,
        ),
        ["git", "show", rest @ ..] => (
            rest,
            options("", &["--stat", "--oneline", "--name-only", "--name-status"]),
            Operands::Paths,
        ),
        ["git", "rev-parse", rest @ ..] => (
            rest,
            options("", &["--abbrev-ref", "--short", "--show-toplevel"]),
            Operands::Paths,
        ),
        // A name would create a branch.
        ["git", "branch", rest @ ..] => (
            rest,
            options("arv", &["--show-current", "--list"]),
            Operands::No,
        ),
        _ => return false,
    };
    let mut rest = rest.iter();
    while let Some(&word) = rest.next() {
        let allowed = if options.counts.contains(&word) {
            rest.next().is_some_and(|count| is_number(count))
        } else if let Some(flags) = word.strip_prefix('-') {
            options.words.contains(&word)
                || !flags.is_empty() && flags.chars().all(|c| options.letters.contains(c))
                // `head -20`, `git log -5`.
                || !options.counts.is_empty() && is_number(flags)
        } else {
            match operands {
                Operands::No => false,
                Operands::Words => true,
                Operands::Paths => is_open_path(word, classifier),
            }
        };
        if !allowed {
            return false;
        }
    }
    true
}

fn is_number(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

/// A path inside the folder the command runs in that names nothing hidden or secret. `:` splits
/// too, as in git's `HEAD:path`.
pub(crate) fn is_open_path(path: &str, classifier: &RiskClassifier) -> bool {
    !path.starts_with('/')
        && path
            .split(['/', ':'])
            .all(|name| name == "." || !name.starts_with(['.', '~']))
        && path
            .split(':')
            .all(|name| classifier.classify_path_write(name).is_safe())
}

#[cfg(test)]
mod tests {
    use super::*;
    use termoth_protocol::ExactText;

    fn passes(classifier: &RiskClassifier, argv: bool, words: &[&str]) -> bool {
        let exact = ExactCommand {
            parts: vec![ExactPart {
                field: "command".to_owned(),
                argv,
                words: words
                    .iter()
                    .map(|word| ExactText::new((*word).to_owned()))
                    .collect(),
            }],
            missing_bytes: 0,
            missing_words: 0,
        };
        is_read_only("Bash", &exact, classifier)
    }

    #[test]
    fn only_a_plain_read_only_command_passes() -> Result<(), termoth_redact::RedactError> {
        let classifier = RiskClassifier::new()?;
        for line in [
            "pwd",
            "ls -la src",
            "git status --short",
            "git log --oneline -5 main..HEAD",
            "git diff HEAD~1 src/lib.rs",
            "cat src/main.rs",
            "head -n 20 README.md",
        ] {
            assert!(passes(&classifier, false, &[line]), "{line}");
        }
        assert!(passes(&classifier, true, &["bash", "-lc", "git status"]));

        for line in [
            "cat a > b",
            "ls; rm a",
            "ls && rm a",
            "ls | sh",
            "echo $(rm a)",
            "echo `rm a`",
            "ls\nrm a",
            "cat 'a'",
            "X=1 ls",
            "./ls",
            "rm a",
            "python3 evil.py",
            "git -c core.pager=sh log",
            "git branch new",
            "git diff --output=x",
            "tail -f log",
            "date -s 2030",
            "cat /etc/passwd",
            "cat ../secret",
            "cat .env",
            "cat id_rsa",
            "git show HEAD:.env",
            "cat ~/notes",
        ] {
            assert!(!passes(&classifier, false, &[line]), "{line}");
        }
        assert!(!passes(&classifier, true, &["rm", "-rf", "x"]));
        assert!(!passes(&classifier, true, &["bash", "-lc", "ls; rm a"]));
        Ok(())
    }
}
