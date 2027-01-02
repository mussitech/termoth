use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use termoth_store::{
    ApprovalOutcome as StoreApprovalOutcome, Decider, HookEventQuery, HookEventRecord,
    NewApprovalRecord, NewCommandBlock, NewHookEventRecord, NewNotification, NewPane, NewProject,
    NewTimelineEventRecord, NewWorkspace, PaneStatus as StorePaneStatus, RowId, Store, StoreError,
    TimelineEventRecord, default_db_path,
};
use tokio::sync::{mpsc, oneshot};

use crate::control_plane::sanitize_ipc_error_message;
use crate::live_text::{LiveHookCache, LiveHookMeta, LiveHookText};
use crate::lock_file::LockFile;
use crate::{DaemonError, StoreConfig};

/// Canonical default project ID ensured in SQLite for daemon-managed panes.
pub(crate) const DEFAULT_PROJECT_ID: &str = "default";

/// Canonical default workspace ID ensured in SQLite for daemon-managed panes.
pub(crate) const DEFAULT_WORKSPACE_ID: &str = "default";

const STORE_QUEUE_CAPACITY: usize = 512;

/// Most pending approvals whose text is held for their hook event; twice what the broker admits.
const MAX_LIVE_PENDING: usize = 512;

/// An approval wait this process saw begin: its monotonic start and its live text.
struct PendingWait {
    started_at: Instant,
    text: LiveHookText,
}

/// State owned by the writer thread.
#[derive(Default)]
struct WorkerState {
    active_blocks: HashMap<u64, i64>,
    pending_waits: BTreeMap<u64, PendingWait>,
    live_hooks: LiveHookCache,
}

/// Stored hook events with what memory still holds about each.
pub(crate) struct StoredHookPage {
    pub(crate) rows: Vec<(HookEventRecord, Option<LiveHookMeta>)>,
    pub(crate) more: bool,
    pub(crate) after_lost: bool,
}

enum StoreOp {
    UpsertPane(NewPane),
    UpdatePaneStatus {
        pane_id: String,
        status: StorePaneStatus,
        exit_code: Option<i32>,
        updated_at_ms: i64,
        closed_at_ms: Option<i64>,
    },
    StartCommandBlock {
        pane_id: u64,
        started_at_ms: i64,
    },
    ForgetWait {
        approval_id: u64,
    },
    FinishCommandBlock {
        pane_id: u64,
        exit_code: Option<i32>,
        finished_at_ms: i64,
    },
    InsertNotification(NewNotification),
    RecordApproval {
        record: NewApprovalRecord,
        wait: PendingWait,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    ResolveApprovalCas {
        approval_id: u64,
        expected_payload_sha256: [u8; 32],
        outcome: StoreApprovalOutcome,
        resolved_at_ms: u64,
        decided_at: Instant,
        decider: Option<Decider>,
        reply: oneshot::Sender<Result<bool, StoreError>>,
    },
    ListDeciders {
        limit: usize,
        reply: oneshot::Sender<Result<Vec<(u64, Decider)>, StoreError>>,
    },
    InsertTimelineEvent {
        record: NewTimelineEventRecord,
        reply: oneshot::Sender<Result<bool, StoreError>>,
    },
    ListTimelineEvents {
        pane_id: Option<u64>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<TimelineEventRecord>, StoreError>>,
    },
    RecordHookEvent {
        record: NewHookEventRecord,
        text: LiveHookText,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    ListHookEvents {
        query: HookEventQuery,
        reply: oneshot::Sender<Result<StoredHookPage, StoreError>>,
    },
    Flush(oneshot::Sender<()>),
    Close(oneshot::Sender<()>),
}

/// A store together with the database lock that protects it. Fields drop in declaration order, so
/// SQLite is closed before the lock is released on every path, early failures included.
struct OwnedStore {
    store: Store,
    _lock: Option<LockFile>,
}

/// Asynchronous FIFO handle to the daemon's serialized [`Store`] writer worker.
///
/// All SQLite I/O runs off Tokio's async worker threads while preserving strict causal order
/// (`UpsertPane` always commits before `StartCommandBlock` / `InsertNotification` for that pane).
#[derive(Clone)]
pub struct StoreHandle {
    tx: mpsc::Sender<StoreOp>,
    initial_max_approval_id: u64,
}

impl fmt::Debug for StoreHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreHandle")
            .field("closed", &self.tx.is_closed())
            .field("initial_max_approval_id", &self.initial_max_approval_id)
            .finish()
    }
}

impl StoreHandle {
    /// Opens the configured [`Store`], initializes the default project/workspace rows if absent,
    /// supersedes orphaned pending approvals from prior crashed processes, and starts the
    /// dedicated background writer worker.
    ///
    /// A persistent database is locked before it is opened and stays locked until the worker
    /// stops, so a second daemon fails with [`DaemonError::DatabaseInUse`] without writing to it.
    pub fn open(config: &StoreConfig) -> Result<Self, DaemonError> {
        let path = match config {
            StoreConfig::Default => default_db_path()?,
            StoreConfig::Path(path) => path.clone(),
            StoreConfig::InMemory => return Self::from_store(Store::open_in_memory()?),
        };
        termoth_store::prepare_database_dir(&path)?;
        let lock = lock_database(&path)?;
        let owned = OwnedStore {
            store: Store::open(&path)?,
            _lock: Some(lock),
        };
        // Before any client can connect. A failure leaves the database usable.
        if let Err(err) = owned.store.clear_stored_text() {
            tracing::warn!(
                error = %err,
                "text stored by an older version is still on disk; retrying at the next start"
            );
        }
        Self::start(owned)
    }

    /// Wraps an already-opened [`Store`] inside a dedicated background writer worker. Takes no
    /// database lock; daemons use [`Self::open`].
    pub fn from_store(store: Store) -> Result<Self, DaemonError> {
        Self::start(OwnedStore { store, _lock: None })
    }

    fn start(owned: OwnedStore) -> Result<Self, DaemonError> {
        let store = &owned.store;
        ensure_default_hierarchy(store)?;
        let superseded = store.supersede_stale_pending_approvals(now_unix_ms())?;
        if let Some(err) = superseded.event_error {
            tracing::warn!(
                superseded_count = superseded.resolved,
                error = %sanitize_ipc_error_message(&DaemonError::Store(err)),
                "failed to record hook events for superseded approvals"
            );
        }
        if superseded.resolved > 0 {
            tracing::info!(
                superseded_count = superseded.resolved,
                "superseded orphaned pending approvals from prior daemon process on startup"
            );
        }
        let initial_max_approval_id = store.max_seen_approval_id()?;

        let (tx, mut rx) = mpsc::channel::<StoreOp>(STORE_QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("termoth-store-worker".to_owned())
            .spawn(move || {
                let mut state = WorkerState::default();
                let mut closed = None;
                while let Some(op) = rx.blocking_recv() {
                    if let StoreOp::Close(reply) = op {
                        closed = Some(reply);
                        break;
                    }
                    execute_store_op(&owned.store, &mut state, op);
                }
                // SQLite closes before another daemon may open the database.
                drop(owned);
                if let Some(reply) = closed {
                    let _ = reply.send(());
                }
            })
            .map_err(DaemonError::Io)?;

        Ok(Self {
            tx,
            initial_max_approval_id,
        })
    }

    /// Returns the persisted maximum approval ID watermark observed when this store opened.
    pub(crate) const fn initial_max_approval_id(&self) -> u64 {
        self.initial_max_approval_id
    }

    /// Enqueues a pane upsert.
    pub(crate) fn upsert_pane(&self, pane: NewPane) {
        if self.tx.try_send(StoreOp::UpsertPane(pane)).is_err() {
            tracing::warn!("store queue full or closed; dropping pane upsert");
        }
    }

    /// Enqueues a pane lifecycle status update.
    pub(crate) fn update_pane_status(
        &self,
        pane_id: String,
        status: StorePaneStatus,
        exit_code: Option<i32>,
        updated_at_ms: i64,
        closed_at_ms: Option<i64>,
    ) {
        let op = StoreOp::UpdatePaneStatus {
            pane_id,
            status,
            exit_code,
            updated_at_ms,
            closed_at_ms,
        };
        if self.tx.try_send(op).is_err() {
            tracing::warn!("store queue full or closed; dropping pane status update");
        }
    }

    /// Records the start of an OSC 133 command block; the command itself is never stored.
    pub(crate) fn start_command_block(&self, pane_id: u64, started_at_ms: i64) {
        let op = StoreOp::StartCommandBlock {
            pane_id,
            started_at_ms,
        };
        if self.tx.try_send(op).is_err() {
            tracing::warn!("store queue full or closed; dropping command block start");
        }
    }

    /// Completes the active OSC 133 command block for `pane_id` (or inserts a completed entry).
    pub(crate) fn finish_command_block(
        &self,
        pane_id: u64,
        exit_code: Option<i32>,
        finished_at_ms: i64,
    ) {
        let op = StoreOp::FinishCommandBlock {
            pane_id,
            exit_code,
            finished_at_ms,
        };
        if self.tx.try_send(op).is_err() {
            tracing::warn!("store queue full or closed; dropping command block finish");
        }
    }

    /// Enqueues a desktop notification (its title and body are never stored).
    pub(crate) fn insert_notification(&self, notification: NewNotification) {
        if self
            .tx
            .try_send(StoreOp::InsertNotification(notification))
            .is_err()
        {
            tracing::warn!("store queue full or closed; dropping notification persistence");
        }
    }

    /// Persists a new pending CAS approval record durably (fail-closed on SQLite error).
    pub(crate) async fn record_approval(
        &self,
        record: NewApprovalRecord,
        text: LiveHookText,
    ) -> Result<(), DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::RecordApproval {
                record,
                wait: PendingWait {
                    started_at: Instant::now(),
                    text,
                },
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        let res = reply_rx.await.map_err(|_| DaemonError::InternalClosed)?;
        res.map_err(DaemonError::Store)
    }

    pub(crate) async fn list_deciders(
        &self,
        limit: usize,
    ) -> Result<Vec<(u64, Decider)>, DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::ListDeciders {
                limit,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        let res = reply_rx.await.map_err(|_| DaemonError::InternalClosed)?;
        res.map_err(DaemonError::Store)
    }

    /// Drops the text held for an approval that will never be resolved. A full queue skips it:
    /// [`MAX_LIVE_PENDING`] still bounds the map.
    pub(crate) fn forget_wait(&self, approval_id: u64) {
        if self
            .tx
            .try_send(StoreOp::ForgetWait { approval_id })
            .is_err()
        {
            tracing::debug!(
                approval_id,
                "store queue unavailable; live approval text kept"
            );
        }
    }

    /// Atomically resolves a pending approval using SQL CAS on `expected_payload_sha256`.
    pub(crate) async fn resolve_approval_cas(
        &self,
        approval_id: u64,
        expected_payload_sha256: [u8; 32],
        outcome: StoreApprovalOutcome,
        resolved_at_ms: u64,
    ) -> Result<bool, DaemonError> {
        self.resolve_approval_decided(
            approval_id,
            expected_payload_sha256,
            outcome,
            resolved_at_ms,
            None,
        )
        .await
    }

    /// [`Self::resolve_approval_cas`] that also keeps who decided.
    pub(crate) async fn resolve_approval_decided(
        &self,
        approval_id: u64,
        expected_payload_sha256: [u8; 32],
        outcome: StoreApprovalOutcome,
        resolved_at_ms: u64,
        decider: Option<Decider>,
    ) -> Result<bool, DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::ResolveApprovalCas {
                approval_id,
                expected_payload_sha256,
                outcome,
                resolved_at_ms,
                decided_at: Instant::now(),
                decider,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        let res = reply_rx.await.map_err(|_| DaemonError::InternalClosed)?;
        res.map_err(DaemonError::Store)
    }

    /// Persists a deduplicated timeline event.
    pub(crate) async fn insert_timeline_event(
        &self,
        record: NewTimelineEventRecord,
    ) -> Result<bool, DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::InsertTimelineEvent {
                record,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        let res = reply_rx.await.map_err(|_| DaemonError::InternalClosed)?;
        res.map_err(DaemonError::Store)
    }

    /// Queues a timeline event without waiting, so it keeps its place behind the writes already
    /// queued. Returns `false` if the queue did not take it.
    pub(crate) fn try_insert_timeline_event(&self, record: NewTimelineEventRecord) -> bool {
        let (reply, _) = oneshot::channel();
        self.tx
            .try_send(StoreOp::InsertTimelineEvent { record, reply })
            .is_ok()
    }

    /// Lists up to `limit` most recent persisted timeline events in chronological order.
    pub(crate) async fn list_timeline_events(
        &self,
        pane_id: Option<u64>,
        limit: usize,
    ) -> Result<Vec<TimelineEventRecord>, DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::ListTimelineEvents {
                pane_id,
                limit,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        let res = reply_rx.await.map_err(|_| DaemonError::InternalClosed)?;
        res.map_err(DaemonError::Store)
    }

    /// Persists a hook execution event and holds `text` in memory for later listings.
    pub(crate) async fn record_hook_event(
        &self,
        record: NewHookEventRecord,
        text: LiveHookText,
    ) -> Result<(), DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::RecordHookEvent {
                record,
                text,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        let res = reply_rx.await.map_err(|_| DaemonError::InternalClosed)?;
        res.map_err(DaemonError::Store)
    }

    /// Lists persisted hook execution events, newest first, with the text still held in memory.
    pub(crate) async fn list_hook_events(
        &self,
        query: HookEventQuery,
    ) -> Result<StoredHookPage, DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::ListHookEvents {
                query,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        let res = reply_rx.await.map_err(|_| DaemonError::InternalClosed)?;
        res.map_err(DaemonError::Store)
    }

    /// Waits until all previously enqueued store writes have committed to SQLite.
    pub async fn flush(&self) -> Result<(), DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::Flush(reply_tx))
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        reply_rx.await.map_err(|_| DaemonError::InternalClosed)
    }

    /// Commits previously enqueued writes, stops the worker, and releases the database. Later
    /// operations on any clone fail.
    pub(crate) async fn close(&self) -> Result<(), DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(StoreOp::Close(reply_tx))
            .await
            .map_err(|_| DaemonError::InternalClosed)?;
        reply_rx.await.map_err(|_| DaemonError::InternalClosed)
    }
}

fn lock_database(path: &Path) -> Result<LockFile, DaemonError> {
    // Resolved, so that every spelling of the database path names the same lock file.
    let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
        return Err(DaemonError::Store(StoreError::UnsafePath {
            path: path.to_path_buf(),
            reason: "database path must name a file",
        }));
    };
    let mut lock_name = file_name.to_owned();
    lock_name.push(".daemon-lock");
    let dir = std::fs::canonicalize(parent).map_err(|source| DaemonError::LockFailed {
        lock: "database",
        path: parent.join(&lock_name),
        source,
    })?;
    LockFile::try_acquire("database", &dir.join(lock_name))?
        .ok_or_else(|| DaemonError::DatabaseInUse(path.to_path_buf()))
}

fn ensure_default_hierarchy(store: &Store) -> Result<(), DaemonError> {
    let now = now_unix_ms();
    if store.get_project(DEFAULT_PROJECT_ID)?.is_none() {
        store.upsert_project(&NewProject {
            id: RowId::Fixed(DEFAULT_PROJECT_ID),
            name: "Default",
            root_path: ".",
            default_shell: None,
            sort_order: 0,
            created_at_ms: now,
            updated_at_ms: now,
        })?;
    }
    if store.get_workspace(DEFAULT_WORKSPACE_ID)?.is_none() {
        store.upsert_workspace(&NewWorkspace {
            id: RowId::Fixed(DEFAULT_WORKSPACE_ID),
            project_id: RowId::Fixed(DEFAULT_PROJECT_ID),
            name: "Default",
            layout_json: "{}",
            active_pane_id: None,
            created_at_ms: now,
            updated_at_ms: now,
        })?;
    }
    Ok(())
}

fn execute_store_op(store: &Store, state: &mut WorkerState, op: StoreOp) {
    match op {
        StoreOp::UpsertPane(pane) => {
            if let Err(err) = store.upsert_pane(&pane) {
                tracing::warn!(pane_id = %pane.id, error = %err, "failed to persist pane");
            }
        }
        StoreOp::UpdatePaneStatus {
            pane_id,
            status,
            exit_code,
            updated_at_ms,
            closed_at_ms,
        } => {
            if let Err(err) =
                store.update_pane_status(&pane_id, status, exit_code, updated_at_ms, closed_at_ms)
            {
                tracing::warn!(pane_id = %pane_id, error = %err, "failed to persist pane status");
            }
            if matches!(status, StorePaneStatus::Exited) {
                state
                    .active_blocks
                    .retain(|id, _| RowId::Pane(*id).to_string() != pane_id);
            }
        }
        StoreOp::StartCommandBlock {
            pane_id,
            started_at_ms,
        } => {
            let block = NewCommandBlock {
                pane_id: RowId::Pane(pane_id),
                exit_code: None,
                started_at_ms,
                finished_at_ms: None,
            };
            match store.insert_command_block(&block) {
                Ok(inserted) => {
                    state.active_blocks.insert(pane_id, inserted.id);
                }
                Err(err) => {
                    tracing::warn!(pane_id, error = %err, "failed to persist command block start");
                }
            }
        }
        StoreOp::FinishCommandBlock {
            pane_id,
            exit_code,
            finished_at_ms,
        } => {
            if let Some(block_id) = state.active_blocks.remove(&pane_id) {
                if let Err(err) = store.finish_command_block(block_id, exit_code, finished_at_ms) {
                    tracing::warn!(pane_id, error = %err, "failed to finish command block");
                }
            } else {
                let block = NewCommandBlock {
                    pane_id: RowId::Pane(pane_id),
                    exit_code,
                    started_at_ms: finished_at_ms,
                    finished_at_ms: Some(finished_at_ms),
                };
                if let Err(err) = store.insert_command_block(&block) {
                    tracing::warn!(pane_id, error = %err, "failed to persist finished command block");
                }
            }
        }
        StoreOp::InsertNotification(notification) => {
            let pane_id = notification.pane_id;
            if let Err(err) = store.insert_notification(&notification) {
                tracing::warn!(?pane_id, error = %err, "failed to persist notification");
            }
        }
        StoreOp::RecordApproval {
            record,
            wait,
            reply,
        } => {
            let res = store.record_approval(&record);
            if res.is_ok() {
                state.pending_waits.insert(record.approval_id, wait);
                while state.pending_waits.len() > MAX_LIVE_PENDING {
                    state.pending_waits.pop_first();
                }
            }
            let _ = reply.send(res);
        }
        StoreOp::ForgetWait { approval_id } => {
            state.pending_waits.remove(&approval_id);
        }
        StoreOp::ResolveApprovalCas {
            approval_id,
            expected_payload_sha256,
            outcome,
            resolved_at_ms,
            decided_at,
            decider,
            reply,
        } => {
            let waited_ms = state.pending_waits.get(&approval_id).and_then(|wait| {
                u64::try_from(
                    decided_at
                        .saturating_duration_since(wait.started_at)
                        .as_millis(),
                )
                .ok()
            });
            let res = store
                .resolve_approval_cas_waited(
                    approval_id,
                    &expected_payload_sha256,
                    outcome,
                    resolved_at_ms,
                    waited_ms,
                )
                .map(|commit| {
                    if let Some(err) = commit.event_error {
                        tracing::warn!(
                            approval_id,
                            error = %sanitize_ipc_error_message(&DaemonError::Store(err)),
                            "failed to record approval hook event"
                        );
                    }
                    if let (Some(seq), Some(decider)) = (commit.event_seq, decider)
                        && let Err(err) = store.record_decider(seq, decider)
                    {
                        tracing::warn!(
                            approval_id,
                            error = %sanitize_ipc_error_message(&DaemonError::Store(err)),
                            "failed to record who decided an approval"
                        );
                    }
                    if let Some(seq) = commit.event_seq
                        && let Some(wait) = state.pending_waits.remove(&approval_id)
                    {
                        state.live_hooks.insert(true, seq, wait.text);
                    }
                    commit.resolved == 1
                });
            // `Ok(false)` also means resolved: the daemon only sends the recorded digest.
            if res.is_ok() {
                state.pending_waits.remove(&approval_id);
            }
            let _ = reply.send(res);
        }
        StoreOp::ListDeciders { limit, reply } => {
            let _ = reply.send(store.list_deciders(limit));
        }
        StoreOp::InsertTimelineEvent { record, reply } => {
            let res = store.insert_timeline_event(&record);
            // A caller that did not wait cannot report the failure.
            if let Err(Err(err)) = reply.send(res) {
                tracing::warn!(
                    error = %sanitize_ipc_error_message(&DaemonError::Store(err)),
                    "failed to persist queued timeline event"
                );
            }
        }
        StoreOp::ListTimelineEvents {
            pane_id,
            limit,
            reply,
        } => {
            let res = store.list_timeline_events(pane_id, limit);
            let _ = reply.send(res);
        }
        StoreOp::RecordHookEvent {
            record,
            text,
            reply,
        } => {
            let res = store.record_hook_event(&record).map(|seq| {
                state.live_hooks.insert(record.outcome.is_some(), seq, text);
            });
            let _ = reply.send(res);
        }
        StoreOp::ListHookEvents { query, reply } => {
            let res = store.query_hook_events(query).map(|page| StoredHookPage {
                rows: page
                    .events
                    .into_iter()
                    .map(|mut record| {
                        let meta = state.live_hooks.restore(&mut record);
                        (record, meta)
                    })
                    .collect(),
                more: page.more,
                after_lost: page.after_lost,
            });
            let _ = reply.send(res);
        }
        StoreOp::Flush(reply) | StoreOp::Close(reply) => {
            let _ = reply.send(());
        }
    }
}

/// Returns the current wall-clock timestamp in milliseconds since Unix epoch.
pub(crate) fn now_unix_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

/// Returns the current wall-clock timestamp in milliseconds since Unix epoch as `u64`.
pub(crate) fn now_unix_u64() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}
