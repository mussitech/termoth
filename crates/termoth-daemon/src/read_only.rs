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

/// What a harmless command names, to be looked up on disk from the folder it runs in.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ShellReads {
    /// A git command, which is only what it seems inside a repository: outside one, `diff`
    /// compares any two files and prints them.
    pub(crate) git: bool,
    /// Words that may be paths. One that exists must lead to an open place of the project.
    pub(crate) paths: Vec<String>,
    /// Each must be an existing open file of the project, as the command prints what is in it.
    pub(crate) files: Vec<String>,
    /// Names that git may take for one file: each must be proven a branch.
    pub(crate) branches: Vec<String>,
}

/// What the call of `tool` reads, `None` unless it runs exactly one command that is known to
/// change nothing.
pub(crate) fn read_only(
    tool: &str,
    exact: &ExactCommand,
    classifier: &RiskClassifier,
) -> Option<ShellReads> {
    if !SHELL_TOOLS.contains(&tool) || !exact.is_complete() {
        return None;
    }
    let [part] = exact.parts.as_slice() else {
        return None;
    };
    if !COMMAND_FIELDS.contains(&part.field.as_str()) {
        return None;
    }
    harmless(&words_of(part)?, classifier)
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

/// Whether git would print what is in files: a patch, or a file of a revision.
fn prints_content(words: &[&str]) -> bool {
    const SUMMARIES: [&str; 5] = [
        "--stat",
        "--name-only",
        "--name-status",
        "--shortstat",
        "--numstat",
    ];
    // After `--` every word is a path, so a summary option there summarises nothing.
    let summarised = || {
        words
            .iter()
            .take_while(|word| **word != "--")
            .any(|word| SUMMARIES.contains(word))
    };
    match words {
        ["git", "log", rest @ ..] => rest.iter().take_while(|word| **word != "--").any(|word| {
            *word == "--patch"
                || word
                    .strip_prefix('-')
                    .is_some_and(|flags| !flags.starts_with('-') && flags.contains('p'))
        }),
        ["git", "diff", ..] => !summarised(),
        // `rev:path` names the one thing it prints, and is held to `is_open_path`.
        ["git", "show", rest @ ..] => {
            let mut named = rest.iter().filter(|word| !word.starts_with('-')).peekable();
            !summarised()
                && (named.peek().is_none()
                    || named.any(|word| word.starts_with(':') || !word.contains(':')))
        }
        _ => false,
    }
}

fn harmless(words: &[&str], classifier: &RiskClassifier) -> Option<ShellReads> {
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
        _ => return None,
    };
    let content = prints_content(words);
    // `show`, and a `diff` that prints content, also print a blob given by its id.
    let prints_objects =
        matches!(words, ["git", "show", ..]) || content && matches!(words, ["git", "diff", ..]);
    let mut reads = ShellReads {
        git: words.first() == Some(&"git"),
        ..ShellReads::default()
    };
    let mut after_dashes = false;
    let mut rest = rest.iter();
    while let Some(&word) = rest.next() {
        if word == "--" && matches!(operands, Operands::Paths) && !after_dashes {
            after_dashes = true;
            continue;
        }
        // After `--`, git reads `:` as pathspec magic, not as the start of a name.
        let allowed =
            if after_dashes && (word.starts_with('-') || reads.git && word.starts_with(':')) {
                false
            } else if options.counts.contains(&word) {
                rest.next().is_some_and(|count| is_number(count))
            } else if let Some(flags) = word.strip_prefix('-') {
                options.words.contains(&word)
                || !flags.is_empty() && flags.chars().all(|c| options.letters.contains(c))
                // `head -20`, `git log -5`.
                || !options.counts.is_empty() && is_number(flags)
            } else if prints_objects
                && !after_dashes
                && !word.contains(':')
                && (word.contains("..") || !names_a_commit(word))
            {
                match word.split_once("...").or_else(|| word.split_once("..")) {
                    // A range, where an end left out is `HEAD`. `..` alone is the folder above.
                    Some((from, to)) => {
                        !(from.is_empty() && to.is_empty())
                            && [from, to]
                                .into_iter()
                                .all(|end| end.is_empty() || is_commit(end, &mut reads.branches))
                    }
                    None => is_commit(word, &mut reads.branches),
                }
            } else {
                match operands {
                    Operands::No => false,
                    Operands::Words => true,
                    Operands::Paths => {
                        let list = if content && after_dashes {
                            &mut reads.files
                        } else {
                            &mut reads.paths
                        };
                        list.push(word.to_owned());
                        is_open_path(word, classifier)
                    }
                }
            };
        if !allowed {
            return None;
        }
    }
    // Content is printed only of files named one by one; `show` names them as `rev:path`.
    let named = match words {
        ["git", "show", ..] => !content,
        _ => !content || !reads.files.is_empty(),
    };
    named.then_some(reads)
}

/// Whether one end of a revision names a commit: `HEAD` or a branch, which is still to be
/// proven, each possibly with `~n`.
fn is_commit(word: &str, branches: &mut Vec<String>) -> bool {
    let name = match word.rsplit_once('~') {
        Some((from, back)) if back.is_empty() || is_number(back) => from,
        _ => word,
    };
    if name == "HEAD" {
        return true;
    }
    let branch = may_be_branch(name);
    if branch {
        branches.push(name.to_owned());
    }
    branch
}

/// Whether a word can be asked about as a branch: not one git may read as an object's id.
fn may_be_branch(word: &str) -> bool {
    !(word.len() >= 4 && word.bytes().all(|b| b.is_ascii_hexdigit()))
        && word
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with(['.', '-']))
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./+-".contains(&b))
}

/// Whether a revision cannot name a blob: `HEAD`, or an ancestor such as `main~2`.
fn names_a_commit(word: &str) -> bool {
    word == "HEAD"
        || word
            .rsplit_once('~')
            .is_some_and(|(from, back)| !from.is_empty() && (back.is_empty() || is_number(back)))
}

fn is_number(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

/// Hidden files that can neither run nor grant anything, as the last name of a path.
const HARMLESS_HIDDEN: [&str; 7] = [
    ".gitignore",
    ".gitkeep",
    ".dockerignore",
    ".editorconfig",
    ".prettierrc",
    ".prettierrc.json",
    ".prettierignore",
];

/// Of [`HARMLESS_HIDDEN`], those that make a tool run code: a formatter loads the plugins named.
const LOADS_CODE: [&str; 2] = [".prettierrc", ".prettierrc.json"];

/// A path another agent may approve writing: an [`is_open_path`] that makes nothing run.
pub(crate) fn is_writable_path(path: &str, classifier: &RiskClassifier) -> bool {
    let last = path.rsplit(['/', '\\', ':']).next().unwrap_or_default();
    !LOADS_CODE.contains(&last) && is_open_path(path, classifier)
}

/// A path inside the folder the command runs in that names nothing hidden or secret, except a
/// [`HARMLESS_HIDDEN`] file. `:` splits too, as in git's `HEAD:path`.
pub(crate) fn is_open_path(path: &str, classifier: &RiskClassifier) -> bool {
    let mut names = path.rsplit(['/', '\\', ':']);
    let last = names.next().unwrap_or_default();
    !is_rooted(path)
        && (HARMLESS_HIDDEN.contains(&last) || is_open_name(last))
        && names.all(is_open_name)
        && path
            .split(':')
            .all(|name| classifier.classify_path_write(name).is_safe())
}

/// Whether a path, or what follows a `:` in it, starts at a root, a drive, a share or a device.
/// Judged from the text, so that a Windows path is one on every system.
pub(crate) fn is_rooted(path: &str) -> bool {
    let mut parts = path.split(':').peekable();
    while let Some(part) = parts.next() {
        let drive = part.len() == 1
            && part.bytes().all(|b| b.is_ascii_alphabetic())
            && parts.peek().is_some();
        if drive || part.starts_with(['/', '\\']) {
            return true;
        }
    }
    false
}

/// One name of a path that is neither hidden nor of a file that usually holds secrets.
pub(crate) fn is_open_name(name: &str) -> bool {
    name == "." || !name.starts_with(['.', '~']) && !crate::secret_names::is_secret_name(name)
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
        read_only("Bash", &exact, classifier).is_some()
    }

    #[test]
    fn only_a_plain_read_only_command_passes() -> Result<(), termoth_redact::RedactError> {
        let classifier = RiskClassifier::new()?;
        for line in [
            "pwd",
            "ls -la src",
            "git status --short",
            "git log --oneline -5 main..HEAD",
            "git diff --stat HEAD~1 src/lib.rs",
            "git diff HEAD~1 -- src/lib.rs",
            "git log -p -- src/lib.rs",
            "git show --stat HEAD",
            "git show HEAD:src/lib.rs",
            "git show --stat HEAD~2",
            "git diff main~ -- src/lib.rs",
            "git diff main...HEAD -- src/lib.rs",
            "git diff HEAD~3..HEAD -- src/lib.rs",
            "cat notes.bak",
            "cat .gitignore",
            "cat web/.prettierrc",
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
            "cat .npmrc",
            "cat .gitignore/x",
            "cat credentials.csv",
            "cat secrets.yaml.bak",
            "cat prod.tfvars.bak",
            "cat server.key.bak",
            "cat id_rsa.bak",
            "cat secrets.yaml-bak",
            "cat server.key_old",
            "cat id_rsa-copy",
            "cat auth.json.bak",
            "cat server.key~",
            "cat server.pem.orig.bak1",
            "cat auth.json.save.2030-01-31",
            "cat config/secrets.yaml.old.~1~",
            // A blob id prints the whole file, whatever the summary option.
            "git show --stat 1a2b3c4d",
            "git show --name-only 1a2b3c4d",
            "git diff 1a2b3c4d -- src/lib.rs",
            "git diff main...HEAD",
            "git show main",
            "cat id_rsa",
            "git show HEAD:.env",
            "git log -p",
            "git diff",
            "git diff HEAD~1 src/lib.rs",
            "git diff HEAD~20 -- . --stat",
            "git show HEAD -- . --stat",
            "git diff -- src/lib.rs -R",
            "git show",
            "git show --oneline HEAD",
            "git show :/fix",
            "git diff -- :^src",
            "cat credentials.json",
            "cat config/secrets.yaml",
            "cat terraform.tfstate",
            "cat kubeconfig",
            "cat deploy/service-account.json",
            "cat C:/data/notes",
            "cat ~/notes",
        ] {
            assert!(!passes(&classifier, false, &[line]), "{line}");
        }
        for path in [
            r"src\.env",
            r"\\host\share\a",
            r"\\?\C:\a",
            "c:a",
            r"HEAD:C:\a",
        ] {
            assert!(!is_open_path(path, &classifier), "{path}");
        }
        assert!(!passes(&classifier, true, &["rm", "-rf", "x"]));
        assert!(!passes(&classifier, true, &["bash", "-lc", "ls; rm a"]));
        Ok(())
    }
}
