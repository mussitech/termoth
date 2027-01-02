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
    let (tool, input, folders) = match root.get("toolCall") {
        Some(call) => {
            if !inputs.is_empty() {
                return None;
            }
            let folders = root
                .get("workspacePaths")?
                .as_array()?
                .iter()
                .map(path_text)
                .collect::<Option<Vec<_>>>()?;
            let call = call.as_object()?;
            (call.get("name"), call.get("args"), folders)
        }
        None => {
            let input = match inputs.as_slice() {
                [input] => Some(*input),
                [] => None,
                _ => return None,
            };
            let cwd = path_text(root.get("cwd")?)?;
            (root.get("tool_name"), input, vec![cwd])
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
        && !folders.contains(&cwd)
    {
        run_in.push(cwd);
    }

    let edit = tool
        .and_then(Value::as_str)
        .zip(input)
        .and_then(|(tool, input)| file_edit(tool, input));
    Some(AskContext {
        folders,
        run_in,
        edit,
    })
}

fn path_text(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (!text.is_empty() && text.len() <= MAX_PATH_BYTES).then(|| text.to_owned())
}

/// The field in which a file tool names the file it writes.
pub(crate) fn file_path_key(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "Write" | "Edit" | "MultiEdit" => "file_path",
        "NotebookEdit" => "notebook_path",
        "write_file" | "edit_file" => "Path",
        "write_to_file" | "replace_file_content" | "multi_replace_file_content" => "TargetFile",
        _ => return None,
    })
}

/// The one file a call of a file tool writes. `None` for another tool, or a field not known to
/// only shape that write.
fn file_edit(tool: &str, input: &Map<String, Value>) -> Option<FileEdit> {
    // Antigravity's description of one replacement.
    const REPLACE: &[&str] = &[
        "StartLine",
        "EndLine",
        "AllowMultiple",
        "Instruction",
        "Description",
        "CodeMarkupLanguage",
        "TargetLintErrorIds",
        "Complexity",
        "toolAction",
        "toolSummary",
    ];
    let path = file_path_key(tool)?;
    let (written, also): (&[&str], &[&str]) = match tool {
        "Write" => (&["content"], &[]),
        "Edit" => (&["new_string", "old_string"], &["replace_all"]),
        "MultiEdit" => (&["edits"], &[]),
        "NotebookEdit" => (&["new_source"], &["cell_id", "cell_type", "edit_mode"]),
        "write_file" => (
            &["Content"],
            &["Overwrite", "Append", "toolAction", "toolSummary"],
        ),
        "edit_file" => (&["Replacement", "Target"], &["toolAction", "toolSummary"]),
        "write_to_file" => (
            &["CodeContent"],
            &[
                "Overwrite",
                "EmptyFile",
                "Description",
                "IsArtifact",
                "ArtifactMetadata",
                "Complexity",
                "toolAction",
                "toolSummary",
            ],
        ),
        "replace_file_content" => (&["ReplacementContent", "TargetContent"], REPLACE),
        "multi_replace_file_content" => (&["ReplacementChunks"], REPLACE),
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
        Value::Array(edits) if tool == "MultiEdit" => chunk_bytes(
            edits,
            "new_string",
            &["old_string", "new_string", "replace_all"],
        )?,
        Value::Array(chunks) if tool == "multi_replace_file_content" => chunk_bytes(
            chunks,
            "ReplacementContent",
            &[
                "ReplacementContent",
                "TargetContent",
                "StartLine",
                "EndLine",
                "AllowMultiple",
            ],
        )?,
        _ => size(new)?,
    };
    // A path that the card would show as another one names no file.
    let path = path_text(input.get(path)?).filter(|path| {
        path.trim() == path && !path.contains("  ") && !path.contains(char::is_control)
    })?;
    Some(FileEdit {
        path,
        bytes: u64::try_from(bytes).ok()?,
    })
}

/// The bytes the replacements of one call write, `None` for a field not among `known`.
fn chunk_bytes(chunks: &[Value], written: &str, known: &[&str]) -> Option<usize> {
    chunks
        .iter()
        .map(|chunk| {
            let chunk = chunk.as_object()?;
            if !chunk.keys().all(|key| known.contains(&key.as_str())) {
                return None;
            }
            chunk.get(written)?.as_str().map(str::len)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_is_described_only_when_every_field_is_known() {
        let write = br#"{"cwd":"/repo","tool_name":"Write","tool_input":{"file_path":"a","content":"12345"}}"#;
        let context = ask_context(write).unwrap_or_default();
        assert_eq!(context.folders, ["/repo"]);
        assert_eq!(context.edit.map(|edit| edit.bytes), Some(5));
        let more = br#"{"cwd":"/repo","tool_name":"Write","tool_input":{"file_path":"a","content":"x","mode":"755"}}"#;
        assert_eq!(ask_context(more).and_then(|context| context.edit), None);
        let shell = br#"{"workspacePaths":["/repo"],"toolCall":{"name":"run_command","args":{"CommandLine":"ls","Cwd":"/away"}}}"#;
        let context = ask_context(shell).unwrap_or_default();
        assert_eq!(context.run_in, ["/away"]);
        // Each workspace is a project folder, and each writer of Antigravity is an edit.
        let writes = br#"{"workspacePaths":["/a","/b"],"toolCall":{"name":"multi_replace_file_content","args":{"TargetFile":"/b/x","ReplacementChunks":[{"TargetContent":"o","ReplacementContent":"123"}]}}}"#;
        let context = ask_context(writes).unwrap_or_default();
        assert_eq!(context.folders, ["/a", "/b"]);
        assert_eq!(context.edit.map(|edit| edit.bytes), Some(3));
        let notebook = br#"{"cwd":"/repo","tool_name":"NotebookEdit","tool_input":{"notebook_path":"/repo/n.ipynb","new_source":"12"}}"#;
        let edit = ask_context(notebook).and_then(|context| context.edit);
        assert_eq!(edit.map(|edit| edit.bytes), Some(2));
    }
}
