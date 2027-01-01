//! The command fields of a payload, as the tool receives them: nothing redacted, sanitized,
//! trimmed or joined.

use serde_json::{Map, Value};
use termoth_protocol::{ExactCommand, ExactPart, ExactText};

use crate::payload::{
    ARG_KEYS, COMMAND_KEYS, INPUT_KEYS, RepeatedKeys, first_non_empty_str, is_blank,
    is_command_line_key, is_shell_tool,
};

/// `None` when the command is not available as a whole: none is recognised, a command or argument
/// field has a shape that is not text or a list of text, or a key is repeated, so that the tool
/// may read another value than the one read here.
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
            // A text or list input of a shell or patch tool is itself the command.
            Some(value @ (Value::String(_) | Value::Array(_)))
                if patches_or_runs && !is_blank(value) =>
            {
                found.commands.push(part(key, value)?);
            }
            Some(value) => found.value(value)?,
            None => {}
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
                self.value(value)?;
            }
        }
        Some(())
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
