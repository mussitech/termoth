use core::fmt;
use std::borrow::Cow;
use std::path::Path;

use serde::{Deserialize, Serialize};
use termoth_protocol::{
    ApprovalRiskLevel, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES,
    PendingAskPriority, PendingAskSource, PendingAskSummary,
};
use termoth_redact::Redactor;

use crate::AdapterError;
use crate::fs_guard::{
    read_bounded_utf8_file, redact_single_line, redact_single_line_unbounded, truncate_utf8,
};

/// Maximum byte size accepted when reading a work-state or pending-decisions markdown file (256 KiB).
pub const MAX_MARKDOWN_BYTES: usize = 256 * 1024;

/// Maximum number of items retained per section in [`WorkStateSummary`].
pub const MAX_WORK_STATE_ITEMS_PER_SECTION: usize = 256;

/// Redacted structured summary parsed from a generic coordinator work-state markdown file.
///
/// Item contents are redacted in [`fmt::Debug`] output so structured logs never leak
/// task descriptions or workspace notes.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkStateSummary {
    pub open_items: Vec<String>,
    pub running_now: Vec<String>,
    pub decisions_pending: Vec<String>,
    pub done: Vec<String>,
}

impl fmt::Debug for WorkStateSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkStateSummary")
            .field("open_items_len", &self.open_items.len())
            .field("running_now_len", &self.running_now.len())
            .field("decisions_pending_len", &self.decisions_pending.len())
            .field("done_len", &self.done.len())
            .finish()
    }
}

/// Redacted structured decision entry parsed from a generic pending-decisions markdown file.
///
/// Free-text fields are redacted in [`fmt::Debug`] output so structured logs never leak
/// decision prompts or options.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionEntry {
    pub question: String,
    pub options: Option<String>,
    pub recommendation: Option<String>,
    pub line_number: usize,
}

impl fmt::Debug for DecisionEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecisionEntry")
            .field("line_number", &self.line_number)
            .field("question_len", &self.question.len())
            .field("options_len", &self.options.as_ref().map(String::len))
            .field(
                "recommendation_len",
                &self.recommendation.as_ref().map(String::len),
            )
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkSection {
    None,
    OpenItems,
    RunningNow,
    DecisionsPending,
    Done,
}

/// Reads and parses a generic work-state markdown file from disk.
///
/// Rejects symlinks, non-regular files, and files larger than [`MAX_MARKDOWN_BYTES`].
pub fn read_work_state_file(
    path: &Path,
    redactor: &Redactor,
) -> Result<WorkStateSummary, AdapterError> {
    let content = read_bounded_utf8_file(path, MAX_MARKDOWN_BYTES)?;
    Ok(parse_work_state_markdown(&content, redactor))
}

/// Parses generic coordinator work-state markdown sections (`## Open Items`,
/// `## Running now`, `## Decisions pending`, `## Done`) with redaction applied first.
pub fn parse_work_state_markdown(content: &str, redactor: &Redactor) -> WorkStateSummary {
    let mut summary = WorkStateSummary::default();
    let mut section = WorkSection::None;
    let mut in_code_fence = false;

    let redacted_doc = redact_document_preserving_lines(content, redactor);
    let lines: Vec<&str> = redacted_doc.lines().collect();
    let mut idx = 0usize;
    while idx < lines.len() {
        let Some(&raw_line) = lines.get(idx) else {
            break;
        };
        let trimmed = raw_line.trim();
        if is_code_fence(trimmed) {
            in_code_fence = !in_code_fence;
            idx += 1;
            continue;
        }
        if in_code_fence || trimmed.is_empty() || trimmed.starts_with("<!--") {
            idx += 1;
            continue;
        }

        if let Some(heading) = parse_section_heading(trimmed) {
            section = heading;
            idx += 1;
            continue;
        }
        if trimmed.starts_with('#') {
            section = WorkSection::None;
            idx += 1;
            continue;
        }

        let target_len = match section {
            WorkSection::OpenItems => summary.open_items.len(),
            WorkSection::RunningNow => summary.running_now.len(),
            WorkSection::DecisionsPending => summary.decisions_pending.len(),
            WorkSection::Done => summary.done.len(),
            WorkSection::None => {
                idx += 1;
                continue;
            }
        };
        if target_len >= MAX_WORK_STATE_ITEMS_PER_SECTION {
            idx += 1;
            continue;
        }

        // Skip markdown table header + separator rows.
        if trimmed.starts_with('|')
            && lines
                .get(idx + 1)
                .is_some_and(|next| is_markdown_table_separator(next.trim()))
        {
            idx += 2;
            continue;
        }
        if is_markdown_table_separator(trimmed) {
            idx += 1;
            continue;
        }

        // Redact the full line before splitting columns on `|` so secrets containing
        // literal pipe characters cannot be split into unredacted halves.
        let redacted_line = redact_single_line_unbounded(raw_line, redactor);
        let item_redacted = if let Some(bullet) = extract_bullet_body(&redacted_line, true) {
            Some(bullet)
        } else if redacted_line.starts_with('|') {
            extract_table_cells(&redacted_line)
                .filter(|cells| !cells.is_empty())
                .map(|cells| cells.join(" | "))
        } else {
            None
        };

        if let Some(item) = item_redacted {
            let redacted = redact_single_line(&item, redactor, MAX_PROTOCOL_TEXT_BYTES);
            if !redacted.is_empty() {
                match section {
                    WorkSection::OpenItems => summary.open_items.push(redacted),
                    WorkSection::RunningNow => summary.running_now.push(redacted),
                    WorkSection::DecisionsPending => summary.decisions_pending.push(redacted),
                    WorkSection::Done => summary.done.push(redacted),
                    WorkSection::None => {}
                }
            }
        }

        idx += 1;
    }

    summary
}

/// Reads and parses a generic pending-decisions markdown file into prioritized
/// [`PendingAskSummary`] records (`P3Decision`, `DecisionFile`).
///
/// Rejects symlinks, non-regular files, and files larger than [`MAX_MARKDOWN_BYTES`].
pub fn read_decisions_file(
    path: &Path,
    observed_at_ms: u64,
    redactor: &Redactor,
) -> Result<Vec<PendingAskSummary>, AdapterError> {
    let content = read_bounded_utf8_file(path, MAX_MARKDOWN_BYTES)?;
    let raw_tag = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("decisions");
    Ok(parse_decisions_markdown(
        &content,
        raw_tag,
        observed_at_ms,
        redactor,
    ))
}

/// Parses pending decision bullet/table lines into redacted [`DecisionEntry`] items.
pub fn parse_decision_entries(content: &str, redactor: &Redactor) -> Vec<DecisionEntry> {
    let mut entries = Vec::new();
    let mut in_code_fence = false;

    let redacted_doc = redact_document_preserving_lines(content, redactor);
    let lines: Vec<&str> = redacted_doc.lines().collect();
    let mut idx = 0usize;
    while idx < lines.len() && entries.len() < MAX_PENDING_ASKS {
        let Some(&raw_line) = lines.get(idx) else {
            break;
        };
        let line_number = idx + 1;
        let trimmed = raw_line.trim();

        if is_code_fence(trimmed) {
            in_code_fence = !in_code_fence;
            idx += 1;
            continue;
        }
        if in_code_fence
            || trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("<!--")
        {
            idx += 1;
            continue;
        }

        // Skip markdown table header + separator pair regardless of heading language.
        if trimmed.starts_with('|')
            && lines
                .get(idx + 1)
                .is_some_and(|next| is_markdown_table_separator(next.trim()))
        {
            idx += 2;
            continue;
        }
        if is_markdown_table_separator(trimmed) {
            idx += 1;
            continue;
        }

        // Redact the full line before splitting columns on `|` so secrets containing
        // literal pipe characters cannot be split into unredacted halves.
        let redacted_line = redact_single_line_unbounded(raw_line, redactor);
        if redacted_line.starts_with('|') {
            if let Some(cells) = extract_table_cells(&redacted_line)
                && let Some(entry) = decision_from_parts(&cells, line_number, redactor)
            {
                entries.push(entry);
            }
            idx += 1;
            continue;
        }

        // Ignore completed checkbox tasks (`- [x] ...`) when projecting pending decisions.
        if let Some(bullet_body) = extract_bullet_body(&redacted_line, false) {
            let parts: Vec<String> = bullet_body
                .split('|')
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect();
            if let Some(entry) = decision_from_parts(&parts, line_number, redactor) {
                entries.push(entry);
            }
        }

        idx += 1;
    }

    entries
}

/// Parses pending decisions markdown and projects entries into [`PendingAskSummary`] records
/// with [`PendingAskPriority::P3Decision`] and [`PendingAskSource::DecisionFile`].
pub fn parse_decisions_markdown(
    content: &str,
    source_tag: &str,
    observed_at_ms: u64,
    redactor: &Redactor,
) -> Vec<PendingAskSummary> {
    let entries = parse_decision_entries(content, redactor);
    let redacted_tag = redact_single_line(source_tag, redactor, MAX_PROTOCOL_TAG_BYTES);
    let safe_tag = sanitize_source_tag(&redacted_tag);

    entries
        .into_iter()
        .map(|entry| {
            let ask_id_raw = format!("decision-{safe_tag}-{}", entry.line_number);
            let ask_id = truncate_utf8(&ask_id_raw, MAX_PROTOCOL_TAG_BYTES).to_owned();

            let detail = match (&entry.options, &entry.recommendation) {
                (Some(opts), Some(rec)) => {
                    let combined = format!("Options: {opts} | Recommendation: {rec}");
                    truncate_utf8(&combined, MAX_PROTOCOL_TEXT_BYTES).to_owned()
                }
                (Some(opts), None) => {
                    let combined = format!("Options: {opts}");
                    truncate_utf8(&combined, MAX_PROTOCOL_TEXT_BYTES).to_owned()
                }
                (None, Some(rec)) => {
                    let combined = format!("Recommendation: {rec}");
                    truncate_utf8(&combined, MAX_PROTOCOL_TEXT_BYTES).to_owned()
                }
                (None, None) => entry.question.clone(),
            };

            PendingAskSummary {
                ask_id,
                priority: PendingAskPriority::P3Decision,
                source: PendingAskSource::DecisionFile,
                pane_id: None,
                approval_id: None,
                payload_sha256: None,
                title: entry.question,
                detail,
                risk_level: ApprovalRiskLevel::Normal,
                created_at_ms: observed_at_ms,
            }
        })
        .collect()
}

fn decision_from_parts(
    parts: &[String],
    line_number: usize,
    redactor: &Redactor,
) -> Option<DecisionEntry> {
    let raw_question = parts.first()?.trim();
    let question = redact_single_line(raw_question, redactor, MAX_PROTOCOL_TEXT_BYTES);
    if question.is_empty() {
        return None;
    }

    let options = parts
        .get(1)
        .map(|raw| redact_single_line(raw, redactor, MAX_PROTOCOL_TEXT_BYTES))
        .filter(|s| !s.is_empty());

    let recommendation = if parts.len() > 2 {
        let joined = parts
            .get(2..)
            .map_or_else(String::new, |rest| rest.join(" | "));
        let redacted = redact_single_line(&joined, redactor, MAX_PROTOCOL_TEXT_BYTES);
        (!redacted.is_empty()).then_some(redacted)
    } else {
        None
    };

    Some(DecisionEntry {
        question,
        options,
        recommendation,
        line_number,
    })
}

fn parse_section_heading(trimmed: &str) -> Option<WorkSection> {
    let heading = trimmed.strip_prefix("##")?.trim_start_matches('#').trim();
    if heading.is_empty() {
        return None;
    }
    let normalized = heading.to_ascii_lowercase();
    match normalized.as_str() {
        "open items" | "open" => Some(WorkSection::OpenItems),
        "running now" | "running" | "active" => Some(WorkSection::RunningNow),
        "decisions pending" | "pending decisions" | "decisions" => {
            Some(WorkSection::DecisionsPending)
        }
        "done" | "completed" => Some(WorkSection::Done),
        _ => Some(WorkSection::None),
    }
}

fn is_code_fence(trimmed: &str) -> bool {
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

fn is_markdown_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    trimmed
        .bytes()
        .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

fn extract_table_cells(trimmed: &str) -> Option<Vec<String>> {
    let without_leading = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = without_leading.strip_suffix('|').unwrap_or(without_leading);
    let cells: Vec<String> = inner
        .split('|')
        .map(|cell| cell.trim().to_owned())
        .collect();
    if cells.iter().all(String::is_empty) {
        None
    } else {
        Some(cells)
    }
}

fn extract_bullet_body(trimmed: &str, include_checked: bool) -> Option<String> {
    let after_marker = if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        rest.trim()
    } else {
        let digits_len = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 {
            return None;
        }
        let after_digits = trimmed.get(digits_len..)?;
        let rest = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))?;
        rest.trim()
    };

    if after_marker == "[ ]" || after_marker == "[x]" || after_marker == "[X]" {
        return None;
    }
    if let Some(unchecked) = after_marker.strip_prefix("[ ] ") {
        let body = unchecked.trim();
        return (!body.is_empty()).then(|| body.to_owned());
    }
    if let Some(checked) = after_marker
        .strip_prefix("[x] ")
        .or_else(|| after_marker.strip_prefix("[X] "))
    {
        if !include_checked {
            return None;
        }
        let body = checked.trim();
        return (!body.is_empty()).then(|| body.to_owned());
    }

    (!after_marker.is_empty()).then(|| after_marker.to_owned())
}

/// Redacts multi-line secrets across the full markdown document before `.lines()` splitting,
/// emitting the exact number of `\n` characters covered by each redacted span so 1-based line
/// numbers of all subsequent entries remain accurate.
fn redact_document_preserving_lines<'a>(content: &'a str, redactor: &Redactor) -> Cow<'a, str> {
    let report = redactor.redact_with_report(content);
    if report.findings.is_empty() {
        return Cow::Borrowed(content);
    }

    let mut out = String::with_capacity(content.len());
    let mut cursor = 0usize;
    for finding in &report.findings {
        let start = finding.byte_range.start;
        let end = finding.byte_range.end;
        if start < cursor || end > content.len() || start >= end {
            continue;
        }
        let Some(span) = content.get(start..end) else {
            continue;
        };
        if let Some(prefix) = content.get(cursor..start) {
            out.push_str(prefix);
        }
        out.push_str("[REDACTED:");
        out.push_str(&finding.kind);
        out.push(':');
        out.push_str(&finding.hash_prefix);
        out.push(']');
        let newline_count = span.bytes().filter(|&b| b == b'\n').count();
        for _ in 0..newline_count {
            out.push('\n');
        }
        cursor = end;
    }
    if let Some(tail) = content.get(cursor..) {
        out.push_str(tail);
    }
    Cow::Owned(out)
}

fn sanitize_source_tag(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            if out.len() >= 48 {
                break;
            }
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
            if out.len() >= 48 {
                break;
            }
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "decisions".to_owned()
    } else {
        trimmed.to_owned()
    }
}
