//! The input of an agent's own reading tool: what it reads, and the folder it runs in. The daemon
//! approves such a call without a person only when it can check every path, so this is given only
//! when each field of the call is a known one. Anything else gives nothing, and the ask waits.

use serde_json::{Map, Value};
use termoth_protocol::{ExactCommand, ExactPart, ExactText};

use crate::exact::EVENT_KEYS;
use crate::payload::{ENVELOPE_KEYS, RepeatedKeys};

/// The field of the returned input that holds the folder the ask runs in.
const FOLDER: &str = "folder";

/// A reading tool: the fields that say what is read, and those that only shape the answer.
struct Reader {
    name: &'static str,
    reads: &'static [&'static str],
    shapes: &'static [&'static str],
}

const fn reader(
    name: &'static str,
    reads: &'static [&'static str],
    shapes: &'static [&'static str],
) -> Reader {
    Reader {
        name,
        reads,
        shapes,
    }
}

/// Claude Code's.
const CLAUDE: [Reader; 4] = [
    reader(
        "Read",
        &["file_path"],
        &["offset", "limit", "pages", "allow_large"],
    ),
    reader("LS", &["path"], &["ignore"]),
    reader("Glob", &["pattern", "path"], &[]),
    reader(
        "Grep",
        &["pattern", "path", "glob", "output_mode"],
        &[
            "type",
            "-n",
            "-i",
            "-o",
            "-A",
            "-B",
            "-C",
            "context",
            "head_limit",
            "multiline",
            "offset",
        ],
    ),
];

/// Antigravity's.
const AGY: [Reader; 4] = [
    reader(
        "view_file",
        &["AbsolutePath"],
        &["StartLine", "EndLine", "toolAction", "toolSummary"],
    ),
    reader(
        "list_dir",
        &["DirectoryPath"],
        &["toolAction", "toolSummary"],
    ),
    reader(
        "find_by_name",
        &["SearchDirectory", "Pattern"],
        &["toolAction", "toolSummary"],
    ),
    reader(
        "grep_search",
        &["SearchPath", "Query", "Includes"],
        &[
            "CaseInsensitive",
            "IsRegex",
            "MatchPerLine",
            "toolAction",
            "toolSummary",
        ],
    ),
];

pub(crate) fn read_input(raw_stdin: &[u8]) -> Option<ExactCommand> {
    if serde_json::from_slice::<RepeatedKeys>(raw_stdin).map_or(true, |found| found.0) {
        return None;
    }
    let root: Map<String, Value> = serde_json::from_slice(raw_stdin).ok()?;
    let known_root = |key: &String| {
        key == "tool_input" || ENVELOPE_KEYS.contains(&key.as_str()) || EVENT_KEYS.contains(&&**key)
    };
    if !root.keys().all(known_root) {
        return None;
    }
    let (reader, input, folder) = if let Some(call) = root.get("toolCall") {
        let call = call.as_object()?;
        let known = |key: &String| matches!(key.as_str(), "name" | "args" | "id");
        if !call.keys().all(known) || root.contains_key("tool_input") {
            return None;
        }
        let name = call.get("name")?.as_str()?;
        // With more than one workspace, which one the ask runs in is not known.
        let [folder] = root.get("workspacePaths")?.as_array()?.as_slice() else {
            return None;
        };
        let reader = AGY.iter().find(|reader| reader.name == name)?;
        (reader, call.get("args")?.as_object()?, folder)
    } else {
        let name = root.get("tool_name")?.as_str()?;
        let reader = CLAUDE.iter().find(|reader| reader.name == name)?;
        (
            reader,
            root.get("tool_input")?.as_object()?,
            root.get("cwd")?,
        )
    };

    let mut parts = vec![part(FOLDER, folder)?];
    for (key, value) in input {
        if reader.reads.contains(&key.as_str()) {
            parts.push(part(key, value)?);
        } else if !reader.shapes.contains(&key.as_str()) || value.is_object() {
            return None;
        }
    }
    ExactCommand {
        parts,
        missing_bytes: 0,
        missing_words: 0,
    }
    .bounded()
}

/// Non-empty text, or a list of it.
fn part(field: &str, value: &Value) -> Option<ExactPart> {
    let text = |value: &Value| {
        let text = value.as_str().filter(|text| !text.is_empty())?;
        Some(ExactText::new(text.to_owned()))
    };
    let (argv, words) = match value {
        Value::Array(items) if !items.is_empty() => {
            (true, items.iter().map(text).collect::<Option<_>>()?)
        }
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
    fn a_reading_call_is_given_only_when_every_field_is_known() {
        let given = |input: &str| {
            let payload = format!(
                r#"{{"hook_event_name":"PreToolUse","cwd":"/repo","tool_name":"Read","tool_input":{input}}}"#
            );
            read_input(payload.as_bytes()).map(|exact| exact.parts.len())
        };
        assert_eq!(given(r#"{"file_path":"a","limit":5}"#), Some(2));
        assert_eq!(
            given(r#"{"file_path":"a","also_read":"/etc/passwd"}"#),
            None
        );
        assert_eq!(given(r#"{"file_path":"a","file_path":"b"}"#), None);
    }
}
