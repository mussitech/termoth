use std::cmp::Reverse;

use rusqlite::{OptionalExtension, Row, Transaction, TransactionBehavior, params};
use termoth_redact::{Redactor, sha256_prefix4};

use crate::queries::{clamp_limit, require_non_empty};
use crate::{
    ApprovalOutcome, ApprovalRecord, ApprovalRiskLevel, HookEventRecord, NewApprovalRecord,
    NewHookEventRecord, NewTimelineEventRecord, Store, StoreError, TimelineActor,
    TimelineDiffOrigin, TimelineEventRecord,
};

/// Maximum number of pending approval records returned in a single [`Store::list_pending_approvals`] call.
pub const MAX_PENDING_ASKS: usize = 256;

/// Maximum number of timeline events returned in a single [`Store::list_timeline_events`] call.
pub const MAX_TIMELINE_EVENTS: usize = 1_000;

/// Maximum number of hook events returned in a single [`Store::list_hook_events`] call.
pub const MAX_HOOK_EVENTS: usize = 1_000;

/// Default maximum number of rows retained in `timeline_events` before oldest rows are pruned.
pub const MAX_STORED_TIMELINE_EVENTS: usize = 10_000;

/// Default maximum number of rows retained in `hook_events` before oldest rows are pruned.
pub const MAX_STORED_HOOK_EVENTS: usize = 5_000;

const MAX_TAG_BYTES: usize = 128;
const MAX_TITLE_BYTES: usize = 512;
const MAX_DIFF_PATH_BYTES: usize = 512;
const MAX_TEXT_BYTES: usize = 8 * 1024;

impl Store {
    /// Persists a new pending compare-and-swap approval record after redacting all text fields.
    ///
    /// Every text field is redacted over both raw and control-collapsed forms before UTF-8
    /// truncation and SQLite binding. Duplicate `approval_id` inserts fail without overwriting
    /// existing approval rows.
    pub fn record_approval(&self, record: &NewApprovalRecord) -> Result<(), StoreError> {
        let approval_id = u64_to_i64(
            record.approval_id,
            "approval_id exceeds SQLite integer range",
        )?;
        let pane_id = record
            .pane_id
            .map(|id| u64_to_i64(id, "approval pane_id exceeds SQLite integer range"))
            .transpose()?;
        let created_at_ms = u64_to_i64(
            record.created_at_ms,
            "approval created_at_ms exceeds SQLite integer range",
        )?;
        let deadline_ms = u64_to_i64(
            record.deadline_ms,
            "approval deadline_ms exceeds SQLite integer range",
        )?;

        let agent_kind = redact_text(&self.redactor, &record.agent_kind, MAX_TAG_BYTES, true);
        require_non_empty(&agent_kind, "approval agent_kind must not be empty")?;
        let hook_event = redact_text(&self.redactor, &record.hook_event, MAX_TAG_BYTES, true);
        require_non_empty(&hook_event, "approval hook_event must not be empty")?;
        let summary = redact_text(&self.redactor, &record.summary, MAX_TEXT_BYTES, false);
        let redacted_command = redact_text(
            &self.redactor,
            &record.redacted_command,
            MAX_TEXT_BYTES,
            false,
        );
        let reason = redact_text(&self.redactor, &record.reason, MAX_TEXT_BYTES, false);

        let mut stmt = self.conn.prepare_cached(
            "INSERT INTO approvals (
                 approval_id, pane_id, agent_kind, hook_event, summary, redacted_command,
                 payload_sha256, risk_level, reason, outcome, resolution_reason,
                 created_at_ms, deadline_ms, resolved_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, ?10, ?11, NULL)",
        )?;
        stmt.execute(params![
            approval_id,
            pane_id,
            agent_kind,
            hook_event,
            summary,
            redacted_command,
            record.payload_sha256.as_slice(),
            record.risk_level.as_str(),
            reason,
            created_at_ms,
            deadline_ms,
        ])?;
        Ok(())
    }

    /// Fetches a single persisted approval record by `approval_id`.
    pub fn get_approval(&self, approval_id: u64) -> Result<Option<ApprovalRecord>, StoreError> {
        let approval_id_i64 = u64_to_i64(approval_id, "approval_id exceeds SQLite integer range")?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT approval_id, pane_id, agent_kind, hook_event, summary, redacted_command,
                    payload_sha256, risk_level, reason, outcome, resolution_reason,
                    created_at_ms, deadline_ms, resolved_at_ms
             FROM approvals
             WHERE approval_id = ?1",
        )?;
        let raw = stmt
            .query_row(params![approval_id_i64], decode_raw_approval)
            .optional()?;
        raw.map(RawApproval::into_approval).transpose()
    }

    /// Atomically resolves a pending approval using SQL compare-and-swap on `payload_sha256`.
    ///
    /// Returns `Ok(true)` if and only if the row existed, was still pending (`outcome IS NULL`),
    /// and matched `expected_payload_sha256` exactly. Any digest mismatch, missing ID, or
    /// already-resolved row returns `Ok(false)` without modifying stored state.
    pub fn resolve_approval_cas(
        &self,
        approval_id: u64,
        expected_payload_sha256: &[u8; 32],
        outcome: ApprovalOutcome,
        resolution_reason: Option<&str>,
        resolved_at_ms: u64,
    ) -> Result<bool, StoreError> {
        let approval_id_i64 = u64_to_i64(approval_id, "approval_id exceeds SQLite integer range")?;
        let resolved_at_ms_i64 = u64_to_i64(
            resolved_at_ms,
            "approval resolved_at_ms exceeds SQLite integer range",
        )?;
        let redacted_reason =
            resolution_reason.map(|text| redact_text(&self.redactor, text, MAX_TEXT_BYTES, false));

        let mut stmt = self.conn.prepare_cached(
            "UPDATE approvals
             SET outcome = ?1, resolution_reason = ?2, resolved_at_ms = ?3
             WHERE approval_id = ?4
               AND outcome IS NULL
               AND payload_sha256 = ?5",
        )?;
        let rows_affected = stmt.execute(params![
            outcome.as_str(),
            redacted_reason,
            resolved_at_ms_i64,
            approval_id_i64,
            expected_payload_sha256.as_slice(),
        ])?;
        Ok(rows_affected == 1)
    }

    /// Lists up to `min(limit, MAX_PENDING_ASKS)` pending approvals (`outcome IS NULL`),
    /// ordered oldest first by `(created_at_ms ASC, approval_id ASC)`.
    pub fn list_pending_approvals(&self, limit: usize) -> Result<Vec<ApprovalRecord>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let bounded = clamp_limit(limit.min(MAX_PENDING_ASKS));
        let mut stmt = self.conn.prepare_cached(
            "SELECT approval_id, pane_id, agent_kind, hook_event, summary, redacted_command,
                    payload_sha256, risk_level, reason, outcome, resolution_reason,
                    created_at_ms, deadline_ms, resolved_at_ms
             FROM approvals
             WHERE outcome IS NULL
             ORDER BY created_at_ms ASC, approval_id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![bounded], decode_raw_approval)?;
        let mut approvals = Vec::new();
        for row in rows {
            approvals.push(row?.into_approval()?);
        }
        Ok(approvals)
    }

    /// Inserts a redacted timeline event with idempotent `event_id` deduplication and automatic
    /// bounded retention.
    ///
    /// Returns `Ok(true)` when a new event row was inserted, or `Ok(false)` if an event with the
    /// same `event_id` was already persisted. Oldest rows beyond the configured timeline retention
    /// cap are pruned atomically in the same transaction.
    pub fn insert_timeline_event(
        &self,
        record: &NewTimelineEventRecord,
    ) -> Result<bool, StoreError> {
        let pane_id = record
            .pane_id
            .map(|id| u64_to_i64(id, "timeline pane_id exceeds SQLite integer range"))
            .transpose()?;
        let timestamp_ms = u64_to_i64(
            record.timestamp_ms,
            "timeline timestamp_ms exceeds SQLite integer range",
        )?;

        let event_id = redact_text(&self.redactor, &record.event_id, MAX_TAG_BYTES, true);
        require_non_empty(&event_id, "timeline event_id must not be empty")?;
        let kind = redact_text(&self.redactor, &record.kind, MAX_TAG_BYTES, true);
        require_non_empty(&kind, "timeline kind must not be empty")?;
        let title = redact_text(&self.redactor, &record.title, MAX_TITLE_BYTES, true);
        let body = redact_text(&self.redactor, &record.body, MAX_TEXT_BYTES, false);
        let diff_path = record
            .diff_path
            .as_deref()
            .map(|path| redact_text(&self.redactor, path, MAX_DIFF_PATH_BYTES, true));

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let inserted = {
            let mut stmt = tx.prepare_cached(
                "INSERT OR IGNORE INTO timeline_events (
                     event_id, pane_id, actor, kind, title, body,
                     diff_origin, diff_path, diff_additions, diff_deletions, timestamp_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            stmt.execute(params![
                event_id,
                pane_id,
                record.actor.as_str(),
                kind,
                title,
                body,
                record.diff_origin.map(TimelineDiffOrigin::as_str),
                diff_path,
                i64::from(record.diff_additions),
                i64::from(record.diff_deletions),
                timestamp_ms,
            ])? > 0
        };
        if inserted {
            let mut prune_stmt = tx.prepare_cached(
                "DELETE FROM timeline_events
                 WHERE seq IN (
                     SELECT seq FROM timeline_events
                     ORDER BY timestamp_ms DESC, seq DESC
                     LIMIT -1 OFFSET ?1
                 )",
            )?;
            prune_stmt.execute(params![clamp_limit(self.max_stored_timeline_events)])?;
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Lists up to `min(limit, MAX_TIMELINE_EVENTS)` most recent timeline events (optionally
    /// filtered to a single `pane_id`), returned in chronological order (`timestamp_ms ASC, seq ASC`).
    pub fn list_timeline_events(
        &self,
        pane_id: Option<u64>,
        limit: usize,
    ) -> Result<Vec<TimelineEventRecord>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let bounded = clamp_limit(limit.min(MAX_TIMELINE_EVENTS));
        let mut events = Vec::new();
        match pane_id {
            Some(pid) => {
                let pid_i64 = u64_to_i64(pid, "timeline pane_id exceeds SQLite integer range")?;
                let mut stmt = self.conn.prepare_cached(
                    "SELECT seq, event_id, pane_id, actor, kind, title, body,
                            diff_origin, diff_path, diff_additions, diff_deletions, timestamp_ms
                     FROM timeline_events
                     WHERE pane_id = ?1
                     ORDER BY timestamp_ms DESC, seq DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![pid_i64, bounded], decode_raw_timeline_event)?;
                for row in rows {
                    events.push(row?.into_timeline_event()?);
                }
            }
            None => {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT seq, event_id, pane_id, actor, kind, title, body,
                            diff_origin, diff_path, diff_additions, diff_deletions, timestamp_ms
                     FROM timeline_events
                     ORDER BY timestamp_ms DESC, seq DESC
                     LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![bounded], decode_raw_timeline_event)?;
                for row in rows {
                    events.push(row?.into_timeline_event()?);
                }
            }
        }
        events.reverse();
        Ok(events)
    }

    /// Retains at most `max_rows` newest timeline events overall, deleting older rows.
    pub fn prune_timeline_events(&self, max_rows: usize) -> Result<usize, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "DELETE FROM timeline_events
             WHERE seq IN (
                 SELECT seq FROM timeline_events
                 ORDER BY timestamp_ms DESC, seq DESC
                 LIMIT -1 OFFSET ?1
             )",
        )?;
        let deleted = stmt.execute(params![clamp_limit(max_rows)])?;
        Ok(deleted)
    }

    /// Persists a redacted hook execution event and enforces automatic bounded retention.
    ///
    /// Oldest rows beyond the configured hook-event retention cap are pruned atomically in the
    /// same transaction.
    pub fn record_hook_event(&self, record: &NewHookEventRecord) -> Result<(), StoreError> {
        let pane_id = record
            .pane_id
            .map(|id| u64_to_i64(id, "hook event pane_id exceeds SQLite integer range"))
            .transpose()?;
        let duration_ms = record
            .duration_ms
            .map(|ms| u64_to_i64(ms, "hook event duration_ms exceeds SQLite integer range"))
            .transpose()?;
        let timestamp_ms = u64_to_i64(
            record.timestamp_ms,
            "hook event timestamp_ms exceeds SQLite integer range",
        )?;

        let agent_kind = redact_text(&self.redactor, &record.agent_kind, MAX_TAG_BYTES, true);
        require_non_empty(&agent_kind, "hook event agent_kind must not be empty")?;
        let hook_name = redact_text(&self.redactor, &record.hook_name, MAX_TAG_BYTES, true);
        require_non_empty(&hook_name, "hook event hook_name must not be empty")?;
        let detail = redact_text(&self.redactor, &record.detail, MAX_TEXT_BYTES, false);
        let outcome = record
            .outcome
            .as_deref()
            .map(|text| redact_text(&self.redactor, text, MAX_TAG_BYTES, true));

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO hook_events (
                     pane_id, agent_kind, hook_name, detail,
                     exit_code, duration_ms, outcome, timestamp_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            stmt.execute(params![
                pane_id,
                agent_kind,
                hook_name,
                detail,
                record.exit_code,
                duration_ms,
                outcome,
                timestamp_ms,
            ])?;
        }
        {
            let mut prune_stmt = tx.prepare_cached(
                "DELETE FROM hook_events
                 WHERE seq IN (
                     SELECT seq FROM hook_events
                     ORDER BY timestamp_ms DESC, seq DESC
                     LIMIT -1 OFFSET ?1
                 )",
            )?;
            prune_stmt.execute(params![clamp_limit(self.max_stored_hook_events)])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists up to `min(limit, MAX_HOOK_EVENTS)` most recent hook execution events, newest first.
    pub fn list_hook_events(&self, limit: usize) -> Result<Vec<HookEventRecord>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let bounded = clamp_limit(limit.min(MAX_HOOK_EVENTS));
        let mut stmt = self.conn.prepare_cached(
            "SELECT seq, pane_id, agent_kind, hook_name, detail,
                    exit_code, duration_ms, outcome, timestamp_ms
             FROM hook_events
             ORDER BY timestamp_ms DESC, seq DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![bounded], decode_raw_hook_event)?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?.into_hook_event()?);
        }
        Ok(events)
    }

    /// Retains at most `max_rows` newest hook events overall, deleting older rows.
    pub fn prune_hook_events(&self, max_rows: usize) -> Result<usize, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "DELETE FROM hook_events
             WHERE seq IN (
                 SELECT seq FROM hook_events
                 ORDER BY timestamp_ms DESC, seq DESC
                 LIMIT -1 OFFSET ?1
             )",
        )?;
        let deleted = stmt.execute(params![clamp_limit(max_rows)])?;
        Ok(deleted)
    }
}

/// Returns `true` for Unicode Bidi overrides/isolates/marks, invisible format characters,
/// tag characters, and Unicode line/paragraph separators that could split or spoof tokens.
const fn is_unsafe_unicode_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

fn is_disallowed_control_or_format(ch: char) -> bool {
    ch.is_control() || is_unsafe_unicode_format_char(ch)
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let end = input.floor_char_boundary(max_bytes);
    input.get(..end).unwrap_or_default()
}

fn push_clean_slice(out: &mut String, slice: &str, single_line: bool) {
    if single_line {
        for ch in slice.chars() {
            if matches!(ch, '\n' | '\r' | '\t') {
                out.push(' ');
            } else if !is_disallowed_control_or_format(ch) {
                out.push(ch);
            }
        }
    } else {
        out.push_str(slice);
    }
}

/// Strips unsafe Bidi/zero-width/control characters, redacts secrets over BOTH raw
/// (`pre_cleaned`, preserving `\n`/`\r`/`\t`) and control-collapsed forms (swallowing secrets
/// split by `\n`/`\r`/`\t` or glued back-to-back), and truncates cleanly on a UTF-8 char
/// boundary to at most `max_bytes` AFTER redaction.
fn redact_text(redactor: &Redactor, raw: &str, max_bytes: usize, single_line: bool) -> String {
    let pre_cleaned: String = raw
        .chars()
        .filter(|&ch| {
            !is_unsafe_unicode_format_char(ch)
                && (!ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
        })
        .collect();

    let mut collapsed = String::with_capacity(pre_cleaned.len());
    let mut collapsed_to_pre_start: Vec<usize> = Vec::with_capacity(pre_cleaned.len());
    let mut collapsed_to_pre_end: Vec<usize> = Vec::with_capacity(pre_cleaned.len());
    for (pre_start, ch) in pre_cleaned.char_indices() {
        if is_disallowed_control_or_format(ch) {
            continue;
        }
        let ch_len = ch.len_utf8();
        let pre_end = pre_start + ch_len;
        collapsed.push(ch);
        for _ in 0..ch_len {
            collapsed_to_pre_start.push(pre_start);
            collapsed_to_pre_end.push(pre_end);
        }
    }

    let report_pre = redactor.redact_with_report(&pre_cleaned);
    let report_collapsed = redactor.redact_collapsed_with_report(&collapsed);

    let max_pre = pre_cleaned.len();
    let mut intervals: Vec<(usize, usize, String)> =
        Vec::with_capacity(report_pre.findings.len() + report_collapsed.findings.len());
    for finding in report_pre.findings {
        let start = finding.byte_range.start.min(max_pre);
        let end = finding.byte_range.end.min(max_pre);
        if start < end {
            intervals.push((start, end, finding.kind));
        }
    }
    for finding in report_collapsed.findings {
        let Some(last_byte) = finding.byte_range.end.checked_sub(1) else {
            continue;
        };
        let Some(&pre_start) = collapsed_to_pre_start.get(finding.byte_range.start) else {
            continue;
        };
        let Some(&pre_end) = collapsed_to_pre_end.get(last_byte) else {
            continue;
        };
        let start = pre_start.min(max_pre);
        let end = pre_end.min(max_pre);
        if start < end {
            intervals.push((start, end, finding.kind));
        }
    }

    if intervals.is_empty() {
        let normalized = if single_line {
            let mut out = String::with_capacity(pre_cleaned.len());
            push_clean_slice(&mut out, &pre_cleaned, true);
            out
        } else {
            pre_cleaned
        };
        return truncate_utf8(&normalized, max_bytes).to_owned();
    }

    intervals.sort_by_key(|entry| (entry.0, Reverse(entry.1)));
    let mut merged: Vec<(usize, usize, String)> = Vec::with_capacity(intervals.len());
    for (start, end, kind) in intervals {
        if let Some(last) = merged.last_mut()
            && start < last.1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end, kind));
        }
    }

    let mut redacted = String::with_capacity(pre_cleaned.len());
    let mut cursor = 0usize;
    for (start, end, kind) in merged {
        if start < cursor || end > pre_cleaned.len() || start >= end {
            continue;
        }
        if let Some(prefix) = pre_cleaned.get(cursor..start) {
            push_clean_slice(&mut redacted, prefix, single_line);
        }
        if let Some(secret_slice) = pre_cleaned.get(start..end) {
            let hash_prefix = sha256_prefix4(secret_slice.as_bytes());
            redacted.push_str("[REDACTED:");
            redacted.push_str(&kind);
            redacted.push(':');
            redacted.push_str(&hash_prefix);
            redacted.push(']');
        }
        cursor = end;
    }
    if let Some(tail) = pre_cleaned.get(cursor..) {
        push_clean_slice(&mut redacted, tail, single_line);
    }

    truncate_utf8(&redacted, max_bytes).to_owned()
}

fn u64_to_i64(value: u64, message: &'static str) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| StoreError::InvalidArgument(message))
}

fn i64_to_u64(value: i64, table: &'static str, column: &'static str) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::InvalidRowData {
        table,
        column,
        detail: format!("negative integer `{value}` cannot represent unsigned value"),
    })
}

fn i64_to_u32(value: i64, table: &'static str, column: &'static str) -> Result<u32, StoreError> {
    u32::try_from(value).map_err(|_| StoreError::InvalidRowData {
        table,
        column,
        detail: format!("integer `{value}` out of range for u32"),
    })
}

struct RawApproval {
    approval_id: i64,
    pane_id: Option<i64>,
    agent_kind: String,
    hook_event: String,
    summary: String,
    redacted_command: String,
    payload_sha256: Vec<u8>,
    risk_level: String,
    reason: String,
    outcome: Option<String>,
    resolution_reason: Option<String>,
    created_at_ms: i64,
    deadline_ms: i64,
    resolved_at_ms: Option<i64>,
}

impl RawApproval {
    fn into_approval(self) -> Result<ApprovalRecord, StoreError> {
        let payload_sha256: [u8; 32] =
            self.payload_sha256
                .try_into()
                .map_err(|raw: Vec<u8>| StoreError::InvalidRowData {
                    table: "approvals",
                    column: "payload_sha256",
                    detail: format!("expected 32-byte SHA-256 digest, found {} bytes", raw.len()),
                })?;
        Ok(ApprovalRecord {
            approval_id: i64_to_u64(self.approval_id, "approvals", "approval_id")?,
            pane_id: self
                .pane_id
                .map(|id| i64_to_u64(id, "approvals", "pane_id"))
                .transpose()?,
            agent_kind: self.agent_kind,
            hook_event: self.hook_event,
            summary: self.summary,
            redacted_command: self.redacted_command,
            payload_sha256,
            risk_level: ApprovalRiskLevel::from_db_str(&self.risk_level)?,
            reason: self.reason,
            outcome: self
                .outcome
                .as_deref()
                .map(ApprovalOutcome::from_db_str)
                .transpose()?,
            resolution_reason: self.resolution_reason,
            created_at_ms: i64_to_u64(self.created_at_ms, "approvals", "created_at_ms")?,
            deadline_ms: i64_to_u64(self.deadline_ms, "approvals", "deadline_ms")?,
            resolved_at_ms: self
                .resolved_at_ms
                .map(|ts| i64_to_u64(ts, "approvals", "resolved_at_ms"))
                .transpose()?,
        })
    }
}

fn decode_raw_approval(row: &Row<'_>) -> rusqlite::Result<RawApproval> {
    Ok(RawApproval {
        approval_id: row.get(0)?,
        pane_id: row.get(1)?,
        agent_kind: row.get(2)?,
        hook_event: row.get(3)?,
        summary: row.get(4)?,
        redacted_command: row.get(5)?,
        payload_sha256: row.get(6)?,
        risk_level: row.get(7)?,
        reason: row.get(8)?,
        outcome: row.get(9)?,
        resolution_reason: row.get(10)?,
        created_at_ms: row.get(11)?,
        deadline_ms: row.get(12)?,
        resolved_at_ms: row.get(13)?,
    })
}

struct RawTimelineEvent {
    seq: i64,
    event_id: String,
    pane_id: Option<i64>,
    actor: String,
    kind: String,
    title: String,
    body: String,
    diff_origin: Option<String>,
    diff_path: Option<String>,
    diff_additions: i64,
    diff_deletions: i64,
    timestamp_ms: i64,
}

impl RawTimelineEvent {
    fn into_timeline_event(self) -> Result<TimelineEventRecord, StoreError> {
        Ok(TimelineEventRecord {
            seq: self.seq,
            event_id: self.event_id,
            pane_id: self
                .pane_id
                .map(|id| i64_to_u64(id, "timeline_events", "pane_id"))
                .transpose()?,
            actor: TimelineActor::from_db_str(&self.actor)?,
            kind: self.kind,
            title: self.title,
            body: self.body,
            diff_origin: self
                .diff_origin
                .as_deref()
                .map(TimelineDiffOrigin::from_db_str)
                .transpose()?,
            diff_path: self.diff_path,
            diff_additions: i64_to_u32(self.diff_additions, "timeline_events", "diff_additions")?,
            diff_deletions: i64_to_u32(self.diff_deletions, "timeline_events", "diff_deletions")?,
            timestamp_ms: i64_to_u64(self.timestamp_ms, "timeline_events", "timestamp_ms")?,
        })
    }
}

fn decode_raw_timeline_event(row: &Row<'_>) -> rusqlite::Result<RawTimelineEvent> {
    Ok(RawTimelineEvent {
        seq: row.get(0)?,
        event_id: row.get(1)?,
        pane_id: row.get(2)?,
        actor: row.get(3)?,
        kind: row.get(4)?,
        title: row.get(5)?,
        body: row.get(6)?,
        diff_origin: row.get(7)?,
        diff_path: row.get(8)?,
        diff_additions: row.get(9)?,
        diff_deletions: row.get(10)?,
        timestamp_ms: row.get(11)?,
    })
}

struct RawHookEvent {
    seq: i64,
    pane_id: Option<i64>,
    agent_kind: String,
    hook_name: String,
    detail: String,
    exit_code: Option<i32>,
    duration_ms: Option<i64>,
    outcome: Option<String>,
    timestamp_ms: i64,
}

impl RawHookEvent {
    fn into_hook_event(self) -> Result<HookEventRecord, StoreError> {
        Ok(HookEventRecord {
            seq: self.seq,
            pane_id: self
                .pane_id
                .map(|id| i64_to_u64(id, "hook_events", "pane_id"))
                .transpose()?,
            agent_kind: self.agent_kind,
            hook_name: self.hook_name,
            detail: self.detail,
            exit_code: self.exit_code,
            duration_ms: self
                .duration_ms
                .map(|ms| i64_to_u64(ms, "hook_events", "duration_ms"))
                .transpose()?,
            outcome: self.outcome,
            timestamp_ms: i64_to_u64(self.timestamp_ms, "hook_events", "timestamp_ms")?,
        })
    }
}

fn decode_raw_hook_event(row: &Row<'_>) -> rusqlite::Result<RawHookEvent> {
    Ok(RawHookEvent {
        seq: row.get(0)?,
        pane_id: row.get(1)?,
        agent_kind: row.get(2)?,
        hook_name: row.get(3)?,
        detail: row.get(4)?,
        exit_code: row.get(5)?,
        duration_ms: row.get(6)?,
        outcome: row.get(7)?,
        timestamp_ms: row.get(8)?,
    })
}
