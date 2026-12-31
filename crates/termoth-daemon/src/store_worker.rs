use std::collections::HashMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use termoth_store::{
    NewCommandBlock, NewNotification, Pane, PaneStatus as StorePaneStatus, Project, Store,
    Workspace, default_db_path,
};
use tokio::sync::{mpsc, oneshot};

use crate::{DaemonError, StoreConfig};

/// Canonical default project ID ensured in SQLite for daemon-managed panes.
pub(crate) const DEFAULT_PROJECT_ID: &str = "default";

/// Canonical default workspace ID ensured in SQLite for daemon-managed panes.
pub(crate) const DEFAULT_WORKSPACE_ID: &str = "default";

const STORE_QUEUE_CAPACITY: usize = 512;

enum StoreOp {
    UpsertPane(Pane),
    UpdatePaneStatus {
        pane_id: String,
        status: StorePaneStatus,
        exit_code: Option<i32>,
        updated_at_ms: i64,
        closed_at_ms: Option<i64>,
    },
    StartCommandBlock {
        pane_id: String,
        command: String,
        cwd: String,
        started_at_ms: i64,
    },
    FinishCommandBlock {
        pane_id: String,
        cwd: String,
        exit_code: Option<i32>,
        finished_at_ms: i64,
    },
    InsertNotification(NewNotification),
    Flush(oneshot::Sender<()>),
}

/// Asynchronous FIFO handle to the daemon's serialized [`Store`] writer worker.
///
/// All SQLite I/O runs off Tokio's async worker threads while preserving strict causal order
/// (`UpsertPane` always commits before `StartCommandBlock` / `InsertNotification` for that pane).
#[derive(Clone)]
pub struct StoreHandle {
    tx: mpsc::Sender<StoreOp>,
}

impl fmt::Debug for StoreHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreHandle")
            .field("closed", &self.tx.is_closed())
            .finish()
    }
}

impl StoreHandle {
    /// Opens the configured [`Store`], initializes the default project/workspace rows if absent,
    /// and starts the dedicated background writer worker.
    pub fn open(config: &StoreConfig) -> Result<Self, DaemonError> {
        let store = match config {
            StoreConfig::Default => {
                let path = default_db_path()?;
                Store::open(&path)?
            }
            StoreConfig::Path(path) => Store::open(path)?,
            StoreConfig::InMemory => Store::open_in_memory()?,
        };
        Self::from_store(store)
    }

    /// Wraps an already-opened [`Store`] inside a dedicated background writer worker.
    pub fn from_store(store: Store) -> Result<Self, DaemonError> {
        ensure_default_hierarchy(&store)?;

        let (tx, mut rx) = mpsc::channel::<StoreOp>(STORE_QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("termoth-store-worker".to_owned())
            .spawn(move || {
                let mut active_blocks: HashMap<String, i64> = HashMap::new();
                while let Some(op) = rx.blocking_recv() {
                    execute_store_op(&store, &mut active_blocks, op);
                }
            })
            .map_err(DaemonError::Io)?;

        Ok(Self { tx })
    }

    /// Enqueues a pane upsert (titles and cwds are redacted unconditionally inside [`Store`]).
    pub(crate) fn upsert_pane(&self, pane: Pane) {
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

    /// Records the start of an OSC 133 command block (command and cwd redacted by [`Store`]).
    pub(crate) fn start_command_block(
        &self,
        pane_id: String,
        command: String,
        cwd: String,
        started_at_ms: i64,
    ) {
        let op = StoreOp::StartCommandBlock {
            pane_id,
            command,
            cwd,
            started_at_ms,
        };
        if self.tx.try_send(op).is_err() {
            tracing::warn!("store queue full or closed; dropping command block start");
        }
    }

    /// Completes the active OSC 133 command block for `pane_id` (or inserts a completed entry).
    pub(crate) fn finish_command_block(
        &self,
        pane_id: String,
        cwd: String,
        exit_code: Option<i32>,
        finished_at_ms: i64,
    ) {
        let op = StoreOp::FinishCommandBlock {
            pane_id,
            cwd,
            exit_code,
            finished_at_ms,
        };
        if self.tx.try_send(op).is_err() {
            tracing::warn!("store queue full or closed; dropping command block finish");
        }
    }

    /// Enqueues a desktop notification (source, title, and body redacted by [`Store`]).
    pub(crate) fn insert_notification(&self, notification: NewNotification) {
        if self
            .tx
            .try_send(StoreOp::InsertNotification(notification))
            .is_err()
        {
            tracing::warn!("store queue full or closed; dropping notification persistence");
        }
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
}

fn ensure_default_hierarchy(store: &Store) -> Result<(), DaemonError> {
    let now = now_unix_ms();
    if store.get_project(DEFAULT_PROJECT_ID)?.is_none() {
        store.upsert_project(&Project {
            id: DEFAULT_PROJECT_ID.to_owned(),
            name: "Default".to_owned(),
            root_path: ".".to_owned(),
            default_shell: None,
            sort_order: 0,
            created_at_ms: now,
            updated_at_ms: now,
        })?;
    }
    if store.get_workspace(DEFAULT_WORKSPACE_ID)?.is_none() {
        store.upsert_workspace(&Workspace {
            id: DEFAULT_WORKSPACE_ID.to_owned(),
            project_id: DEFAULT_PROJECT_ID.to_owned(),
            name: "Default".to_owned(),
            layout_json: "{}".to_owned(),
            active_pane_id: None,
            created_at_ms: now,
            updated_at_ms: now,
        })?;
    }
    Ok(())
}

fn execute_store_op(store: &Store, active_blocks: &mut HashMap<String, i64>, op: StoreOp) {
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
                active_blocks.remove(&pane_id);
            }
        }
        StoreOp::StartCommandBlock {
            pane_id,
            command,
            cwd,
            started_at_ms,
        } => {
            let block = NewCommandBlock {
                pane_id: pane_id.clone(),
                command,
                cwd,
                exit_code: None,
                started_at_ms,
                finished_at_ms: None,
            };
            match store.insert_command_block(&block) {
                Ok(inserted) => {
                    active_blocks.insert(pane_id, inserted.id);
                }
                Err(err) => {
                    tracing::warn!(pane_id = %pane_id, error = %err, "failed to persist command block start");
                }
            }
        }
        StoreOp::FinishCommandBlock {
            pane_id,
            cwd,
            exit_code,
            finished_at_ms,
        } => {
            if let Some(block_id) = active_blocks.remove(&pane_id) {
                if let Err(err) = store.finish_command_block(block_id, exit_code, finished_at_ms) {
                    tracing::warn!(pane_id = %pane_id, error = %err, "failed to finish command block");
                }
            } else {
                let block = NewCommandBlock {
                    pane_id: pane_id.clone(),
                    command: String::new(),
                    cwd,
                    exit_code,
                    started_at_ms: finished_at_ms,
                    finished_at_ms: Some(finished_at_ms),
                };
                if let Err(err) = store.insert_command_block(&block) {
                    tracing::warn!(pane_id = %pane_id, error = %err, "failed to persist finished command block");
                }
            }
        }
        StoreOp::InsertNotification(notification) => {
            let pane_id = notification.pane_id.clone();
            if let Err(err) = store.insert_notification(&notification) {
                tracing::warn!(?pane_id, error = %err, "failed to persist notification");
            }
        }
        StoreOp::Flush(reply) => {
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
