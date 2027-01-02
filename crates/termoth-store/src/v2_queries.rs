use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use crate::queries::clamp_limit;
use crate::{
    AgentTag, ApprovalOutcome, ApprovalRecord, ApprovalRiskLevel, Decider, HookEventRecord,
    HookPoint, HookSource, NOT_KEPT, NewApprovalRecord, NewHookEventRecord, NewTimelineEventRecord,
    Store, StoreError, TimelineActor, TimelineDiffOrigin, TimelineEventRecord, ToolName,
};

/// Maximum number of pending approval records returned in a single [`Store::list_pending_approvals`] call.
pub const MAX_PENDING_ASKS: usize = 256;

/// Maximum number of timeline events returned in a single [`Store::list_timeline_events`] call.
pub const MAX_TIMELINE_EVENTS: usize = 1_000;

/// Maximum number of hook events returned in a single [`Store::list_hook_events`] call.
pub const MAX_HOOK_EVENTS: usize = 5_000;

/// Default maximum number of rows retained in `timeline_events` before oldest rows are pruned.
pub const MAX_STORED_TIMELINE_EVENTS: usize = 10_000;

/// Default maximum number of rows retained in `hook_events` per class before the first inserted
/// are pruned. Approval events (`outcome IS NOT NULL`) and external events each get this quota.
pub const MAX_STORED_HOOK_EVENTS: usize = 5_000;

/// Default maximum number of resolved rows retained in `approvals` before oldest resolved rows are pruned.
pub const MAX_STORED_RESOLVED_APPROVALS: usize = 5_000;

const PRUNE_RESOLVED_APPROVALS_SQL: &str = "DELETE FROM approvals
 WHERE outcome IS NOT NULL
   AND approval_id IN (
       SELECT approval_id FROM approvals
       WHERE outcome IS NOT NULL
       ORDER BY COALESCE(resolved_at_ms, created_at_ms) DESC,
                created_at_ms DESC,
                approval_id DESC
       LIMIT -1 OFFSET ?1
   )";

/// Result of a committed (or refused) approval transition and of the hook event written with it.
#[derive(Debug)]
pub struct ApprovalCommit {
    /// Approval rows moved out of `pending` by this call.
    pub resolved: usize,
    /// Why a hook event was not written. The transitions counted in `resolved` are committed
    /// either way.
    pub event_error: Option<StoreError>,
    /// `seq` of the hook event written by a single resolution.
    pub event_seq: Option<i64>,
}

/// Which hook events to list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HookEventQuery {
    pub limit: usize,
    pub approvals_only: bool,
    /// Only events inserted after this `seq`.
    pub after_seq: Option<i64>,
}

/// Hook events matching a [`HookEventQuery`].
#[derive(Debug)]
pub struct HookEventPage {
    pub events: Vec<HookEventRecord>,
    /// More events match than the limit let through.
    pub more: bool,
    /// The row at `after_seq` is no longer kept, so `events` ignores it.
    pub after_lost: bool,
}

struct CasUpdate<'a> {
    approval_id: i64,
    expected_payload_sha256: &'a [u8; 32],
    outcome: ApprovalOutcome,
    resolved_at_ms: i64,
    waited_ms: Option<u64>,
}

const PRUNE_HOOK_EVENTS_SQL: &str = "DELETE FROM hook_events
 WHERE seq IN (
     SELECT seq FROM hook_events
     WHERE (outcome IS NOT NULL) = ?1
     ORDER BY seq DESC
     LIMIT -1 OFFSET ?2
   )";

impl Store {
    /// Persists a new pending compare-and-swap approval record.
    ///
    /// The summary keeps only the tool name; command and reason are [`NOT_KEPT`]. `approval_id`
    /// must strictly increase beyond the persisted `approval_watermark` so duplicate or
    /// previously evicted approval IDs cannot be replayed, and `deadline_ms` must be
    /// `>= created_at_ms`.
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
        if deadline_ms < created_at_ms {
            return Err(StoreError::InvalidArgument(
                "approval deadline_ms must not precede created_at_ms",
            ));
        }

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let max_seen_id: i64 = {
            let mut watermark_stmt =
                tx.prepare_cached("SELECT max_seen_id FROM approval_watermark WHERE id = 1")?;
            watermark_stmt
                .query_row([], |row| row.get(0))
                .optional()?
                .ok_or_else(|| StoreError::InvalidRowData {
                    table: "approval_watermark",
                    column: "max_seen_id",
                    detail: "missing approval watermark row".to_owned(),
                })?
        };
        if max_seen_id < 0 {
            return Err(StoreError::InvalidRowData {
                table: "approval_watermark",
                column: "max_seen_id",
                detail: "negative approval watermark value".to_owned(),
            });
        }
        if approval_id <= max_seen_id {
            return Err(StoreError::InvalidArgument(
                "approval_id must strictly exceed previously seen approval IDs",
            ));
        }
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO approvals (
                     approval_id, pane_id, agent_kind, hook_event, summary, redacted_command,
                     payload_sha256, risk_level, reason, outcome, resolution_reason,
                     created_at_ms, deadline_ms, resolved_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, ?10, ?11, NULL)",
            )?;
            stmt.execute(params![
                approval_id,
                pane_id,
                record.agent.as_str(),
                record.hook_point.as_str(),
                record.tool.kept_summary(),
                NOT_KEPT,
                record.payload_sha256.as_slice(),
                record.risk_level.as_str(),
                NOT_KEPT,
                created_at_ms,
                deadline_ms,
            ])?;
        }
        {
            let mut update_stmt =
                tx.prepare_cached("UPDATE approval_watermark SET max_seen_id = ?1 WHERE id = 1")?;
            let updated = update_stmt.execute(params![approval_id])?;
            if updated != 1 {
                return Err(StoreError::InvalidRowData {
                    table: "approval_watermark",
                    column: "max_seen_id",
                    detail: "failed to advance approval watermark row".to_owned(),
                });
            }
        }
        tx.commit()?;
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
        resolved_at_ms: u64,
    ) -> Result<bool, StoreError> {
        self.resolve_approval_cas_waited(
            approval_id,
            expected_payload_sha256,
            outcome,
            resolved_at_ms,
            None,
        )
        .map(|commit| commit.resolved == 1)
    }

    /// [`Store::resolve_approval_cas`] recording how long the requester waited.
    ///
    /// The event's `outcome` is the stored decision. It does not prove that the requester
    /// received it.
    /// The winning transition writes exactly one hook event in the same transaction. If that
    /// write fails, the transition is committed alone and the failure is returned in
    /// [`ApprovalCommit::event_error`].
    pub fn resolve_approval_cas_waited(
        &self,
        approval_id: u64,
        expected_payload_sha256: &[u8; 32],
        outcome: ApprovalOutcome,
        resolved_at_ms: u64,
        waited_ms: Option<u64>,
    ) -> Result<ApprovalCommit, StoreError> {
        let update = CasUpdate {
            approval_id: u64_to_i64(approval_id, "approval_id exceeds SQLite integer range")?,
            expected_payload_sha256,
            outcome,
            resolved_at_ms: u64_to_i64(
                resolved_at_ms,
                "approval resolved_at_ms exceeds SQLite integer range",
            )?,
            waited_ms,
        };
        match self.try_resolve(&update, true)? {
            Ok(commit) => Ok(commit),
            Err(event_error) => {
                let commit = self.try_resolve(&update, false)??;
                Ok(ApprovalCommit {
                    event_error: Some(event_error),
                    ..commit
                })
            }
        }
    }

    /// Runs one CAS transaction. The outer error means the transition failed. The inner one
    /// means the event write took the whole transaction with it (aborted or failed `COMMIT`),
    /// so the caller retries without the event.
    fn try_resolve(
        &self,
        update: &CasUpdate<'_>,
        with_event: bool,
    ) -> Result<Result<ApprovalCommit, StoreError>, StoreError> {
        let mut tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let resolved = {
            let mut stmt = tx.prepare_cached(
                "UPDATE approvals
                 SET outcome = ?1, resolved_at_ms = ?2
                 WHERE approval_id = ?3
                   AND outcome IS NULL
                   AND payload_sha256 = ?4",
            )?;
            stmt.execute(params![
                update.outcome.as_str(),
                update.resolved_at_ms,
                update.approval_id,
                update.expected_payload_sha256.as_slice(),
            ])?
        };
        let mut event_error = None;
        let mut event_seq = None;
        if resolved == 0 {
            return Ok(Ok(ApprovalCommit {
                resolved,
                event_error,
                event_seq,
            }));
        }
        if with_event {
            match self.write_approval_event(&mut tx, update.approval_id, update.waited_ms) {
                Ok(seq) => event_seq = Some(seq),
                Err(err) if tx.is_autocommit() => return Ok(Err(err)),
                Err(err) => event_error = Some(err),
            }
        }
        tx.prepare_cached(PRUNE_RESOLVED_APPROVALS_SQL)?
            .execute(params![clamp_limit(self.max_stored_resolved_approvals)])?;
        match tx.commit() {
            Ok(()) => Ok(Ok(ApprovalCommit {
                resolved,
                event_error,
                event_seq,
            })),
            Err(err) if with_event => Ok(Err(err.into())),
            Err(err) => Err(err.into()),
        }
    }

    /// Inserts and prunes the approval event inside a savepoint, so a failure undoes only the
    /// event and `tx` keeps its transition and write lock.
    fn write_approval_event(
        &self,
        tx: &mut Transaction<'_>,
        approval_id: i64,
        waited_ms: Option<u64>,
    ) -> Result<i64, StoreError> {
        let savepoint = tx.savepoint()?;
        let seq = self.insert_approval_hook_event(&savepoint, approval_id, waited_ms)?;
        savepoint.commit()?;
        Ok(seq)
    }

    /// Writes the hook event describing an approval that just reached its final state, built
    /// from the approval row. The row may predate the closed write types, so its text is
    /// reduced to closed values again.
    fn insert_approval_hook_event(
        &self,
        conn: &Connection,
        approval_id: i64,
        waited_ms: Option<u64>,
    ) -> Result<i64, StoreError> {
        let (pane_id, agent_kind, hook_event, summary, outcome, resolved_at_ms) = conn
            .prepare_cached(
                "SELECT pane_id, agent_kind, hook_event, summary, outcome, resolved_at_ms
                 FROM approvals
                 WHERE approval_id = ?1",
            )?
            .query_row(params![approval_id], |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })?;
        self.insert_hook_event(
            conn,
            &NewHookEventRecord {
                pane_id: pane_id
                    .map(|id| i64_to_u64(id, "approvals", "pane_id"))
                    .transpose()?,
                source: HookSource::Agent(
                    AgentTag::parse(&agent_kind),
                    HookPoint::parse(&hook_event),
                ),
                tool: Some(ToolName::from_summary(&summary)),
                exit_code: None,
                duration_ms: waited_ms,
                outcome: Some(ApprovalOutcome::from_db_str(&outcome)?),
                timestamp_ms: i64_to_u64(resolved_at_ms, "approvals", "resolved_at_ms")?,
            },
        )
    }

    /// Retains at most `max_retained` most recently resolved approval records, deleting older
    /// resolved rows (`outcome IS NOT NULL`) ordered by `resolved_at_ms` (falling back to
    /// `created_at_ms`). Unresolved pending approvals (`outcome IS NULL`) are never deleted.
    pub fn prune_resolved_approvals(&self, max_retained: usize) -> Result<usize, StoreError> {
        let mut stmt = self.conn.prepare_cached(PRUNE_RESOLVED_APPROVALS_SQL)?;
        let deleted = stmt.execute(params![clamp_limit(max_retained)])?;
        Ok(deleted)
    }

    /// Returns the highest approval ID ever observed by this store across both
    /// `approval_watermark.max_seen_id` and `approvals.approval_id`.
    ///
    /// Used on daemon startup to seed the in-memory approval broker monotonically even after
    /// all resolved rows have been pruned.
    pub fn max_seen_approval_id(&self) -> Result<u64, StoreError> {
        let watermark_i64: i64 = {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT max_seen_id FROM approval_watermark WHERE id = 1")?;
            stmt.query_row([], |row| row.get(0))
                .optional()?
                .unwrap_or(0)
        };
        let watermark = i64_to_u64(watermark_i64, "approval_watermark", "max_seen_id")?;

        let max_row_i64: i64 = {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT COALESCE(MAX(approval_id), 0) FROM approvals")?;
            stmt.query_row([], |row| row.get(0))?
        };
        let max_row = i64_to_u64(max_row_i64, "approvals", "approval_id")?;

        Ok(watermark.max(max_row))
    }

    /// Marks any orphaned pending approvals (`outcome IS NULL`) left behind by a prior daemon
    /// process as [`ApprovalOutcome::Superseded`], enforcing resolved retention in the same
    /// transaction.
    pub fn supersede_stale_pending_approvals(
        &self,
        resolved_at_ms: i64,
    ) -> Result<ApprovalCommit, StoreError> {
        if resolved_at_ms < 0 {
            return Err(StoreError::InvalidArgument(
                "approval resolved_at_ms must not be negative",
            ));
        }

        match self.try_supersede(resolved_at_ms, true)? {
            Ok(commit) => Ok(commit),
            Err(event_error) => {
                let commit = self.try_supersede(resolved_at_ms, false)??;
                Ok(ApprovalCommit {
                    event_error: Some(event_error),
                    ..commit
                })
            }
        }
    }

    /// Same error layering as [`Store::try_resolve`].
    fn try_supersede(
        &self,
        resolved_at_ms: i64,
        with_event: bool,
    ) -> Result<Result<ApprovalCommit, StoreError>, StoreError> {
        let mut tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let pending_ids = tx
            .prepare_cached("SELECT approval_id FROM approvals WHERE outcome IS NULL")?
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut event_error = None;
        if pending_ids.is_empty() {
            return Ok(Ok(ApprovalCommit {
                resolved: 0,
                event_error,
                event_seq: None,
            }));
        }
        let updated = tx
            .prepare_cached(
                "UPDATE approvals
                 SET outcome = ?1, resolution_reason = ?2, resolved_at_ms = ?3
                 WHERE outcome IS NULL",
            )?
            .execute(params![
                ApprovalOutcome::Superseded.as_str(),
                crate::clear_text::SUPERSEDED_ON_RESTART,
                resolved_at_ms,
            ])?;
        if with_event {
            // This process did not see these waits begin, so their length is unknown.
            for approval_id in pending_ids {
                if let Err(err) = self.write_approval_event(&mut tx, approval_id, None) {
                    if tx.is_autocommit() {
                        return Ok(Err(err));
                    }
                    event_error.get_or_insert(err);
                }
            }
        }
        tx.prepare_cached(PRUNE_RESOLVED_APPROVALS_SQL)?
            .execute(params![clamp_limit(self.max_stored_resolved_approvals)])?;
        match tx.commit() {
            Ok(()) => Ok(Ok(ApprovalCommit {
                resolved: updated,
                event_error,
                event_seq: None,
            })),
            Err(err) if with_event => Ok(Err(err.into())),
            Err(err) => Err(err.into()),
        }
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

    /// Inserts a timeline event with idempotent `event_id` deduplication and automatic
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

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let inserted = {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO timeline_events (
                     event_id, pane_id, actor, kind, title, body,
                     diff_origin, diff_path, diff_additions, diff_deletions, timestamp_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(event_id) DO NOTHING",
            )?;
            stmt.execute(params![
                record.event_id.to_string(),
                pane_id,
                record.actor.as_str(),
                record.kind.as_str(),
                record.title.to_string(),
                record.body.to_string(),
                record.diff_origin.map(TimelineDiffOrigin::as_str),
                None::<&str>,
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

    /// Persists a hook execution event, enforces automatic bounded retention and returns the new
    /// row's `seq`.
    ///
    /// Rows of the same class (approval or external) beyond the retention cap are pruned in
    /// insertion order, atomically in the same transaction. Timestamps never decide eviction.
    pub fn record_hook_event(&self, record: &NewHookEventRecord) -> Result<i64, StoreError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let seq = self.insert_hook_event(&tx, record)?;
        tx.commit()?;
        Ok(seq)
    }

    fn insert_hook_event(
        &self,
        conn: &Connection,
        record: &NewHookEventRecord,
    ) -> Result<i64, StoreError> {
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

        let detail = record
            .tool
            .map_or_else(|| NOT_KEPT.to_owned(), ToolName::kept_summary);

        {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO hook_events (
                     pane_id, agent_kind, hook_name, detail,
                     exit_code, duration_ms, outcome, timestamp_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            stmt.execute(params![
                pane_id,
                record.source.agent_kind(),
                record.source.to_string(),
                detail,
                record.exit_code,
                duration_ms,
                record.outcome.map(ApprovalOutcome::as_str),
                timestamp_ms,
            ])?;
        }
        let seq = conn.last_insert_rowid();
        conn.prepare_cached(PRUNE_HOOK_EVENTS_SQL)?
            .execute(params![
                record.outcome.is_some(),
                clamp_limit(self.max_stored_hook_events)
            ])?;
        Ok(seq)
    }

    /// Lists up to `min(limit, MAX_HOOK_EVENTS)` most recent hook execution events, newest first.
    pub fn list_hook_events(&self, limit: usize) -> Result<Vec<HookEventRecord>, StoreError> {
        let query = HookEventQuery {
            limit,
            ..HookEventQuery::default()
        };
        Ok(self.query_hook_events(query)?.events)
    }

    /// Keeps who decided the approval behind the hook event `seq`.
    pub fn record_decider(&self, seq: i64, decider: Decider) -> Result<(), StoreError> {
        let (name, pane) = decider.columns();
        let pane = pane
            .map(|id| u64_to_i64(id, "pane_id exceeds SQLite integer range"))
            .transpose()?;
        self.conn
            .prepare_cached(
                "INSERT OR REPLACE INTO approval_deciders (seq, decider, pane_id)
                 VALUES (?1, ?2, ?3)",
            )?
            .execute(params![seq, name, pane])?;
        Ok(())
    }

    /// Who decided the newest approval events, by hook event `seq`, newest first.
    pub fn list_deciders(&self, limit: usize) -> Result<Vec<(u64, Decider)>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT seq, decider, pane_id FROM approval_deciders ORDER BY seq DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![clamp_limit(limit.min(MAX_HOOK_EVENTS))], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })?;
        let mut deciders = Vec::new();
        for row in rows {
            let (seq, name, pane) = row?;
            let pane = pane.and_then(|id| u64::try_from(id).ok());
            if let (Ok(seq), Some(decider)) =
                (u64::try_from(seq), Decider::from_columns(&name, pane))
            {
                deciders.push((seq, decider));
            }
        }
        Ok(deciders)
    }

    /// Lists hook events, newest first: by time, or by insertion when `after_seq` is still kept.
    pub fn query_hook_events(&self, query: HookEventQuery) -> Result<HookEventPage, StoreError> {
        let limit = query.limit.min(MAX_HOOK_EVENTS);
        // One row past the limit tells whether any were left out.
        let fetch = clamp_limit(limit + 1);
        let after_seq = match query.after_seq {
            Some(seq) => self
                .conn
                .prepare_cached("SELECT seq FROM hook_events WHERE seq = ?1")?
                .query_row(params![seq], |row| row.get::<_, i64>(0))
                .optional()?,
            None => None,
        };
        let mut events = Vec::new();
        {
            let mut stmt = self.conn.prepare_cached(if after_seq.is_some() {
                "SELECT seq, pane_id, agent_kind, hook_name, detail,
                        exit_code, duration_ms, outcome, timestamp_ms
                 FROM hook_events
                 WHERE seq > ?3 AND (NOT ?2 OR outcome IS NOT NULL)
                 ORDER BY seq DESC
                 LIMIT ?1"
            } else {
                "SELECT seq, pane_id, agent_kind, hook_name, detail,
                        exit_code, duration_ms, outcome, timestamp_ms
                 FROM hook_events
                 WHERE ?3 IS NULL AND (NOT ?2 OR outcome IS NOT NULL)
                 ORDER BY timestamp_ms DESC, seq DESC
                 LIMIT ?1"
            })?;
            let rows = stmt.query_map(
                params![fetch, query.approvals_only, after_seq],
                decode_raw_hook_event,
            )?;
            for row in rows {
                events.push(row?.into_hook_event()?);
            }
        }
        let more = events.len() > limit;
        events.truncate(limit);
        Ok(HookEventPage {
            events,
            more,
            after_lost: query.after_seq.is_some() && after_seq.is_none(),
        })
    }

    /// Retains at most `max_rows` last inserted hook events per class (approval and external),
    /// deleting the rest.
    pub fn prune_hook_events(&self, max_rows: usize) -> Result<usize, StoreError> {
        let mut stmt = self.conn.prepare_cached(PRUNE_HOOK_EVENTS_SQL)?;
        let mut deleted = 0;
        for approval_events in [false, true] {
            deleted += stmt.execute(params![approval_events, clamp_limit(max_rows)])?;
        }
        Ok(deleted)
    }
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
