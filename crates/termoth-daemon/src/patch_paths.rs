//! The files a Codex `apply_patch` writes. A patch read only in part says nothing, so any line
//! that could name a file and is not a known one leaves it unreadable.

use termoth_protocol::ExactCommand;

use crate::approval_policy::SHELL_TOOLS;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Patch {
    Unreadable,
    /// Every path it adds, updates, deletes or moves to.
    Writes(Vec<String>),
}

const HEADERS: [&str; 4] = [
    "*** Add File: ",
    "*** Delete File: ",
    "*** Update File: ",
    "*** Move to: ",
];

/// The patch the call applies, `None` when it applies none.
pub(crate) fn patch_of(tool: &str, exact: &ExactCommand) -> Option<Patch> {
    // Another tool, as one of an MCP server, may do anything with a text shaped like a patch.
    if tool != "apply_patch" && !SHELL_TOOLS.contains(&tool) {
        return None;
    }
    let words = |part: &termoth_protocol::ExactPart| {
        let words = part.words.iter().map(|word| word.expose());
        words.map(str::to_owned).collect::<Vec<_>>()
    };
    let parts: Vec<(bool, Vec<String>)> = exact
        .parts
        .iter()
        .map(|part| (part.argv, words(part)))
        .collect();
    let named = tool == "apply_patch";
    let text = match parts.as_slice() {
        [(false, words)] if named => words.first(),
        [(true, words)] => match words.as_slice() {
            [program, text] if program == "apply_patch" => Some(text),
            _ => None,
        },
        _ => None,
    };
    if let Some(text) = text.filter(|_| exact.is_complete()) {
        return Some(read(text));
    }
    let mentioned = parts
        .iter()
        .flat_map(|(_, words)| words)
        .any(|word| word.contains("*** Begin Patch"));
    (named || mentioned).then_some(Patch::Unreadable)
}

fn read(text: &str) -> Patch {
    let lines: Vec<&str> = text.trim().lines().map(str::trim).collect();
    let [first, middle @ .., last] = lines.as_slice() else {
        return Patch::Unreadable;
    };
    if *first != "*** Begin Patch" || *last != "*** End Patch" {
        return Patch::Unreadable;
    }
    let mut paths = Vec::new();
    // A line of content that starts like a header is taken for one: one path too many is safe.
    for line in middle.iter().filter(|line| line.starts_with("***")) {
        if *line == "*** End of File" {
            continue;
        }
        match HEADERS.iter().find_map(|header| line.strip_prefix(header)) {
            Some(path)
                if !path.is_empty() && path == path.trim() && !path.contains(char::is_control) =>
            {
                paths.push(path.to_owned());
            }
            _ => return Patch::Unreadable,
        }
    }
    if paths.is_empty() {
        Patch::Unreadable
    } else {
        Patch::Writes(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termoth_protocol::{ExactPart, ExactText};

    #[test]
    fn every_path_of_a_patch_is_read_or_none_is() {
        let of = |tool: &str, words: &[&str]| {
            let exact = ExactCommand {
                parts: vec![ExactPart {
                    field: "command".to_owned(),
                    argv: words.len() > 1,
                    words: words
                        .iter()
                        .map(|word| ExactText::new((*word).to_owned()))
                        .collect(),
                }],
                missing_bytes: 0,
                missing_words: 0,
            };
            patch_of(tool, &exact)
        };
        let all = "*** Begin Patch\n*** Add File: a\n+x\n*** Delete File: b\n\
                   *** Update File: c\n*** Move to: .git/hooks/d\n@@\n-y\n+z\n*** End Patch";
        let writes = ["a", "b", "c", ".git/hooks/d"].map(str::to_owned).to_vec();
        for found in [
            of("apply_patch", &[all]),
            of("shell", &["apply_patch", all]),
        ] {
            assert_eq!(found, Some(Patch::Writes(writes.clone())));
        }
        for text in [
            "*** Begin Patch",
            "*** Begin Patch\n*** End Patch",
            "*** Begin Patch\n*** Copy File: a\n*** End Patch",
            "*** Begin Patch\n*** Add File: \n*** End Patch",
            "cd /x\n*** Begin Patch\n*** Add File: a\n*** End Patch",
        ] {
            assert_eq!(
                of("apply_patch", &[text]),
                Some(Patch::Unreadable),
                "{text}"
            );
        }
        let heredoc = format!("apply_patch <<'EOF'\n{all}\nEOF");
        assert_eq!(of("Bash", &[&heredoc]), Some(Patch::Unreadable));
        assert_eq!(of("Bash", &["ls"]), None);
        assert_eq!(of("mcp__db__run", &[all]), None);
        assert_eq!(of("mcp__db__run", &["apply_patch", all]), None);
    }
}
