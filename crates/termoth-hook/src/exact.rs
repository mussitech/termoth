//! The command fields of a payload, as the tool receives them: nothing redacted, sanitized,
//! trimmed or joined.

use serde_json::{Map, Value};
use termoth_protocol::{ExactCommand, ExactPart, ExactText};

use crate::payload::{
    ARG_KEYS, COMMAND_KEYS, INPUT_KEYS, RepeatedKeys, STANDARD_SHELLS, first_non_empty_str,
    fold_key, is_blank, is_command_line_key, is_shell_tool, names_command, names_program,
};

/// `None` when the command is not available as a whole: none is recognised, a command or argument
/// field has a shape that is not text or a list of text, a key is repeated, so that the tool may
/// read another value than the one read here, or the payload holds a command, an argument or a text
/// or list input that is not among the parts returned.
pub(crate) fn exact_command(raw_stdin: &[u8]) -> Option<ExactCommand> {
    if serde_json::from_slice::<RepeatedKeys>(raw_stdin).map_or(true, |found| found.0) {
        return None;
    }
    let root: Map<String, Value> = serde_json::from_slice(raw_stdin).ok()?;
    let tool = first_non_empty_str(&root, &["tool_name", "toolName", "tool"]);
    let patches_or_runs = tool
        .as_deref()
        .is_some_and(|name| name == "apply_patch" || is_shell_tool(name));

    let mut found = Found::default();
    found.map(&root, Holder::Root)?;
    for key in INPUT_KEYS {
        match root.get(key) {
            Some(Value::Object(input)) => found.map(input, Holder::Input)?,
            // A text or list input of a shell or patch tool is itself the command. Of any
            // other tool it may be one, and is not collected.
            Some(value @ (Value::String(_) | Value::Array(_))) if !is_blank(value) => {
                if !patches_or_runs {
                    return None;
                }
                found.commands.push(part(key, value)?);
            }
            _ => {}
        }
    }
    if found.commands.is_empty() {
        return None;
    }
    found.commands.append(&mut found.args);
    ExactCommand {
        parts: found.commands,
        missing_bytes: 0,
        missing_words: 0,
    }
    .bounded()
}

#[derive(Clone, Copy, PartialEq)]
enum Holder {
    Root,
    Input,
    /// Any other object, which counts only when it holds a `CommandLine`.
    Nested,
}

#[derive(Default)]
struct Found {
    commands: Vec<ExactPart>,
    args: Vec<ExactPart>,
}

impl Found {
    fn map(&mut self, map: &Map<String, Value>, holder: Holder) -> Option<()> {
        let holds_command =
            holder != Holder::Nested || map.keys().any(|key| is_command_line_key(key));
        for (key, value) in map {
            let command = COMMAND_KEYS.contains(&key.as_str()) || is_command_line_key(key);
            if holds_command && (command || ARG_KEYS.contains(&key.as_str())) {
                if !is_blank(value) {
                    let list = if command {
                        &mut self.commands
                    } else {
                        &mut self.args
                    };
                    list.push(part(key, value)?);
                }
            } else if holder != Holder::Root || !INPUT_KEYS.contains(&key.as_str()) {
                // The inputs of the root are read by the caller.
                self.uncollected(holder, key, value)?;
            }
        }
        Some(())
    }

    /// A field that is not collected. `None` when it holds something that may run.
    fn uncollected(&mut self, holder: Holder, key: &str, value: &Value) -> Option<()> {
        let folded = fold_key(key);
        let listed = |keys: &[&str]| keys.iter().any(|listed| fold_key(listed) == folded);
        let args = listed(&ARG_KEYS);
        let input = INPUT_KEYS.contains(&key) || matches!(key, "toolCall" | "tool_call");
        let dropped = match value {
            // An object under these is a container: its own fields decide.
            Value::Object(_) if args || input => false,
            Value::String(_) | Value::Array(_) if input => true,
            // A bare number or flag is a setting, such as a time limit.
            Value::Null | Value::Bool(_) | Value::Number(_) => false,
            Value::String(shell) if key == "shell" && STANDARD_SHELLS.contains(&shell.as_str()) => {
                false
            }
            // The hook's own field: "transcript" only ends like a script.
            Value::String(_) if holder == Holder::Root && folded == "transcriptpath" => false,
            _ => args || listed(&COMMAND_KEYS) || names_command(key) || names_program(key),
        };
        if dropped && !is_blank(value) {
            return None;
        }
        self.value(value)
    }

    fn value(&mut self, value: &Value) -> Option<()> {
        match value {
            Value::Object(map) => self.map(map, Holder::Nested),
            Value::Array(items) => items.iter().try_for_each(|item| self.value(item)),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Some(()),
        }
    }
}

fn part(field: &str, value: &Value) -> Option<ExactPart> {
    let text = |value: &Value| value.as_str().map(|s| ExactText::new(s.to_owned()));
    let (argv, words) = match value {
        Value::Array(items) => (true, items.iter().map(text).collect::<Option<_>>()?),
        _ => (false, vec![text(value)?]),
    };
    Some(ExactPart {
        field: field.to_owned(),
        argv,
        words,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_given_only_when_nothing_that_may_run_is_left_out() {
        let cases: [(&str, Option<&[&str]>); 21] = [
            (
                r#"{"tool_name":"Bash","tool_input":{"command":"ls","timeout":5}}"#,
                Some(&["ls"]),
            ),
            (
                r#"{"tool_name":"shell","tool_input":["rm","x"]}"#,
                Some(&["rm", "x"]),
            ),
            (
                r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#,
                Some(&["ls"]),
            ),
            (
                r#"{"tool_name":"Bash","command":"rm","command":"ls"}"#,
                None,
            ),
            (
                r#"{"tool_name":"Bash","tool_input":{"command":"ls"},"toolCall":{"command":"rm"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","steps":[{"command":"rm"}]}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","steps":{"args":["rm"]}}}"#,
                None,
            ),
            (r#"{"tool_name":"mcp","input":"rm","command":"ls"}"#, None),
            (r#"{"tool_name":"mcp","input":["rm"],"command":"ls"}"#, None),
            (
                r#"{"tool_name":"Bash","tool_input":{"command":"sh","input":"rm"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"Bash","tool_input":{"command":"ls","Command":"rm"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"Bash","command":"ls","toolCall":"rm"}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","steps":[{"script":"rm -rf ~"}]}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","command":"ls","Script":"rm -rf ~"}"#,
                None,
            ),
            (
                r#"{"tool_name":"Bash","tool_input":{"command":"ls"},"toolCall":{"script":"rm -rf /"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","steps":[{"Script-Args":["rm"]}]}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","steps":[{"code":"rm"}]}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","shell":"rm"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"Bash","transcript_path":"/t","permission_mode":"default","tool_input":{"command":"ls","command_timeout":5,"dangerouslyDisableSandbox":false}}"#,
                Some(&["ls"]),
            ),
            (
                r#"{"tool_name":"exec_command","tool_input":{"cmd":"ls","shell":"zsh","sandbox_permissions":"require_escalated"}}"#,
                Some(&["ls"]),
            ),
            (
                r#"{"transcriptPath":"/t","toolCall":{"name":"run_command","args":{"CommandLine":"ls","SafeToAutoRun":false}}}"#,
                Some(&["ls"]),
            ),
        ];
        for (payload, expected) in cases {
            let found = exact_command(payload.as_bytes());
            let words = found.as_ref().map(|command| {
                command
                    .parts
                    .iter()
                    .flat_map(|part| part.words.iter().map(ExactText::expose))
                    .collect::<Vec<_>>()
            });
            assert_eq!(words.as_deref(), expected, "{payload}");
        }
    }
}
