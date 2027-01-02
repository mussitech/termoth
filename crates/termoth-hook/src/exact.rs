//! The command fields of a payload, as the tool receives them: nothing redacted, sanitized,
//! trimmed or joined.

use serde_json::{Map, Value};
use termoth_protocol::{ExactCommand, ExactPart, ExactText};

use crate::payload::{
    ARG_KEYS, COMMAND_KEYS, DIR_KEYS, ENVELOPE_KEYS, INPUT_KEYS, RepeatedKeys, SCALAR_KEYS,
    STANDARD_SHELLS, TEXT_KEYS, first_non_empty_str, is_blank, is_command_line_key, is_known_tool,
    is_shell_tool,
};

/// Root fields of the agents' hook calls beyond [`ENVELOPE_KEYS`]. No tool receives them, so they
/// are not looked into.
pub(crate) const EVENT_KEYS: [&str; 11] = [
    "agent_id",
    "agent_type",
    "prompt_id",
    "effort",
    "permission_suggestions",
    "transcriptPath",
    "conversationId",
    "workspacePaths",
    "artifactDirectoryPath",
    "modelName",
    "stepIdx",
];

/// `None` when the command is not available as a whole: none is recognised, a command or argument
/// field has a shape that is not text or a list of text, a key is repeated, so that the tool may
/// read another value than the one read here, or the payload holds a text, list or object field
/// that is neither among the parts returned nor known to be harmless.
pub(crate) fn exact_command(raw_stdin: &[u8]) -> Option<ExactCommand> {
    if serde_json::from_slice::<RepeatedKeys>(raw_stdin).map_or(true, |found| found.0) {
        return None;
    }
    let root: Map<String, Value> = serde_json::from_slice(raw_stdin).ok()?;
    let tool = first_non_empty_str(&root, &["tool_name", "toolName", "tool"]);
    let patches_or_runs = tool
        .as_deref()
        .is_some_and(|name| name == "apply_patch" || is_shell_tool(name));
    // Antigravity names the tool inside `toolCall`.
    let called = tool.or_else(|| {
        ["toolCall", "tool_call"]
            .iter()
            .find_map(|key| first_non_empty_str(root.get(*key)?.as_object()?, &["name"]))
    });

    let mut found = Found {
        known_tool: called.as_deref().is_some_and(is_known_tool),
        // Claude Code's tool that runs a `script`: these two only label the run.
        labelled_script: called.as_deref() == Some("Workflow"),
        ..Found::default()
    };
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
    /// Antigravity's `toolCall`.
    ToolCall,
    /// The arguments of a `toolCall`.
    Args,
}

#[derive(Default)]
struct Found {
    /// The tool is a built-in one of an agent, whose [`TEXT_KEYS`] only describe the call.
    known_tool: bool,
    labelled_script: bool,
    commands: Vec<ExactPart>,
    args: Vec<ExactPart>,
}

impl Found {
    fn map(&mut self, map: &Map<String, Value>, holder: Holder) -> Option<()> {
        // Below the root and the input, only a `CommandLine` and what is beside it are the command.
        let holds_command = matches!(holder, Holder::Root | Holder::Input)
            || map.keys().any(|key| is_command_line_key(key));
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

    /// A field that is not collected. `None` unless it is known to be harmless: keys match exactly
    /// as the agents send them, so an unknown one counts as something that may run.
    fn uncollected(&mut self, holder: Holder, key: &str, value: &Value) -> Option<()> {
        // Only text, lists and objects can name something to run.
        if is_blank(value) || matches!(value, Value::Bool(_) | Value::Number(_)) {
            return Some(());
        }
        match (holder, key, value) {
            (Holder::Root, "toolCall" | "tool_call", Value::Object(call)) => {
                self.map(call, Holder::ToolCall)
            }
            (Holder::ToolCall, "args", Value::Object(args)) => self.map(args, Holder::Args),
            (Holder::ToolCall, "name" | "id", Value::String(_)) => Some(()),
            (Holder::Root, "toolCall" | "tool_call", _) => None,
            (Holder::Root, key, _) if ENVELOPE_KEYS.contains(&key) || EVENT_KEYS.contains(&key) => {
                Some(())
            }
            (_, key, value) => (harmless(key, value, self.known_tool)
                || self.labelled_script
                    && value.is_string()
                    && matches!(key, "description" | "title"))
            .then_some(()),
        }
    }
}

/// Whether a field can be left out of the command: it holds nothing that is run. Some still change
/// the rights or the folder it runs with, which the approval's notices say. A text about the call, a
/// folder or a setting of the sandbox is only that for a built-in tool: any other tool may run its
/// `message` or `cwd`.
fn harmless(key: &str, value: &Value, known_tool: bool) -> bool {
    match value {
        Value::String(text) => {
            known_tool
                && (TEXT_KEYS.contains(&key)
                    || DIR_KEYS.contains(&key)
                    // Antigravity's spelling.
                    || key == "Cwd"
                    || key == "sandbox_permissions"
                    || key == "SafeToAutoRun")
                || key == "shell" && STANDARD_SHELLS.contains(&text.as_str())
                || SCALAR_KEYS.contains(&key) && text.bytes().all(|b| b.is_ascii_digit())
        }
        // Codex's proposed rule.
        Value::Array(items) => {
            known_tool && key == "prefix_rule" && items.iter().all(Value::is_string)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => false,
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
        let cases: [(&str, Option<&[&str]>); 20] = [
            (
                r#"{"session_id":"s","prompt_id":"p","transcript_path":"/t","cwd":"/repo","permission_mode":"default","agent_id":"a","agent_type":"x","effort":{"level":"high"},"hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"ls","description":"List","timeout":5,"run_in_background":false,"dangerouslyDisableSandbox":false},"tool_use_id":"u","permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls:*"}]}]}"#,
                Some(&["ls"]),
            ),
            (
                r#"{"session_id":"s","turn_id":"t","model":"m","cwd":"/repo","hook_event_name":"PermissionRequest","tool_name":"exec_command","tool_input":{"cmd":"ls","workdir":"/repo","shell":"zsh","justification":"why","sandbox_permissions":"require_escalated","prefix_rule":["ls"],"yield_time_ms":"1000"}}"#,
                Some(&["ls"]),
            ),
            (
                r#"{"conversationId":"c","stepIdx":2,"workspacePaths":["/repo"],"transcriptPath":"/t","artifactDirectoryPath":"/a","toolCall":{"name":"run_command","args":{"CommandLine":"ls","Cwd":"/repo","WaitMsBeforeAsync":500,"SafeToAutoRun":false,"toolAction":"Running","toolSummary":"List"}}}"#,
                Some(&["ls"]),
            ),
            (
                r#"{"tool_name":"shell","tool_input":["rm","x"]}"#,
                Some(&["rm", "x"]),
            ),
            (
                r#"{"tool_name":"Bash","command":"rm","command":"ls"}"#,
                None,
            ),
            (
                r#"{"tool_name":"Bash","tool_input":{"command":"ls"},"toolCall":{"script":"rm -rf /"}}"#,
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
            (r#"{"tool_name":"mcp","command":"ls","Script":"rm"}"#, None),
            (r#"{"tool_name":"mcp","command":"ls","Input":"rm"}"#, None),
            (r#"{"tool_name":"mcp","input":"rm","command":"ls"}"#, None),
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
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","shell":"rm"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","message":"rm"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","cwd":"rm"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"Workflow","tool_input":{"script":"run()","title":"t","description":"d"}}"#,
                Some(&["run()"]),
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","note":"rm"}}"#,
                None,
            ),
            (
                r#"{"tool_name":"mcp","tool_input":{"command":"ls","description":{"run":"rm"}}}"#,
                None,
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
