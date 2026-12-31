use std::io::{self, Write};

use serde_json::Value;
use termoth_protocol::{
    MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES, TimelineActor, TimelineDiffOrigin,
};
use termoth_redact::Redactor;

use crate::AdapterError;
use crate::fs_guard::{parse_timestamp_ms, redact_single_line, redact_text_bounded};
use crate::traits::{
    AdapterSignalCapability, AgentKind, AgentTranscriptAdapter, NormalizedHookPayload,
    NormalizedTranscriptRecord,
};

/// Hard cap on a single JSONL transcript line parsed by built-in adapters (256 KiB).
pub const MAX_JSONL_LINE_BYTES: usize = 256 * 1024;

/// Maximum raw bytes permitted for an individual extracted hook JSON field or serialized
/// `tool_input` fallback (64 KiB = 8x `MAX_PROTOCOL_TEXT_BYTES`). Payloads exceeding this
/// bound are rejected fail-closed before redaction instead of being pre-truncated.
const MAX_HOOK_RAW_FIELD_BYTES: usize = 64 * 1024;

/// Built-in adapter for Claude Code JSONL transcripts and interactive permission/lifecycle hooks.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeAdapter;

/// Built-in adapter for Codex CLI JSONL sessions and permission/pre-tool hooks.
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexAdapter;

/// Built-in adapter for Agy agent transcripts and advisory hooks.
///
/// Honestly declares [`AdapterSignalCapability::TranscriptOnly`] because interactive
/// permission-gating hooks are not available.
#[derive(Debug, Default, Clone, Copy)]
pub struct AgyAdapter;

/// Returns instances of all built-in agent adapters.
pub fn builtin_adapters() -> Vec<Box<dyn AgentTranscriptAdapter>> {
    vec![
        Box::new(ClaudeAdapter),
        Box::new(CodexAdapter),
        Box::new(AgyAdapter),
    ]
}

impl AgentTranscriptAdapter for ClaudeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Claude
    }

    fn capabilities(&self) -> AdapterSignalCapability {
        AdapterSignalCapability::FullHooks
    }

    fn parse_jsonl_line(
        &self,
        line: &str,
        redactor: &Redactor,
    ) -> Option<NormalizedTranscriptRecord> {
        let obj = parse_jsonl_object(line)?;
        let msg_type = obj.get("type").and_then(Value::as_str)?;
        if !matches!(msg_type, "user" | "assistant" | "system") {
            return None;
        }

        let is_sidechain = obj
            .get("isSidechain")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let actor = if is_sidechain {
            TimelineActor::Subagent
        } else {
            match msg_type {
                "user" => TimelineActor::User,
                "assistant" => TimelineActor::Claude,
                _ => TimelineActor::System,
            }
        };

        let timestamp_ms = parse_timestamp_ms(obj.get("timestamp"));
        let raw_id = obj
            .get("uuid")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str);

        let content_val = obj
            .get("message")
            .and_then(|msg| msg.get("content"))
            .or_else(|| obj.get("content"))
            .or_else(|| obj.get("summary"));

        let extracted = extract_claude_content(msg_type, content_val, redactor)?;
        let record_id = build_record_id(raw_id, "claude", &extracted.kind, timestamp_ms, redactor);

        Some(NormalizedTranscriptRecord {
            record_id,
            actor,
            kind: extracted.kind,
            summary: extracted.summary,
            tool_name: extracted.tool_name,
            file_path: extracted.file_path,
            diff_origin: extracted.diff_origin,
            timestamp_ms,
        })
    }

    fn parse_hook_json(
        &self,
        raw: &Value,
        redactor: &Redactor,
    ) -> Result<NormalizedHookPayload, AdapterError> {
        parse_standard_hook_json("claude", raw, redactor)
    }
}

impl AgentTranscriptAdapter for CodexAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn capabilities(&self) -> AdapterSignalCapability {
        AdapterSignalCapability::FullHooks
    }

    fn parse_jsonl_line(
        &self,
        line: &str,
        redactor: &Redactor,
    ) -> Option<NormalizedTranscriptRecord> {
        let obj = parse_jsonl_object(line)?;
        let record_type = obj.get("type").and_then(Value::as_str)?;
        let timestamp_ms = parse_timestamp_ms(obj.get("timestamp"));
        let payload = obj
            .get("payload")
            .and_then(Value::as_object)
            .unwrap_or(&obj);

        match record_type {
            "response_item" => parse_codex_response_item(&obj, payload, timestamp_ms, redactor),
            "event_msg" => parse_codex_event_msg(&obj, payload, timestamp_ms, redactor),
            "turn_context" => parse_codex_turn_context(&obj, payload, timestamp_ms, redactor),
            _ => None,
        }
    }

    fn parse_hook_json(
        &self,
        raw: &Value,
        redactor: &Redactor,
    ) -> Result<NormalizedHookPayload, AdapterError> {
        parse_standard_hook_json("codex", raw, redactor)
    }
}

impl AgentTranscriptAdapter for AgyAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Agy
    }

    fn capabilities(&self) -> AdapterSignalCapability {
        AdapterSignalCapability::TranscriptOnly
    }

    fn parse_jsonl_line(
        &self,
        line: &str,
        redactor: &Redactor,
    ) -> Option<NormalizedTranscriptRecord> {
        let obj = parse_jsonl_object(line)?;
        let role = obj.get("role").and_then(Value::as_str);
        let tool_calls = obj.get("tool_calls").and_then(Value::as_array);
        let content = obj.get("content");

        if role.is_none() && tool_calls.is_none() && content.is_none() {
            return None;
        }

        let actor = match role {
            Some("user") => TimelineActor::User,
            Some("system") => TimelineActor::System,
            _ => TimelineActor::Agy,
        };
        let timestamp_ms = parse_timestamp_ms(
            obj.get("timestamp")
                .or_else(|| obj.get("created_at"))
                .or_else(|| obj.get("ts")),
        );
        let raw_id = obj
            .get("id")
            .or_else(|| obj.get("message_id"))
            .and_then(Value::as_str);

        if let Some(calls) = tool_calls
            && let Some(first_call) = calls.iter().find_map(Value::as_object)
        {
            let func = first_call.get("function").and_then(Value::as_object);
            let raw_tool_name = first_call
                .get("name")
                .or_else(|| func.and_then(|f| f.get("name")))
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let tool_name = redact_single_line(raw_tool_name, redactor, MAX_PROTOCOL_TAG_BYTES);

            let args_val = first_call
                .get("arguments")
                .or_else(|| first_call.get("input"))
                .or_else(|| func.and_then(|f| f.get("arguments")));
            let (raw_cmd, raw_path) = extract_tool_args_fields(args_val);

            let file_path = raw_path
                .as_deref()
                .map(|p| redact_single_line(p, redactor, MAX_PROTOCOL_TEXT_BYTES))
                .filter(|p| !p.is_empty());
            let diff_origin = classify_tool_diff_origin(raw_tool_name);
            let summary_raw =
                build_tool_summary(raw_tool_name, raw_cmd.as_deref(), raw_path.as_deref(), None);
            let summary = redact_single_line(&summary_raw, redactor, MAX_PROTOCOL_TEXT_BYTES);
            let call_id = first_call.get("id").and_then(Value::as_str).or(raw_id);
            let record_id = build_record_id(call_id, "agy", "tool_call", timestamp_ms, redactor);

            return Some(NormalizedTranscriptRecord {
                record_id,
                actor,
                kind: "tool_call".to_owned(),
                summary,
                tool_name: (!tool_name.is_empty()).then_some(tool_name),
                file_path,
                diff_origin,
                timestamp_ms,
            });
        }

        let raw_text = extract_text_from_value(content?)?;
        let summary = redact_single_line(&raw_text, redactor, MAX_PROTOCOL_TEXT_BYTES);
        if summary.is_empty() {
            return None;
        }
        let kind = match role {
            Some("user") => "user_message",
            Some("tool") => "tool_result",
            Some("system") => "system_event",
            _ => "assistant_text",
        };
        let record_id = build_record_id(raw_id, "agy", kind, timestamp_ms, redactor);

        Some(NormalizedTranscriptRecord {
            record_id,
            actor,
            kind: kind.to_owned(),
            summary,
            tool_name: None,
            file_path: None,
            diff_origin: None,
            timestamp_ms,
        })
    }

    fn parse_hook_json(
        &self,
        raw: &Value,
        redactor: &Redactor,
    ) -> Result<NormalizedHookPayload, AdapterError> {
        parse_standard_hook_json("agy", raw, redactor)
    }
}

struct ExtractedContent {
    kind: String,
    summary: String,
    tool_name: Option<String>,
    file_path: Option<String>,
    diff_origin: Option<TimelineDiffOrigin>,
}

fn extract_claude_content(
    msg_type: &str,
    content: Option<&Value>,
    redactor: &Redactor,
) -> Option<ExtractedContent> {
    let val = content?;
    if let Some(text) = val.as_str() {
        let summary = redact_single_line(text, redactor, MAX_PROTOCOL_TEXT_BYTES);
        if summary.is_empty() {
            return None;
        }
        let kind = match msg_type {
            "user" => "user_message",
            "assistant" => "assistant_text",
            _ => "system_event",
        };
        return Some(ExtractedContent {
            kind: kind.to_owned(),
            summary,
            tool_name: None,
            file_path: None,
            diff_origin: None,
        });
    }

    let blocks = val.as_array()?;

    // Prioritize tool_use blocks when present in an assistant message.
    for block in blocks {
        let Some(bobj) = block.as_object() else {
            continue;
        };
        if bobj.get("type").and_then(Value::as_str) == Some("tool_use") {
            let raw_tool_name = bobj.get("name").and_then(Value::as_str).unwrap_or("tool");
            let input = bobj.get("input");
            let (raw_cmd, raw_path) = extract_tool_args_fields(input);
            let raw_desc = input
                .and_then(Value::as_object)
                .and_then(|m| m.get("description"))
                .and_then(Value::as_str);

            let tool_name = redact_single_line(raw_tool_name, redactor, MAX_PROTOCOL_TAG_BYTES);
            let file_path = raw_path
                .as_deref()
                .map(|p| redact_single_line(p, redactor, MAX_PROTOCOL_TEXT_BYTES))
                .filter(|p| !p.is_empty());
            let summary_raw = build_tool_summary(
                raw_tool_name,
                raw_cmd.as_deref(),
                raw_path.as_deref(),
                raw_desc,
            );
            let summary = redact_single_line(&summary_raw, redactor, MAX_PROTOCOL_TEXT_BYTES);
            let diff_origin = classify_tool_diff_origin(raw_tool_name);

            return Some(ExtractedContent {
                kind: "tool_use".to_owned(),
                summary,
                tool_name: (!tool_name.is_empty()).then_some(tool_name),
                file_path,
                diff_origin,
            });
        }
    }

    // Next check tool_result blocks.
    for block in blocks {
        let Some(bobj) = block.as_object() else {
            continue;
        };
        if bobj.get("type").and_then(Value::as_str) == Some("tool_result") {
            let raw_text = bobj
                .get("content")
                .and_then(extract_text_from_value)
                .unwrap_or_else(|| "tool result".to_owned());
            let summary = redact_single_line(&raw_text, redactor, MAX_PROTOCOL_TEXT_BYTES);
            if summary.is_empty() {
                return None;
            }
            return Some(ExtractedContent {
                kind: "tool_result".to_owned(),
                summary,
                tool_name: None,
                file_path: None,
                diff_origin: None,
            });
        }
    }

    // Finally join text blocks.
    let mut texts = Vec::new();
    for block in blocks {
        let Some(bobj) = block.as_object() else {
            continue;
        };
        if bobj.get("type").and_then(Value::as_str) == Some("text")
            && let Some(text) = bobj.get("text").and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            texts.push(text.trim());
        }
    }
    if texts.is_empty() {
        return None;
    }
    let joined = texts.join("\n");
    let summary = redact_single_line(&joined, redactor, MAX_PROTOCOL_TEXT_BYTES);
    if summary.is_empty() {
        return None;
    }
    let kind = match msg_type {
        "user" => "user_message",
        "assistant" => "assistant_text",
        _ => "system_event",
    };
    Some(ExtractedContent {
        kind: kind.to_owned(),
        summary,
        tool_name: None,
        file_path: None,
        diff_origin: None,
    })
}

fn parse_codex_response_item(
    root: &serde_json::Map<String, Value>,
    payload: &serde_json::Map<String, Value>,
    timestamp_ms: u64,
    redactor: &Redactor,
) -> Option<NormalizedTranscriptRecord> {
    let item_type = payload.get("type").and_then(Value::as_str)?;
    let raw_id = payload
        .get("call_id")
        .or_else(|| payload.get("id"))
        .or_else(|| root.get("id"))
        .and_then(Value::as_str);

    match item_type {
        "function_call" | "custom_tool_call" | "tool_call" => {
            let raw_tool_name = payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let args_val = payload.get("arguments").or_else(|| payload.get("input"));
            let (raw_cmd, raw_path) = extract_tool_args_fields(args_val);

            let tool_name = redact_single_line(raw_tool_name, redactor, MAX_PROTOCOL_TAG_BYTES);
            let file_path = raw_path
                .as_deref()
                .map(|p| redact_single_line(p, redactor, MAX_PROTOCOL_TEXT_BYTES))
                .filter(|p| !p.is_empty());
            let summary_raw =
                build_tool_summary(raw_tool_name, raw_cmd.as_deref(), raw_path.as_deref(), None);
            let summary = redact_single_line(&summary_raw, redactor, MAX_PROTOCOL_TEXT_BYTES);
            let diff_origin = classify_tool_diff_origin(raw_tool_name);
            let record_id = build_record_id(raw_id, "codex", "tool_call", timestamp_ms, redactor);

            Some(NormalizedTranscriptRecord {
                record_id,
                actor: TimelineActor::Codex,
                kind: "tool_call".to_owned(),
                summary,
                tool_name: (!tool_name.is_empty()).then_some(tool_name),
                file_path,
                diff_origin,
                timestamp_ms,
            })
        }
        "function_call_output" | "custom_tool_call_output" | "tool_output" => {
            let raw_output = payload
                .get("output")
                .and_then(extract_text_from_value)
                .unwrap_or_default();
            let summary = redact_single_line(&raw_output, redactor, MAX_PROTOCOL_TEXT_BYTES);
            if summary.is_empty() {
                return None;
            }
            let record_id = build_record_id(raw_id, "codex", "tool_output", timestamp_ms, redactor);

            Some(NormalizedTranscriptRecord {
                record_id,
                actor: TimelineActor::Codex,
                kind: "tool_output".to_owned(),
                summary,
                tool_name: None,
                file_path: None,
                diff_origin: None,
                timestamp_ms,
            })
        }
        "message" => {
            let role = payload.get("role").and_then(Value::as_str);
            let actor = match role {
                Some("user") => TimelineActor::User,
                Some("assistant") => TimelineActor::Codex,
                _ => TimelineActor::System,
            };
            let raw_text = payload.get("content").and_then(extract_text_from_value)?;
            let summary = redact_single_line(&raw_text, redactor, MAX_PROTOCOL_TEXT_BYTES);
            if summary.is_empty() {
                return None;
            }
            let kind = match role {
                Some("user") => "user_message",
                Some("assistant") => "assistant_text",
                _ => "system_event",
            };
            let record_id = build_record_id(raw_id, "codex", kind, timestamp_ms, redactor);

            Some(NormalizedTranscriptRecord {
                record_id,
                actor,
                kind: kind.to_owned(),
                summary,
                tool_name: None,
                file_path: None,
                diff_origin: None,
                timestamp_ms,
            })
        }
        _ => None,
    }
}

fn parse_codex_event_msg(
    root: &serde_json::Map<String, Value>,
    payload: &serde_json::Map<String, Value>,
    timestamp_ms: u64,
    redactor: &Redactor,
) -> Option<NormalizedTranscriptRecord> {
    let raw_kind = payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("event_msg");
    let kind = redact_single_line(raw_kind, redactor, MAX_PROTOCOL_TAG_BYTES);
    if kind.is_empty() {
        return None;
    }

    let actor = if raw_kind.starts_with("user") {
        TimelineActor::User
    } else {
        TimelineActor::Codex
    };

    let raw_summary = payload
        .get("message")
        .or_else(|| payload.get("text"))
        .or_else(|| payload.get("summary"))
        .and_then(extract_text_from_value)
        .or_else(|| extract_command_value(payload.get("command")))
        .unwrap_or_else(|| raw_kind.to_owned());
    let summary = redact_single_line(&raw_summary, redactor, MAX_PROTOCOL_TEXT_BYTES);
    if summary.is_empty() {
        return None;
    }

    let raw_path = payload
        .get("file_path")
        .or_else(|| payload.get("path"))
        .and_then(Value::as_str);
    let file_path = raw_path
        .map(|p| redact_single_line(p, redactor, MAX_PROTOCOL_TEXT_BYTES))
        .filter(|p| !p.is_empty());

    let diff_origin = if raw_kind.to_ascii_lowercase().contains("patch") {
        Some(TimelineDiffOrigin::ToolExact)
    } else {
        None
    };

    let raw_id = payload
        .get("call_id")
        .or_else(|| payload.get("id"))
        .or_else(|| root.get("id"))
        .and_then(Value::as_str);
    let record_id = build_record_id(raw_id, "codex", &kind, timestamp_ms, redactor);

    Some(NormalizedTranscriptRecord {
        record_id,
        actor,
        kind,
        summary,
        tool_name: None,
        file_path,
        diff_origin,
        timestamp_ms,
    })
}

fn parse_codex_turn_context(
    root: &serde_json::Map<String, Value>,
    payload: &serde_json::Map<String, Value>,
    timestamp_ms: u64,
    redactor: &Redactor,
) -> Option<NormalizedTranscriptRecord> {
    let mut parts = Vec::new();
    if let Some(model) = payload.get("model").and_then(Value::as_str) {
        parts.push(format!("model={model}"));
    }
    if let Some(policy) = payload.get("approval_policy").and_then(Value::as_str) {
        parts.push(format!("approval={policy}"));
    }
    if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
        parts.push(format!("cwd={cwd}"));
    }
    if parts.is_empty() {
        return None;
    }
    let summary_raw = format!("turn_context: {}", parts.join(" "));
    let summary = redact_single_line(&summary_raw, redactor, MAX_PROTOCOL_TEXT_BYTES);
    let raw_id = payload
        .get("id")
        .or_else(|| root.get("id"))
        .and_then(Value::as_str);
    let record_id = build_record_id(raw_id, "codex", "turn_context", timestamp_ms, redactor);

    Some(NormalizedTranscriptRecord {
        record_id,
        actor: TimelineActor::System,
        kind: "turn_context".to_owned(),
        summary,
        tool_name: None,
        file_path: None,
        diff_origin: None,
        timestamp_ms,
    })
}

fn parse_standard_hook_json(
    agent_kind: &str,
    raw: &Value,
    redactor: &Redactor,
) -> Result<NormalizedHookPayload, AdapterError> {
    let Some(obj) = raw.as_object() else {
        return Err(AdapterError::InvalidHookPayload {
            reason: "hook payload must be a JSON object",
        });
    };

    let raw_event_str = obj
        .get("hook_event_name")
        .or_else(|| obj.get("hook_event"))
        .or_else(|| obj.get("event"))
        .and_then(Value::as_str)
        .ok_or(AdapterError::InvalidHookPayload {
            reason: "missing non-empty hook_event_name",
        })?;
    ensure_hook_field_within_limit(raw_event_str)?;
    let raw_event = raw_event_str.trim();
    if raw_event.is_empty() {
        return Err(AdapterError::InvalidHookPayload {
            reason: "missing non-empty hook_event_name",
        });
    }
    let hook_event = redact_single_line(raw_event, redactor, MAX_PROTOCOL_TAG_BYTES);
    if hook_event.is_empty() {
        return Err(AdapterError::InvalidHookPayload {
            reason: "hook_event_name must contain printable characters",
        });
    }

    let raw_tool_name = match obj
        .get("tool_name")
        .or_else(|| obj.get("tool"))
        .and_then(Value::as_str)
    {
        Some(raw_name) => {
            ensure_hook_field_within_limit(raw_name)?;
            let trimmed = raw_name.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        None => None,
    };
    let tool_name = raw_tool_name
        .map(|name| redact_single_line(name, redactor, MAX_PROTOCOL_TAG_BYTES))
        .filter(|name| !name.is_empty());

    let tool_input = obj.get("tool_input").or_else(|| obj.get("input"));
    let (input_cmd, input_path) =
        extract_tool_args_fields_bounded(tool_input, Some(MAX_HOOK_RAW_FIELD_BYTES))?;

    let raw_path = match input_path {
        Some(path) => Some(path),
        None => match obj
            .get("file_path")
            .or_else(|| obj.get("path"))
            .and_then(Value::as_str)
        {
            Some(raw_p) => {
                ensure_hook_field_within_limit(raw_p)?;
                let trimmed = raw_p.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            None => None,
        },
    };
    let file_path = raw_path
        .as_deref()
        .map(|p| redact_single_line(p, redactor, MAX_PROTOCOL_TEXT_BYTES))
        .filter(|p| !p.is_empty());

    let raw_command = if let Some(cmd) = input_cmd {
        cmd
    } else if let Some(cmd) = extract_command_value_bounded(
        obj.get("command").or_else(|| obj.get("cmd")),
        Some(MAX_HOOK_RAW_FIELD_BYTES),
    )? {
        cmd
    } else if let Some(path) = raw_path {
        path
    } else if let Some(msg) = obj
        .get("message")
        .or_else(|| obj.get("reason"))
        .and_then(Value::as_str)
    {
        ensure_hook_field_within_limit(msg)?;
        msg.to_owned()
    } else if let Some(val) = tool_input.filter(|v| !v.is_null()) {
        serialize_value_within_limit(val, MAX_HOOK_RAW_FIELD_BYTES)?
    } else {
        String::new()
    };
    let command_or_input = redact_text_bounded(&raw_command, redactor, MAX_PROTOCOL_TEXT_BYTES);

    let explicit_summary = obj
        .get("summary")
        .or_else(|| obj.get("message"))
        .and_then(Value::as_str)
        .or_else(|| {
            tool_input
                .and_then(Value::as_object)
                .and_then(|m| m.get("description"))
                .and_then(Value::as_str)
        });
    let raw_summary = match explicit_summary {
        Some(raw_s) => {
            ensure_hook_field_within_limit(raw_s)?;
            raw_s.to_owned()
        }
        None => match (tool_name.as_deref(), command_or_input.as_str()) {
            (Some(tool), cmd) if !cmd.is_empty() => format!("{hook_event} ({tool}): {cmd}"),
            (Some(tool), _) => format!("{hook_event} ({tool})"),
            (None, cmd) if !cmd.is_empty() => format!("{hook_event}: {cmd}"),
            (None, _) => hook_event.clone(),
        },
    };
    let summary = redact_single_line(&raw_summary, redactor, MAX_PROTOCOL_TEXT_BYTES);

    let requires_approval = if hook_event == "PermissionRequest" {
        true
    } else {
        obj.get("requires_approval")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };

    Ok(NormalizedHookPayload {
        agent_kind: agent_kind.to_owned(),
        hook_event,
        tool_name,
        summary,
        command_or_input,
        file_path,
        requires_approval,
    })
}

fn parse_jsonl_object(line: &str) -> Option<serde_json::Map<String, Value>> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_JSONL_LINE_BYTES {
        return None;
    }
    match serde_json::from_str::<Value>(trimmed).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn ensure_hook_field_within_limit(raw: &str) -> Result<(), AdapterError> {
    if raw.len() > MAX_HOOK_RAW_FIELD_BYTES {
        return Err(AdapterError::InvalidHookPayload {
            reason: "hook payload field exceeds maximum allowed size",
        });
    }
    Ok(())
}

fn check_optional_limit(len: usize, max_bytes: Option<usize>) -> Result<(), AdapterError> {
    if let Some(limit) = max_bytes
        && len > limit
    {
        return Err(AdapterError::InvalidHookPayload {
            reason: "hook payload field exceeds maximum allowed size",
        });
    }
    Ok(())
}

fn extract_tool_args_fields(args: Option<&Value>) -> (Option<String>, Option<String>) {
    extract_tool_args_fields_bounded(args, None).unwrap_or((None, None))
}

fn extract_tool_args_fields_bounded(
    args: Option<&Value>,
    max_bytes: Option<usize>,
) -> Result<(Option<String>, Option<String>), AdapterError> {
    let Some(val) = args else {
        return Ok((None, None));
    };
    if let Some(obj) = val.as_object() {
        return extract_fields_from_object_bounded(obj, max_bytes);
    }
    if let Some(raw_str) = val.as_str() {
        check_optional_limit(raw_str.len(), max_bytes)?;
        let trimmed = raw_str.trim();
        if trimmed.len() <= MAX_JSONL_LINE_BYTES
            && let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(trimmed)
        {
            let (cmd, path) = extract_fields_from_object_bounded(&parsed, max_bytes)?;
            if cmd.is_some() || path.is_some() {
                return Ok((cmd, path));
            }
        }
        if !trimmed.is_empty() {
            return Ok((Some(trimmed.to_owned()), None));
        }
    }
    Ok((None, None))
}

fn extract_fields_from_object_bounded(
    obj: &serde_json::Map<String, Value>,
    max_bytes: Option<usize>,
) -> Result<(Option<String>, Option<String>), AdapterError> {
    let cmd = extract_command_value_bounded(
        obj.get("command")
            .or_else(|| obj.get("cmd"))
            .or_else(|| obj.get("patch"))
            .or_else(|| obj.get("input")),
        max_bytes,
    )?;
    let path = match obj
        .get("file_path")
        .or_else(|| obj.get("path"))
        .or_else(|| obj.get("target_file"))
        .or_else(|| obj.get("notebook_path"))
        .and_then(Value::as_str)
    {
        Some(raw_p) => {
            check_optional_limit(raw_p.len(), max_bytes)?;
            let trimmed = raw_p.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        None => None,
    };
    Ok((cmd, path))
}

fn extract_command_value(val: Option<&Value>) -> Option<String> {
    extract_command_value_bounded(val, None).ok().flatten()
}

fn extract_command_value_bounded(
    val: Option<&Value>,
    max_bytes: Option<usize>,
) -> Result<Option<String>, AdapterError> {
    let Some(v) = val else {
        return Ok(None);
    };
    if let Some(s) = v.as_str() {
        check_optional_limit(s.len(), max_bytes)?;
        let trimmed = s.trim();
        return Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()));
    }
    if let Some(arr) = v.as_array() {
        let mut out = String::new();
        for item in arr {
            let Some(part) = item.as_str() else {
                continue;
            };
            let sep = usize::from(!out.is_empty());
            let next_len = out.len().saturating_add(sep).saturating_add(part.len());
            check_optional_limit(next_len, max_bytes)?;
            if sep > 0 {
                out.push(' ');
            }
            out.push_str(part);
        }
        if !out.is_empty() {
            return Ok(Some(out));
        }
    }
    Ok(None)
}

struct BoundedByteWriter {
    buf: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl Write for BoundedByteWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len().saturating_add(data.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "bounded writer limit reached",
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialize_value_within_limit(value: &Value, max_bytes: usize) -> Result<String, AdapterError> {
    let mut writer = BoundedByteWriter {
        buf: Vec::with_capacity(max_bytes.min(1024)),
        limit: max_bytes,
        exceeded: false,
    };
    match serde_json::to_writer(&mut writer, value) {
        Ok(()) => String::from_utf8(writer.buf).map_err(|_| AdapterError::InvalidHookPayload {
            reason: "hook tool_input could not be serialized as UTF-8",
        }),
        Err(_) if writer.exceeded => Err(AdapterError::InvalidHookPayload {
            reason: "hook tool_input exceeds maximum allowed size",
        }),
        Err(_) => Err(AdapterError::InvalidHookPayload {
            reason: "hook tool_input could not be serialized",
        }),
    }
}

fn extract_text_from_value(val: &Value) -> Option<String> {
    if let Some(text) = val.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(arr) = val.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.trim().is_empty() {
                    parts.push(s.trim().to_owned());
                }
            } else if let Some(obj) = item.as_object()
                && let Some(text) = obj
                    .get("text")
                    .or_else(|| obj.get("content"))
                    .and_then(Value::as_str)
                && !text.trim().is_empty()
            {
                parts.push(text.trim().to_owned());
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

fn build_tool_summary(
    tool_name: &str,
    command: Option<&str>,
    file_path: Option<&str>,
    description: Option<&str>,
) -> String {
    let cmd = command.map(str::trim).filter(|s| !s.is_empty());
    let path = file_path.map(str::trim).filter(|s| !s.is_empty());
    let desc = description.map(str::trim).filter(|s| !s.is_empty());
    match (cmd, path, desc) {
        (Some(cmd), _, _) => format!("{tool_name}: {cmd}"),
        (None, Some(path), Some(desc)) => format!("{tool_name}: {path} ({desc})"),
        (None, Some(path), None) => format!("{tool_name}: {path}"),
        (None, None, Some(desc)) => format!("{tool_name}: {desc}"),
        (None, None, None) => tool_name.to_owned(),
    }
}

fn classify_tool_diff_origin(tool_name: &str) -> Option<TimelineDiffOrigin> {
    let lower = tool_name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "edit"
            | "multiedit"
            | "write"
            | "notebookedit"
            | "edit_file"
            | "write_file"
            | "apply_patch"
            | "replace_file_content"
            | "multi_replace_file_content"
    ) {
        Some(TimelineDiffOrigin::ToolExact)
    } else {
        None
    }
}

fn build_record_id(
    raw_id: Option<&str>,
    agent: &str,
    kind: &str,
    timestamp_ms: u64,
    redactor: &Redactor,
) -> String {
    if let Some(id) = raw_id.map(str::trim).filter(|s| !s.is_empty()) {
        let clean = redact_single_line(id, redactor, MAX_PROTOCOL_TAG_BYTES);
        if !clean.is_empty() {
            return clean;
        }
    }
    let fallback = format!("{agent}-{kind}-{timestamp_ms}");
    redact_single_line(&fallback, redactor, MAX_PROTOCOL_TAG_BYTES)
}
