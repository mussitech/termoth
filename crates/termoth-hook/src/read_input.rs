//! The input of an agent's own tool that runs no command: what a reading tool reads, what a web
//! tool or a subagent is asked, and the folder it runs in. The daemon judges such a call only on
//! all of it, so this is given only when each field of the call is a known one. Anything else
//! gives nothing, and the ask waits.

use serde_json::{Map, Value};
use termoth_protocol::{ExactCommand, ExactPart, ExactText};

use crate::exact::EVENT_KEYS;
use crate::payload::{ENVELOPE_KEYS, RepeatedKeys};

/// The field of the returned input that holds the folder the ask runs in.
const FOLDER: &str = "folder";

/// A tool: the fields that say what is read or asked, and those that only shape the answer.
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
const CLAUDE: [Reader; 8] = [
    reader("WebFetch", &["url", "prompt"], &[]),
    reader(
        "WebSearch",
        &["query", "allowed_domains", "blocked_domains"],
        &[],
    ),
    // No `mode`: it can give a subagent rights that the session asking does not have.
    reader(
        "Task",
        &["prompt", "description", "subagent_type", "isolation"],
        &["run_in_background", "model", "name"],
    ),
    reader(
        "Agent",
        &["prompt", "description", "subagent_type", "isolation"],
        &["run_in_background", "model", "name"],
    ),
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
const AGY: [Reader; 5] = [
    reader(
        "read_file",
        &["AbsolutePath", "Path"],
        &["StartLine", "EndLine", "toolAction", "toolSummary"],
    ),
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
        // One workspace, or a list of them.
        let folder = match root.get("workspacePaths")? {
            Value::Array(folders) if folders.len() == 1 => folders.first()?,
            folders => folders,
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
        // A list that names nothing, as no blocked domain.
        if value.as_array().is_some_and(Vec::is_empty) {
            continue;
        }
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

        let parts = |tool: &str, input: &str| {
            let payload = format!(r#"{{"cwd":"/repo","tool_name":"{tool}","tool_input":{input}}}"#);
            read_input(payload.as_bytes()).map(|exact| exact.parts.len())
        };
        let task = r#"{"prompt":"p","description":"d","subagent_type":"x"}"#;
        assert_eq!(parts("Task", task), Some(4));
        assert_eq!(
            parts("Agent", r#"{"prompt":"p","mode":"bypassPermissions"}"#),
            None
        );
        assert_eq!(parts("WebFetch", r#"{"url":"u","prompt":"p"}"#), Some(3));
        assert_eq!(
            parts("WebSearch", r#"{"query":"q","blocked_domains":[]}"#),
            Some(2)
        );
        assert_eq!(parts("mcp__x__fetch", r#"{"url":"u"}"#), None);
    }
}
