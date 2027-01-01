//! Schema step 3: rewrites the text that earlier versions stored from agents and shells, then
//! removes every copy of it from the database files.
//!
//! The step rewrites rows, compacts the file and truncates the write-ahead log. `VACUUM` cannot
//! run inside a transaction, so the steps are separate and `user_version` moves to 3 only after
//! the last one. A run that stops anywhere leaves the version at 2 and the next one repeats all
//! of it; a rewritten row rewrites to itself. That holds when only the checkpoint failed too: an
//! older version still opens a version 2 database and can write text between two starts.
//!
//! A later migration must not move a database past version 2 while this step is still pending.

use std::time::Duration;

use rusqlite::{Connection, Row, Transaction, TransactionBehavior, params};

use crate::{
    AgentTag, ApprovalOutcome, CURRENT_SCHEMA_VERSION, HookPoint, HookSource, NOT_KEPT, Store,
    TimelineBody, TimelineLabel, ToolName, migrations,
};

/// The one reason this program itself stores on an approval.
pub(crate) const SUPERSEDED_ON_RESTART: &str = "superseded on daemon restart";

/// How long each clearing step waits for another program's lock. The app kills a daemon it
/// started that is not listening after about a second.
const BUSY_TIMEOUT: Duration = Duration::from_millis(200);

/// Why old text is not known to be gone yet. It carries no stored content.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("clearing stored text stopped at {step} (SQLite result code {code:?})")]
pub struct ClearTextError {
    pub step: &'static str,
    pub code: Option<i32>,
}

impl ClearTextError {
    fn at(step: &'static str, err: &rusqlite::Error) -> Self {
        Self {
            step,
            code: err
                .sqlite_error()
                .map(|failure| failure.extended_code.get()),
        }
    }

    fn is_disk_full(self) -> bool {
        self.code
            .is_some_and(|code| code & 0xff == rusqlite::ffi::SQLITE_FULL)
    }
}

impl Store {
    /// Removes the text that earlier versions stored, once per database.
    ///
    /// Ids, times, kinds, statuses, levels and exit codes stay. Text columns get what a new row
    /// gets: [`NOT_KEPT`], a closed value or null. Approval digests become zeros: only a pending
    /// approval's digest is ever compared, and a start supersedes those without reading it. The
    /// database must not be in use by another writer. On failure the store stays usable and the next call starts over.
    pub fn clear_stored_text(&self) -> Result<(), ClearTextError> {
        let version = migrations::read_user_version(&self.conn).map_err(|_| ClearTextError {
            step: "reading the version",
            code: None,
        })?;
        if version >= CURRENT_SCHEMA_VERSION {
            return Ok(());
        }
        self.conn
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(|err| ClearTextError::at("setup", &err))?;
        let result = clear(&self.conn);
        if result.is_err_and(|err| err.is_disk_full()) {
            // Gives back the space the attempt took in the log, so the daemon can keep writing.
            let _ = truncate_wal(&self.conn);
        }
        let restored = self
            .conn
            .busy_timeout(migrations::BUSY_TIMEOUT)
            .map_err(|err| ClearTextError::at("restoring the busy timeout", &err));
        result.and(restored)
    }
}

fn clear(conn: &Connection) -> Result<(), ClearTextError> {
    // Keeps the copy `VACUUM` builds, and statement journals, out of temporary files.
    conn.pragma_update(None, "temp_store", "MEMORY")
        .map_err(|err| ClearTextError::at("setup", &err))?;
    rewrite_rows(conn).map_err(|err| ClearTextError::at("rewriting rows", &err))?;
    conn.execute_batch("VACUUM")
        .map_err(|err| ClearTextError::at("compacting", &err))?;
    truncate_wal(conn)?;
    // A limit of this mark: a daemon from before the database lock, on another socket, that
    // already has the file open can still write text afterwards. Ruling that out means taking
    // exclusive locking on a live write-ahead log database, which is not done here.
    conn.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)
        .map_err(|err| ClearTextError::at("marking done", &err))
}

/// Copies the write-ahead log into the database and empties it.
fn truncate_wal(conn: &Connection) -> Result<(), ClearTextError> {
    const STEP: &str = "truncating the log";
    let busy: i64 = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(|err| ClearTextError::at(STEP, &err))?;
    if busy != 0 {
        // Another connection still reads the log. SQLite reports this as a row, not an error.
        return Err(ClearTextError {
            step: STEP,
            code: Some(rusqlite::ffi::SQLITE_BUSY),
        });
    }
    Ok(())
}

fn rewrite_rows(conn: &Connection) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    for sql in [
        "UPDATE panes SET title = ?1, cwd = ?1, shell = ?1",
        "UPDATE command_blocks SET command_redacted = ?1, cwd = ?1",
        "UPDATE notifications SET title_redacted = ?1, body_redacted = ?1",
    ] {
        tx.execute(sql, params![NOT_KEPT])?;
    }
    rewrite_approvals(&tx)?;
    rewrite_timeline(&tx)?;
    rewrite_hook_events(&tx)?;
    tx.commit()
}

/// Reads every row into closed values before writing any of them back.
fn read_all<T>(
    conn: &Connection,
    sql: &str,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    conn.prepare(sql)?.query_map([], read)?.collect()
}

/// A value that is not readable text counts as unknown, which gets what a new row gets. Failing
/// on it would keep the text of every other row.
fn text<'row>(row: &'row Row<'_>, index: usize) -> rusqlite::Result<&'row str> {
    Ok(row.get_ref(index)?.as_str().unwrap_or_default())
}

fn rewrite_approvals(conn: &Connection) -> rusqlite::Result<()> {
    let rows = read_all(
        conn,
        "SELECT approval_id, agent_kind, hook_event, summary FROM approvals",
        |row| {
            let agent = AgentTag::parse(text(row, 1)?);
            let point = HookPoint::parse(text(row, 2)?);
            let tool = ToolName::from_summary(text(row, 3)?);
            Ok((row.get::<_, i64>(0)?, agent, point, tool))
        },
    )?;
    let mut update = conn.prepare(
        "UPDATE approvals
         SET agent_kind = ?2, hook_event = ?3, summary = ?4, redacted_command = ?5, reason = ?5,
             resolution_reason = CASE WHEN resolution_reason = ?6 THEN resolution_reason END,
             payload_sha256 = zeroblob(length(payload_sha256))
         WHERE approval_id = ?1",
    )?;
    for (approval_id, agent, point, tool) in rows {
        update.execute(params![
            approval_id,
            agent.as_str(),
            point.as_str(),
            tool.kept_summary(),
            NOT_KEPT,
            SUPERSEDED_ON_RESTART,
        ])?;
    }
    Ok(())
}

fn rewrite_timeline(conn: &Connection) -> rusqlite::Result<()> {
    let rows = read_all(
        conn,
        "SELECT seq, event_id, kind, title, body FROM timeline_events",
        |row| {
            let title = text(row, 3)?;
            let label = if text(row, 2)? == "hook" {
                TimelineLabel::Hook(HookSource::parse(title))
            } else {
                TimelineLabel::Tool(ToolName::from_summary(title))
            };
            let body = kept_body(text(row, 1)?, text(row, 4)?);
            Ok((row.get::<_, i64>(0)?, label, body))
        },
    )?;
    let mut update = conn.prepare(
        "UPDATE timeline_events SET title = ?2, body = ?3, diff_path = NULL WHERE seq = ?1",
    )?;
    for (seq, label, body) in rows {
        update.execute(params![seq, label.to_string(), body.to_string()])?;
    }
    Ok(())
}

/// A resolution event's body starts with how it ended, which a new row keeps.
fn kept_body(event_id: &str, body: &str) -> TimelineBody {
    if !event_id.starts_with("approval-res-") {
        return TimelineBody::NotKept;
    }
    match body.split_once(':').map_or(body, |(label, _)| label) {
        "not_delivered" => TimelineBody::NotDelivered,
        label => ApprovalOutcome::from_db_str(label)
            .map_or(TimelineBody::NotKept, TimelineBody::Resolved),
    }
}

fn rewrite_hook_events(conn: &Connection) -> rusqlite::Result<()> {
    let rows = read_all(
        conn,
        "SELECT seq, hook_name, detail, outcome FROM hook_events",
        |row| {
            let source = HookSource::parse(text(row, 1)?);
            let detail = text(row, 2)?;
            let outcome = ApprovalOutcome::from_db_str(text(row, 3)?).ok();
            // An approval event always names a tool, an external one only a known tool call.
            let tool = match outcome {
                Some(_) => Some(ToolName::from_summary(detail)),
                None if source.is_tool_hook() => ToolName::known_in_summary(detail),
                None => None,
            };
            Ok((row.get::<_, i64>(0)?, source, tool, outcome))
        },
    )?;
    let mut update = conn.prepare(
        "UPDATE hook_events
         SET agent_kind = ?2, hook_name = ?3, detail = ?4, outcome = ?5
         WHERE seq = ?1",
    )?;
    for (seq, source, tool, outcome) in rows {
        update.execute(params![
            seq,
            source.agent_kind(),
            source.to_string(),
            tool.map_or_else(|| NOT_KEPT.to_owned(), ToolName::kept_summary),
            outcome.map(ApprovalOutcome::as_str),
        ])?;
    }
    Ok(())
}
