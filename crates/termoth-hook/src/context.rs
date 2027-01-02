//! Where an ask would act: the project folder, every folder the call says it runs in, and for a
//! call of a file tool the path it writes and how much, never the content. The daemon checks all
//! of it on disk; anything not given here makes the ask wait.

use serde_json::{Map, Value};
use termoth_protocol::{AskContext, FileEdit};

use crate::payload::{INPUT_KEYS, RepeatedKeys, is_dir_key};

/// A longer path is not one to act on without the person.
const MAX_PATH_BYTES: usize = 4096;

pub(crate) fn ask_context(raw_stdin: &[u8]) -> Option<AskContext> {
    if serde_json::from_slice::<RepeatedKeys>(raw_stdin).map_or(true, |found| found.0) {
        return None;
    }
    let root: Map<String, Value> = serde_json::from_slice(raw_stdin).ok()?;
    let inputs: Vec<&Value> = INPUT_KEYS.iter().filter_map(|key| root.get(*key)).collect();
    let (tool, input, folder) = match root.get("toolCall") {
        Some(call) => {
            if !inputs.is_empty() {
                return None;
            }
            // With more than one workspace, which one the ask belongs to is not known.
            let folder = match root.get("workspacePaths")?.as_array()?.as_slice() {
                [folder] => folder,
                _ => return None,
            };
            let call = call.as_object()?;
            (call.get("name"), call.get("args"), path_text(folder)?)
        }
        None => {
            let input = match inputs.as_slice() {
                [input] => Some(*input),
                [] => None,
                _ => return None,
            };
            (root.get("tool_name"), input, path_text(root.get("cwd")?)?)
        }
    };
    let input = input.and_then(Value::as_object);

    let mut run_in = Vec::new();
    for (key, value) in input.into_iter().flatten().chain(&root) {
        // The root's own `cwd` is the folder above, or the one the call runs in: below.
        if is_dir_key(key) && !(key == "cwd" && root.get("cwd") == Some(value)) {
            run_in.push(path_text(value)?);
        }
    }
    if run_in.is_empty()
        && let Some(cwd) = root.get("cwd").and_then(path_text)
        && cwd != folder
    {
        run_in.push(cwd);
    }

    let edit = tool
        .and_then(Value::as_str)
        .zip(input)
        .and_then(|(tool, input)| file_edit(tool, input));
    Some(AskContext {
        folder: Some(folder),
        run_in,
        edit,
    })
}

fn path_text(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (!text.is_empty() && text.len() <= MAX_PATH_BYTES).then(|| text.to_owned())
}

/// The one file a call of a file tool writes. `None` for another tool, or a field not known to
/// only shape that write.
fn file_edit(tool: &str, input: &Map<String, Value>) -> Option<FileEdit> {
    let (path, written, also): (&str, &[&str], &[&str]) = match tool {
        "Write" => ("file_path", &["content"], &[]),
        "Edit" => ("file_path", &["new_string", "old_string"], &["replace_all"]),
        "MultiEdit" => ("file_path", &["edits"], &[]),
        "write_file" => (
            "Path",
            &["Content"],
            &["Overwrite", "Append", "toolAction", "toolSummary"],
        ),
        "edit_file" => (
            "Path",
            &["Replacement", "Target"],
            &["toolAction", "toolSummary"],
        ),
        _ => return None,
    };
    let known = |key: &str| key == path || written.contains(&key) || also.contains(&key);
    if !input.keys().all(|key| known(key)) || !written.iter().all(|key| input.contains_key(*key)) {
        return None;
    }
    let size = |value: &Value| value.as_str().map(str::len);
    // The first of `written` is what ends up in the file.
    let new = input.get(*written.first()?)?;
    let bytes = match new {
        Value::Array(edits) if tool == "MultiEdit" => edits
            .iter()
            .map(|edit| {
                let edit = edit.as_object()?;
                let known = ["old_string", "new_string", "replace_all"];
                if !edit.keys().all(|key| known.contains(&key.as_str())) {
                    return None;
                }
                size(edit.get("new_string")?)
            })
            .sum::<Option<usize>>()?,
        _ => size(new)?,
    };
    Some(FileEdit {
        path: path_text(input.get(path)?)?,
        bytes: u64::try_from(bytes).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_is_described_only_when_every_field_is_known() {
        let write = br#"{"cwd":"/repo","tool_name":"Write","tool_input":{"file_path":"a","content":"12345"}}"#;
        let context = ask_context(write).unwrap_or_default();
        assert_eq!(context.folder.as_deref(), Some("/repo"));
        assert_eq!(context.edit.map(|edit| edit.bytes), Some(5));
        let more = br#"{"cwd":"/repo","tool_name":"Write","tool_input":{"file_path":"a","content":"x","mode":"755"}}"#;
        assert_eq!(ask_context(more).and_then(|context| context.edit), None);
        let shell = br#"{"workspacePaths":["/repo"],"toolCall":{"name":"run_command","args":{"CommandLine":"ls","Cwd":"/away"}}}"#;
        let context = ask_context(shell).unwrap_or_default();
        assert_eq!(context.run_in, ["/away"]);
    }
}
