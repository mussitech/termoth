use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::Duration;

use termoth_adapters::{
    AdapterError, MthopBridge, MthopSnapshot, MthopWalWatcher, read_decisions_file,
};
use termoth_protocol::{
    ApprovalDecision, ApprovalId, ApprovalOutcome, ApprovalRiskLevel, DaemonMessage,
    HookEventNotice, MAX_MTHOP_PEERS, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES,
    MAX_PROTOCOL_TEXT_BYTES, MAX_TIMELINE_EVENTS, MthopPeerSummary, PaneId, PendingAskSummary,
    SubmitApprovalRequest, TimelineActor, TimelineDiffOrigin, TimelineEventSummary,
};
use termoth_redact::{Redactor, RiskClassifier};
use termoth_store::{
    ApprovalOutcome as StoreApprovalOutcome, ApprovalRiskLevel as StoreApprovalRiskLevel,
    NewApprovalRecord, NewHookEventRecord, NewTimelineEventRecord,
    TimelineActor as StoreTimelineActor, TimelineDiffOrigin as StoreTimelineDiffOrigin,
    TimelineEventRecord,
};
use termoth_timeline::{
    ApprovalBrokerState, ApprovalResolution, ApprovalState, CasRejectReason, RawTimelineEvent,
    TimelineError, TimelineEventKind, TimelineRing, redact_event_text, truncate_utf8,
};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};
use tokio::task::JoinHandle;

use crate::DaemonError;
use crate::pane_actor::ClientId;
use crate::store_worker::{StoreHandle, now_unix_u64};
use crate::transport::{ClientOutbound, OutboundStatus};

/// Minimum accepted approval wait timeout enforced by `termothd` (1 second).
pub const MIN_APPROVAL_TIMEOUT_MS: u64 = 1_000;

/// Default approval wait timeout used when `SubmitApprovalRequest::timeout_ms == 0` (30 seconds).
pub const DEFAULT_APPROVAL_TIMEOUT_MS: u64 = 30_000;

/// Maximum approval wait timeout enforced by the `termothd` control-plane broker (5 minutes).
pub const MAX_BROKER_APPROVAL_TIMEOUT_MS: u64 = 300_000;

const MAX_DECISION_ROOTS: usize = 64;
const MTHOP_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MTHOP_WATCH_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

const DECISION_FILE_CANDIDATES: &[&str] = &[
    "decisoes-pendentes.md",
    "decisions-pending.md",
    "pending-decisions.md",
];

struct BrokerInner {
    state: ApprovalBrokerState,
    persisting: HashSet<ApprovalId>,
    waiters: HashMap<ApprovalId, oneshot::Sender<ApprovalResolution>>,
}

struct MthopReader {
    db_path: Option<PathBuf>,
    redactor: Arc<Redactor>,
    bridge: StdMutex<Option<MthopBridge>>,
    cached_snapshot: StdMutex<Option<MthopSnapshot>>,
}

impl fmt::Debug for MthopReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopReader")
            .field("configured", &self.db_path.is_some())
            .finish_non_exhaustive()
    }
}

impl MthopReader {
    fn new(db_path: Option<PathBuf>, redactor: Arc<Redactor>) -> Self {
        Self {
            db_path,
            redactor,
            bridge: StdMutex::new(None),
            cached_snapshot: StdMutex::new(None),
        }
    }

    fn refresh_blocking(&self) -> MthopSnapshot {
        let now_ms = now_unix_u64();
        let Some(db_path) = self.db_path.as_deref() else {
            return empty_mthop_snapshot(now_ms);
        };

        let mut bridge_guard = self
            .bridge
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(bridge) = bridge_guard.as_ref() {
            match bridge.snapshot(now_ms, &self.redactor) {
                Ok(snapshot) => {
                    self.store_cached(&snapshot);
                    return snapshot;
                }
                Err(AdapterError::UnsupportedSchemaVersion { found, expected }) => {
                    tracing::warn!(
                        found,
                        expected,
                        "mthop bus.db schema version mismatch; returning empty read-only snapshot"
                    );
                    *bridge_guard = None;
                    let empty = empty_mthop_snapshot(now_ms);
                    self.store_cached(&empty);
                    return empty;
                }
                Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {
                    *bridge_guard = None;
                    let empty = empty_mthop_snapshot(now_ms);
                    self.store_cached(&empty);
                    return empty;
                }
                Err(AdapterError::UnsafePath { .. } | AdapterError::Io(_)) => {
                    // File rotated or replaced: drop stale handle and attempt clean re-open.
                    *bridge_guard = None;
                }
                Err(err) => {
                    tracing::debug!(error = %err, "mthop snapshot failed; re-opening read-only bridge");
                    *bridge_guard = None;
                }
            }
        }

        match MthopBridge::open(db_path) {
            Ok(bridge) => match bridge.snapshot(now_ms, &self.redactor) {
                Ok(snapshot) => {
                    *bridge_guard = Some(bridge);
                    self.store_cached(&snapshot);
                    snapshot
                }
                Err(err) => {
                    tracing::debug!(error = %err, "mthop initial snapshot failed");
                    let empty = empty_mthop_snapshot(now_ms);
                    self.store_cached(&empty);
                    empty
                }
            },
            Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {
                let empty = empty_mthop_snapshot(now_ms);
                self.store_cached(&empty);
                empty
            }
            Err(AdapterError::UnsupportedSchemaVersion { found, expected }) => {
                tracing::warn!(
                    found,
                    expected,
                    "mthop bus.db schema version mismatch; returning empty read-only snapshot"
                );
                let empty = empty_mthop_snapshot(now_ms);
                self.store_cached(&empty);
                empty
            }
            Err(err) => {
                tracing::debug!(error = %err, "mthop read-only open skipped");
                let empty = empty_mthop_snapshot(now_ms);
                self.store_cached(&empty);
                empty
            }
        }
    }

    async fn refresh_snapshot(self: &Arc<Self>) -> MthopSnapshot {
        if self.db_path.is_none() {
            return empty_mthop_snapshot(now_unix_u64());
        }
        let reader = Arc::clone(self);
        match tokio::task::spawn_blocking(move || reader.refresh_blocking()).await {
            Ok(snapshot) => snapshot,
            Err(_) => self
                .cached_snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
                .unwrap_or_else(|| empty_mthop_snapshot(now_unix_u64())),
        }
    }

    fn store_cached(&self, snapshot: &MthopSnapshot) {
        let mut cached = self
            .cached_snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *cached = Some(snapshot.clone());
    }
}

fn empty_mthop_snapshot(now_ms: u64) -> MthopSnapshot {
    MthopSnapshot {
        captured_at_ms: now_ms,
        peers: Vec::new(),
        pending_asks: Vec::new(),
    }
}

/// Owned handle to the optional background [`MthopWalWatcher`] refresh worker.
///
/// Stopping or dropping this handle signals shutdown and releases the OS filesystem watcher
/// cleanly without leaking threads or tasks.
pub(crate) struct MthopWatcherHandle {
    watcher: Option<MthopWalWatcher>,
    shutdown: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl fmt::Debug for MthopWatcherHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopWatcherHandle")
            .field("active", &self.watcher.is_some())
            .finish_non_exhaustive()
    }
}

impl MthopWatcherHandle {
    pub(crate) async fn stop(mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.watcher.take();
        if let Some(mut handle) = self.task.take()
            && tokio::time::timeout(MTHOP_WATCH_SHUTDOWN_TIMEOUT, &mut handle)
                .await
                .is_err()
        {
            handle.abort();
        }
    }
}

impl Drop for MthopWatcherHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.watcher.take();
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

/// Guard that unregisters a connected client's broadcast channel on disconnect or task abort.
pub(crate) struct ClientRegistrationGuard {
    control_plane: Arc<ControlPlane>,
    client_id: ClientId,
}

impl Drop for ClientRegistrationGuard {
    fn drop(&mut self) {
        self.control_plane.unregister_client(self.client_id);
    }
}

struct SubmitDropGuard {
    broker: Arc<StdMutex<BrokerInner>>,
    approval_id: ApprovalId,
    armed: bool,
}

impl Drop for SubmitDropGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut inner = self
            .broker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.persisting.remove(&self.approval_id);
        inner.waiters.remove(&self.approval_id);
        let _ = inner.state.expire(
            self.approval_id,
            Some("approval request cancelled".to_owned()),
            now_unix_u64(),
        );
    }
}

/// Typed control-plane rejection returned by [`ControlPlane::resolve_approval`].
#[derive(Debug)]
pub(crate) enum ResolveFailure {
    Cas(CasRejectReason),
    CasConflict,
    Store(DaemonError),
}

impl ResolveFailure {
    pub(crate) fn into_error_message(self) -> DaemonMessage {
        match self {
            Self::Cas(reason) => DaemonMessage::Error {
                code: cas_reject_code(reason).to_owned(),
                message: reason.to_string(),
            },
            Self::CasConflict => DaemonMessage::Error {
                code: "approval_cas_conflict".to_owned(),
                message: "approval compare-and-swap update did not match a pending record"
                    .to_owned(),
            },
            Self::Store(err) => DaemonMessage::Error {
                code: "store_error".to_owned(),
                message: err.to_string(),
            },
        }
    }
}

struct PendingTransition {
    approval_id: ApprovalId,
    payload_sha256: [u8; 32],
    resolution: ApprovalResolution,
    waiter: Option<oneshot::Sender<ApprovalResolution>>,
}

struct TimelineEntryParams<'a> {
    prefix: &'a str,
    pane_id: Option<PaneId>,
    actor: TimelineActor,
    kind: TimelineEventKind,
    title: &'a str,
    body: &'a str,
    timestamp_ms: u64,
}

/// Daemon control-plane coordinator owning the CAS approval broker, timeline ring,
/// read-only `mthop` v5 snapshot reader, workspace pending-decisions aggregator,
/// and connected-client event broadcaster.
pub(crate) struct ControlPlane {
    store: StoreHandle,
    redactor: Arc<Redactor>,
    submit_lock: Arc<AsyncMutex<()>>,
    broker: Arc<StdMutex<BrokerInner>>,
    timeline: Arc<StdMutex<TimelineRing>>,
    next_timeline_seq: AtomicU64,
    clients: Arc<StdMutex<HashMap<ClientId, ClientOutbound>>>,
    mthop: Arc<MthopReader>,
    workspace_roots: Vec<PathBuf>,
}

impl fmt::Debug for ControlPlane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pending = self.lock_broker().state.pending_count();
        let timeline_len = self.lock_timeline().len();
        let connected_clients = self.lock_clients().len();
        f.debug_struct("ControlPlane")
            .field("pending_approvals", &pending)
            .field("timeline_events", &timeline_len)
            .field("connected_clients", &connected_clients)
            .field("mthop", &self.mthop)
            .field("workspace_root_count", &self.workspace_roots.len())
            .finish_non_exhaustive()
    }
}

impl ControlPlane {
    /// Initializes the control-plane broker seeded monotonically from SQLite's persisted
    /// `approval_watermark`.
    pub(crate) fn new(
        store: StoreHandle,
        redactor: Arc<Redactor>,
        mthop_db_path: Option<PathBuf>,
        workspace_roots: Vec<PathBuf>,
    ) -> Result<Self, DaemonError> {
        let broker_redactor = Redactor::new()?;
        let risk_classifier = RiskClassifier::new()?;
        let mut broker_state = ApprovalBrokerState::with_engines(broker_redactor, risk_classifier);
        let next_id = store.initial_max_approval_id().saturating_add(1);
        broker_state.seed_next_approval_id(next_id);

        let mthop = Arc::new(MthopReader::new(mthop_db_path, Arc::clone(&redactor)));

        Ok(Self {
            store,
            redactor,
            submit_lock: Arc::new(AsyncMutex::new(())),
            broker: Arc::new(StdMutex::new(BrokerInner {
                state: broker_state,
                persisting: HashSet::new(),
                waiters: HashMap::new(),
            })),
            timeline: Arc::new(StdMutex::new(TimelineRing::new())),
            next_timeline_seq: AtomicU64::new(1),
            clients: Arc::new(StdMutex::new(HashMap::new())),
            mthop,
            workspace_roots,
        })
    }

    fn lock_broker(&self) -> MutexGuard<'_, BrokerInner> {
        self.broker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_timeline(&self) -> MutexGuard<'_, TimelineRing> {
        self.timeline
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_clients(&self) -> MutexGuard<'_, HashMap<ClientId, ClientOutbound>> {
        self.clients
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Registers a connected client for control-plane broadcasts (`ApprovalRequest`,
    /// `ApprovalResolved`, `HookEventNotice`), returning an RAII guard that unregisters on drop.
    pub(crate) fn register_client(
        self: &Arc<Self>,
        client_id: ClientId,
        outbound: ClientOutbound,
    ) -> ClientRegistrationGuard {
        self.lock_clients().insert(client_id, outbound);
        ClientRegistrationGuard {
            control_plane: Arc::clone(self),
            client_id,
        }
    }

    fn unregister_client(&self, client_id: ClientId) {
        self.lock_clients().remove(&client_id);
    }

    /// Broadcasts an unsolicited control-plane event (`req_id == 0`) to all connected clients
    /// using non-blocking bounded queues so a stalled client can never block the daemon.
    pub(crate) fn broadcast(&self, msg: DaemonMessage) {
        let targets: Vec<(ClientId, ClientOutbound)> = self
            .lock_clients()
            .iter()
            .map(|(&id, out)| (id, out.clone()))
            .collect();

        let mut closed_clients = Vec::new();
        for (client_id, outbound) in targets {
            match outbound.try_send_message(0, msg.clone()) {
                Ok(OutboundStatus::Sent | OutboundStatus::Full) => {}
                Ok(OutboundStatus::Closed) => closed_clients.push(client_id),
                Err(err) => {
                    tracing::debug!(
                        client_id,
                        error = %err,
                        "failed to encode control-plane broadcast frame"
                    );
                }
            }
        }
        if !closed_clients.is_empty() {
            let mut clients = self.lock_clients();
            for id in closed_clients {
                clients.remove(&id);
            }
        }
    }

    /// Starts the optional coalesced background `MthopWalWatcher` when a `mthop` DB path is
    /// configured and its parent directory exists.
    pub(crate) fn start_mthop_watcher(&self) -> Option<MthopWatcherHandle> {
        let db_path = self.mthop.db_path.as_deref()?;
        if !db_path.parent().is_some_and(Path::is_dir) {
            return None;
        }
        let (watcher, rx) = match MthopWalWatcher::watch(db_path) {
            Ok(pair) => pair,
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "mthop WAL watcher unavailable; using on-demand read-only snapshots"
                );
                return None;
            }
        };

        let shutdown = Arc::new(AtomicBool::new(false));
        let task_shutdown = Arc::clone(&shutdown);
        let reader = Arc::clone(&self.mthop);
        let task = tokio::task::spawn_blocking(move || {
            let _ = reader.refresh_blocking();
            while !task_shutdown.load(Ordering::Acquire) {
                match rx.recv_timeout(MTHOP_WATCH_POLL_INTERVAL) {
                    Ok(_signal) => {
                        let _ = reader.refresh_blocking();
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        Some(MthopWatcherHandle {
            watcher: Some(watcher),
            shutdown,
            task: Some(task),
        })
    }

    /// Submits an interactive CAS approval request, persists it durably before broadcasting,
    /// and waits asynchronously for resolution, timeout, supersession, or requester disconnect.
    pub(crate) async fn submit_approval(
        self: &Arc<Self>,
        mut request: SubmitApprovalRequest,
        mut disconnect_rx: watch::Receiver<bool>,
    ) -> DaemonMessage {
        if request.payload_sha256 == [0u8; 32] {
            return DaemonMessage::Error {
                code: "invalid_request".to_owned(),
                message: "approval payload_sha256 must not be all zeros".to_owned(),
            };
        }
        if request.agent_kind.trim().is_empty() {
            return DaemonMessage::Error {
                code: "invalid_request".to_owned(),
                message: "approval agent_kind must not be empty".to_owned(),
            };
        }
        if request.hook_event.trim().is_empty() {
            return DaemonMessage::Error {
                code: "invalid_request".to_owned(),
                message: "approval hook_event must not be empty".to_owned(),
            };
        }

        let timeout_ms = normalize_approval_timeout_ms(request.timeout_ms);
        request.timeout_ms = timeout_ms;

        // Serialize ONLY monotonic ID allocation + durable SQLite insert (never held during wait)
        // so concurrent submits commit strictly in increasing `approval_id` order against
        // `approval_watermark`.
        let submit_guard = self.submit_lock.lock().await;

        let (approval_id, wire_request, new_record) = {
            let now_ms = now_unix_u64();
            let mut inner = self.lock_broker();
            let (approval_id, wire_request) = match inner.state.submit(&request, now_ms) {
                Ok(pair) => pair,
                Err(TimelineError::PendingApprovalsFull { max }) => {
                    return DaemonMessage::Error {
                        code: "pending_approvals_full".to_owned(),
                        message: format!("maximum pending approval capacity reached ({max})"),
                    };
                }
                Err(err) => {
                    return DaemonMessage::Error {
                        code: "approval_submit_failed".to_owned(),
                        message: err.to_string(),
                    };
                }
            };

            let Some(pending) = inner.state.get(approval_id).cloned() else {
                inner.state.rollback_pending(approval_id);
                return DaemonMessage::Error {
                    code: "approval_submit_failed".to_owned(),
                    message: "failed to read newly registered pending approval".to_owned(),
                };
            };

            if pending.agent_kind.trim().is_empty() || pending.hook_event.trim().is_empty() {
                inner.state.rollback_pending(approval_id);
                return DaemonMessage::Error {
                    code: "invalid_request".to_owned(),
                    message: "approval metadata must not be empty after redaction".to_owned(),
                };
            }

            inner.persisting.insert(approval_id);

            let new_record = NewApprovalRecord {
                approval_id: pending.approval_id.0,
                pane_id: pending.pane_id.map(|id| id.0),
                agent_kind: pending.agent_kind,
                hook_event: pending.hook_event,
                summary: pending.summary,
                redacted_command: pending.redacted_command,
                payload_sha256: pending.payload_sha256,
                risk_level: map_store_risk_level(pending.risk_level),
                reason: pending.reason,
                created_at_ms: pending.created_at_ms,
                deadline_ms: pending.deadline_ms,
            };
            (approval_id, wire_request, new_record)
        };

        let persist_pane_id = request.pane_id;
        let persist_agent = new_record.agent_kind.clone();
        let persist_created_ms = new_record.created_at_ms;
        if let Err(err) = self.store.record_approval(new_record).await {
            {
                let mut inner = self.lock_broker();
                inner.persisting.remove(&approval_id);
                inner.state.rollback_pending(approval_id);
            }
            drop(submit_guard);
            return DaemonMessage::Error {
                code: "store_error".to_owned(),
                message: err.to_string(),
            };
        }

        let (waiter_tx, waiter_rx) = oneshot::channel::<ApprovalResolution>();
        {
            let mut inner = self.lock_broker();
            inner.persisting.remove(&approval_id);
            inner.waiters.insert(approval_id, waiter_tx);
        }
        drop(submit_guard);

        self.record_timeline_best_effort(TimelineEntryParams {
            prefix: "approval-req",
            pane_id: persist_pane_id,
            actor: actor_from_agent_tag(&persist_agent),
            kind: TimelineEventKind::Approval,
            title: &wire_request.summary,
            body: &wire_request.redacted_command,
            timestamp_ms: persist_created_ms,
        })
        .await;

        self.broadcast(DaemonMessage::ApprovalRequest(wire_request));

        let mut drop_guard = SubmitDropGuard {
            broker: Arc::clone(&self.broker),
            approval_id,
            armed: true,
        };

        enum WaitOutcome {
            Resolved(ApprovalResolution),
            ChannelClosed,
            TimedOut,
            ClientDisconnected,
        }

        let wait_outcome = if *disconnect_rx.borrow() {
            WaitOutcome::ClientDisconnected
        } else {
            let sleep = tokio::time::sleep(Duration::from_millis(timeout_ms));
            tokio::pin!(sleep);
            tokio::select! {
                biased;
                res = waiter_rx => match res {
                    Ok(resolution) => WaitOutcome::Resolved(resolution),
                    Err(_) => WaitOutcome::ChannelClosed,
                },
                _ = disconnect_rx.changed() => WaitOutcome::ClientDisconnected,
                () = &mut sleep => WaitOutcome::TimedOut,
            }
        };

        drop_guard.armed = false;

        match wait_outcome {
            WaitOutcome::Resolved(resolution) => DaemonMessage::ApprovalSubmissionOutcome {
                approval_id,
                outcome: resolution.outcome,
                reason: resolution.reason,
            },
            WaitOutcome::TimedOut => {
                let resolution = self
                    .expire_pending_approval(approval_id, "approval request timed out")
                    .await;
                DaemonMessage::ApprovalSubmissionOutcome {
                    approval_id,
                    outcome: resolution.outcome,
                    reason: resolution.reason,
                }
            }
            WaitOutcome::ClientDisconnected => {
                let resolution = self
                    .expire_pending_approval(approval_id, "approval requester disconnected")
                    .await;
                DaemonMessage::ApprovalSubmissionOutcome {
                    approval_id,
                    outcome: resolution.outcome,
                    reason: resolution.reason,
                }
            }
            WaitOutcome::ChannelClosed => DaemonMessage::Error {
                code: "approval_resolution_failed".to_owned(),
                message: "approval resolution did not complete cleanly".to_owned(),
            },
        }
    }

    async fn expire_pending_approval(
        &self,
        approval_id: ApprovalId,
        reason: &str,
    ) -> ApprovalResolution {
        let now_ms = now_unix_u64();
        let transition = {
            let mut inner = self.lock_broker();
            if let Some(resolution) =
                inner
                    .state
                    .expire(approval_id, Some(reason.to_owned()), now_ms)
            {
                let payload_sha256 = inner
                    .state
                    .get(approval_id)
                    .map(|entry| entry.payload_sha256);
                let waiter = inner.waiters.remove(&approval_id);
                Ok((payload_sha256, resolution, waiter))
            } else if let Some(ApprovalState::Resolved(existing)) =
                inner.state.get(approval_id).map(|entry| &entry.state)
            {
                Err(existing.clone())
            } else {
                Err(ApprovalResolution {
                    outcome: ApprovalOutcome::TimedOut,
                    reason: Some(reason.to_owned()),
                    resolved_at_ms: now_ms,
                })
            }
        };

        let (payload_sha256, resolution, waiter) = match transition {
            Ok(data) => data,
            Err(existing) => return existing,
        };

        if let Some(digest) = payload_sha256
            && let Err(err) = self
                .store
                .resolve_approval_cas(
                    approval_id.0,
                    digest,
                    StoreApprovalOutcome::TimedOut,
                    resolution.reason.clone(),
                    resolution.resolved_at_ms,
                )
                .await
        {
            tracing::warn!(
                approval_id = %approval_id,
                error = %err,
                "failed to persist approval timeout resolution"
            );
        }

        if let Some(tx) = waiter {
            let _ = tx.send(resolution.clone());
        }

        self.broadcast(DaemonMessage::ApprovalResolved {
            approval_id,
            applied: false,
            reason: resolution.reason.clone(),
        });

        resolution
    }

    /// Resolves a pending approval with compare-and-swap SHA-256 verification across both
    /// in-memory state and durable SQLite storage.
    pub(crate) async fn resolve_approval(
        &self,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
        reason: Option<String>,
    ) -> Result<ApprovalResolution, ResolveFailure> {
        let now_ms = now_unix_u64();

        enum LockResult {
            Resolved {
                resolution: ApprovalResolution,
                waiter: Option<oneshot::Sender<ApprovalResolution>>,
                pane_id: Option<PaneId>,
                summary: String,
            },
            Expired {
                payload_sha256: Option<[u8; 32]>,
                waiter: Option<oneshot::Sender<ApprovalResolution>>,
            },
            Rejected(CasRejectReason),
        }

        let lock_result = {
            let mut inner = self.lock_broker();
            if inner.persisting.contains(&approval_id) {
                LockResult::Rejected(CasRejectReason::NotFound)
            } else {
                match inner.state.resolve(
                    approval_id,
                    expected_payload_sha256,
                    decision,
                    reason,
                    now_ms,
                ) {
                    Ok(resolution) => {
                        let waiter = inner.waiters.remove(&approval_id);
                        let (pane_id, summary) = inner
                            .state
                            .get(approval_id)
                            .map(|entry| (entry.pane_id, entry.summary.clone()))
                            .unwrap_or((None, String::new()));
                        LockResult::Resolved {
                            resolution,
                            waiter,
                            pane_id,
                            summary,
                        }
                    }
                    Err(CasRejectReason::Expired) => {
                        let payload_sha256 = inner
                            .state
                            .get(approval_id)
                            .map(|entry| entry.payload_sha256);
                        let waiter = inner.waiters.remove(&approval_id);
                        LockResult::Expired {
                            payload_sha256,
                            waiter,
                        }
                    }
                    Err(other) => LockResult::Rejected(other),
                }
            }
        };

        match lock_result {
            LockResult::Rejected(reason) => Err(ResolveFailure::Cas(reason)),
            LockResult::Expired {
                payload_sha256,
                waiter,
            } => {
                let expired_reason = Some("approval request timed out".to_owned());
                if let Some(digest) = payload_sha256
                    && let Err(err) = self
                        .store
                        .resolve_approval_cas(
                            approval_id.0,
                            digest,
                            StoreApprovalOutcome::TimedOut,
                            expired_reason.clone(),
                            now_ms,
                        )
                        .await
                {
                    tracing::warn!(
                        approval_id = %approval_id,
                        error = %err,
                        "failed to persist expired approval CAS transition"
                    );
                }
                if let Some(tx) = waiter {
                    let _ = tx.send(ApprovalResolution {
                        outcome: ApprovalOutcome::TimedOut,
                        reason: expired_reason.clone(),
                        resolved_at_ms: now_ms,
                    });
                }
                self.broadcast(DaemonMessage::ApprovalResolved {
                    approval_id,
                    applied: false,
                    reason: expired_reason,
                });
                Err(ResolveFailure::Cas(CasRejectReason::Expired))
            }
            LockResult::Resolved {
                resolution,
                waiter,
                pane_id,
                summary,
            } => {
                let applied = self
                    .store
                    .resolve_approval_cas(
                        approval_id.0,
                        expected_payload_sha256,
                        map_store_outcome(resolution.outcome),
                        resolution.reason.clone(),
                        resolution.resolved_at_ms,
                    )
                    .await
                    .map_err(ResolveFailure::Store)?;

                if !applied {
                    // Drop `waiter` without delivering an approval so `termoth-hook` fails closed.
                    drop(waiter);
                    return Err(ResolveFailure::CasConflict);
                }

                if let Some(tx) = waiter {
                    let _ = tx.send(resolution.clone());
                }

                let outcome_label = match resolution.outcome {
                    ApprovalOutcome::Approved => "approved",
                    ApprovalOutcome::Denied => "denied",
                    ApprovalOutcome::Superseded => "superseded",
                    ApprovalOutcome::TimedOut => "timed_out",
                };
                let body = match resolution.reason.as_deref() {
                    Some(text) if !text.is_empty() => format!("{outcome_label}: {text}"),
                    _ => outcome_label.to_owned(),
                };
                self.record_timeline_best_effort(TimelineEntryParams {
                    prefix: "approval-res",
                    pane_id,
                    actor: TimelineActor::User,
                    kind: TimelineEventKind::Approval,
                    title: &summary,
                    body: &body,
                    timestamp_ms: resolution.resolved_at_ms,
                })
                .await;

                self.broadcast(DaemonMessage::ApprovalResolved {
                    approval_id,
                    applied: true,
                    reason: resolution.reason.clone(),
                });

                Ok(resolution)
            }
        }
    }

    /// Supersedes all pending approvals bound to `pane_id` (e.g., when the user sends direct
    /// input to the pane's PTY or closes the pane).
    ///
    /// Fast-paths with a single integer check when no approvals are pending so 120Hz typing
    /// incurs zero async or SQLite overhead.
    pub(crate) async fn supersede_for_pane(&self, pane_id: PaneId, reason: &str) {
        let now_ms = now_unix_u64();
        let transitions = {
            let mut inner = self.lock_broker();
            if !inner.state.has_pending_for_pane(pane_id) {
                return;
            }
            let candidates = inner.state.pending_ids_for_pane(pane_id);
            let mut out = Vec::with_capacity(candidates.len());
            for id in candidates {
                if inner.persisting.contains(&id) {
                    continue;
                }
                let Some(payload_sha256) = inner.state.get(id).map(|e| e.payload_sha256) else {
                    continue;
                };
                if let Some(resolution) = inner.state.supersede(id, Some(reason.to_owned()), now_ms)
                {
                    let waiter = inner.waiters.remove(&id);
                    out.push(PendingTransition {
                        approval_id: id,
                        payload_sha256,
                        resolution,
                        waiter,
                    });
                }
            }
            out
        };

        self.finish_superseded_transitions(transitions).await;
    }

    /// Supersedes every pending approval across all panes during graceful daemon shutdown.
    pub(crate) async fn shutdown_all_pending(&self) {
        let now_ms = now_unix_u64();
        let transitions = {
            let mut inner = self.lock_broker();
            let candidates = inner.state.all_pending_ids();
            let mut out = Vec::with_capacity(candidates.len());
            for id in candidates {
                if inner.persisting.contains(&id) {
                    continue;
                }
                let Some(payload_sha256) = inner.state.get(id).map(|e| e.payload_sha256) else {
                    continue;
                };
                if let Some(resolution) =
                    inner
                        .state
                        .supersede(id, Some("daemon shutting down".to_owned()), now_ms)
                {
                    let waiter = inner.waiters.remove(&id);
                    out.push(PendingTransition {
                        approval_id: id,
                        payload_sha256,
                        resolution,
                        waiter,
                    });
                }
            }
            out
        };

        self.finish_superseded_transitions(transitions).await;
    }

    async fn finish_superseded_transitions(&self, transitions: Vec<PendingTransition>) {
        for transition in transitions {
            if let Err(err) = self
                .store
                .resolve_approval_cas(
                    transition.approval_id.0,
                    transition.payload_sha256,
                    map_store_outcome(transition.resolution.outcome),
                    transition.resolution.reason.clone(),
                    transition.resolution.resolved_at_ms,
                )
                .await
            {
                tracing::warn!(
                    approval_id = %transition.approval_id,
                    error = %err,
                    "failed to persist superseded approval state"
                );
            }
            if let Some(tx) = transition.waiter {
                let _ = tx.send(transition.resolution.clone());
            }
            self.broadcast(DaemonMessage::ApprovalResolved {
                approval_id: transition.approval_id,
                applied: false,
                reason: transition.resolution.reason,
            });
        }
    }

    async fn sweep_expired_and_persist(&self) {
        let now_ms = now_unix_u64();
        let transitions = {
            let mut inner = self.lock_broker();
            if inner.state.pending_count() == 0 {
                return;
            }
            let candidates = inner.state.all_pending_ids();
            let mut out = Vec::new();
            for id in candidates {
                if inner.persisting.contains(&id) {
                    continue;
                }
                let Some((deadline_ms, payload_sha256)) = inner
                    .state
                    .get(id)
                    .map(|entry| (entry.deadline_ms, entry.payload_sha256))
                else {
                    continue;
                };
                if now_ms >= deadline_ms
                    && let Some(resolution) = inner.state.expire(
                        id,
                        Some("approval request timed out".to_owned()),
                        now_ms,
                    )
                {
                    let waiter = inner.waiters.remove(&id);
                    out.push(PendingTransition {
                        approval_id: id,
                        payload_sha256,
                        resolution,
                        waiter,
                    });
                }
            }
            out
        };

        self.finish_superseded_transitions(transitions).await;
    }

    /// Redacts, persists (`hook_events` + `timeline_events`), updates the in-memory
    /// [`TimelineRing`], and broadcasts an external or shell hook event.
    pub(crate) async fn emit_hook_event(&self, notice: HookEventNotice) -> Result<(), DaemonError> {
        let (hook_name, _) =
            redact_event_text(&self.redactor, &notice.hook_name, MAX_PROTOCOL_TAG_BYTES);
        if hook_name.trim().is_empty() {
            return Err(DaemonError::InvalidRequest("hook_name must not be empty"));
        }
        let (detail, _) =
            redact_event_text(&self.redactor, &notice.detail, MAX_PROTOCOL_TEXT_BYTES);
        let timestamp_ms = if notice.timestamp_ms == 0 {
            now_unix_u64()
        } else {
            notice.timestamp_ms
        };
        let pane_opt = (notice.pane_id.0 != 0).then_some(notice.pane_id);
        let (agent_kind, actor) = parse_hook_agent_and_actor(&hook_name);

        self.store
            .record_hook_event(NewHookEventRecord {
                pane_id: pane_opt.map(|id| id.0),
                agent_kind,
                hook_name: hook_name.clone(),
                detail: detail.clone(),
                exit_code: None,
                duration_ms: None,
                outcome: None,
                timestamp_ms,
            })
            .await?;

        let event_id = self.next_event_id("hook", timestamp_ms);
        self.store
            .insert_timeline_event(NewTimelineEventRecord {
                event_id: event_id.clone(),
                pane_id: pane_opt.map(|id| id.0),
                actor: map_store_actor(actor),
                kind: TimelineEventKind::Hook.as_str().to_owned(),
                title: hook_name.clone(),
                body: detail.clone(),
                diff_origin: None,
                diff_path: None,
                diff_additions: 0,
                diff_deletions: 0,
                timestamp_ms,
            })
            .await?;

        {
            let mut ring = self.lock_timeline();
            ring.push_redacted(
                &self.redactor,
                RawTimelineEvent {
                    event_id: &event_id,
                    pane_id: pane_opt,
                    actor,
                    kind: TimelineEventKind::Hook,
                    title: &hook_name,
                    body: &detail,
                    diff: None,
                    timestamp_ms,
                },
            );
        }

        self.broadcast(DaemonMessage::HookEventNotice(HookEventNotice {
            pane_id: notice.pane_id,
            hook_name,
            detail,
            timestamp_ms,
        }));

        Ok(())
    }

    /// Collects and deterministically merges all pending asks across P0..P3:
    /// - P0/P1: live pending CAS approvals (`ApprovalBrokerState`)
    /// - P2: read-only `mthop` v5 unanswered `needs_reply` asks (`MthopBridge`)
    /// - P3: workspace pending-decisions markdown files (`termoth-adapters::work_state`)
    pub(crate) async fn list_pending_asks(
        &self,
        active_pane_cwds: Vec<PathBuf>,
    ) -> Vec<PendingAskSummary> {
        self.sweep_expired_and_persist().await;

        let mut asks = {
            let inner = self.lock_broker();
            inner
                .state
                .pending_asks()
                .into_iter()
                .filter(|ask| {
                    ask.approval_id
                        .is_none_or(|id| !inner.persisting.contains(&id))
                })
                .collect::<Vec<_>>()
        };

        let mthop_snapshot = self.mthop.refresh_snapshot().await;
        asks.extend(mthop_snapshot.pending_asks);

        let decision_asks = self.collect_decision_asks(active_pane_cwds).await;
        asks.extend(decision_asks);

        // Rust's `sort_by_key` is a stable sort: preserves internal priority-tier ordering
        // (P0/P1 oldest-first, P2 overdue/deadline-first, P3 deterministic file/line order)
        // while strictly ordering P0Critical -> P1Approval -> P2Reply -> P3Decision.
        asks.sort_by_key(|ask| ask.priority);
        asks.truncate(MAX_PENDING_ASKS);
        asks
    }

    /// Returns a fresh read-only snapshot of discovered `mthop` v5 peers.
    pub(crate) async fn list_mthop_peers(&self) -> Vec<MthopPeerSummary> {
        let mut peers = self.mthop.refresh_snapshot().await.peers;
        peers.truncate(MAX_MTHOP_PEERS);
        peers
    }

    /// Merges bounded redacted timeline events from the in-memory [`TimelineRing`] and
    /// persistent SQLite store, deduplicating by `event_id` and returning chronological order.
    pub(crate) async fn list_timeline(
        &self,
        pane_id: Option<PaneId>,
        limit: u32,
    ) -> Result<Vec<TimelineEventSummary>, DaemonError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let bounded = usize::try_from(limit)
            .unwrap_or(MAX_TIMELINE_EVENTS)
            .min(MAX_TIMELINE_EVENTS);

        let stored = self
            .store
            .list_timeline_events(pane_id.map(|id| id.0), bounded)
            .await?;
        let in_mem = {
            let ring = self.lock_timeline();
            ring.summaries(pane_id, bounded)
        };

        let mut seen: HashSet<String> = HashSet::with_capacity(stored.len() + in_mem.len());
        let mut merged: Vec<TimelineEventSummary> = Vec::with_capacity(stored.len() + in_mem.len());

        for record in stored {
            let summary = timeline_record_to_summary(record);
            if summary.event_id.is_empty() || seen.insert(summary.event_id.clone()) {
                merged.push(summary);
            }
        }
        for summary in in_mem {
            if summary.event_id.is_empty() || seen.insert(summary.event_id.clone()) {
                merged.push(summary);
            }
        }

        merged.sort_by(|a, b| {
            a.timestamp_ms
                .cmp(&b.timestamp_ms)
                .then_with(|| a.event_id.cmp(&b.event_id))
        });

        if merged.len() > bounded {
            let drop_count = merged.len() - bounded;
            merged.drain(..drop_count);
        }

        Ok(merged)
    }

    async fn collect_decision_asks(
        &self,
        active_pane_cwds: Vec<PathBuf>,
    ) -> Vec<PendingAskSummary> {
        let mut roots = BTreeSet::new();
        for root in &self.workspace_roots {
            if root.is_absolute() {
                roots.insert(root.clone());
                if roots.len() >= MAX_DECISION_ROOTS {
                    break;
                }
            }
        }
        if roots.len() < MAX_DECISION_ROOTS {
            for cwd in active_pane_cwds {
                if cwd.is_absolute() {
                    roots.insert(cwd);
                    if roots.len() >= MAX_DECISION_ROOTS {
                        break;
                    }
                }
            }
        }
        if roots.is_empty() {
            return Vec::new();
        }

        let redactor = Arc::clone(&self.redactor);
        let now_ms = now_unix_u64();
        let root_list: Vec<PathBuf> = roots.into_iter().collect();

        tokio::task::spawn_blocking(move || {
            read_decision_files_from_roots(&root_list, now_ms, &redactor)
        })
        .await
        .unwrap_or_default()
    }

    fn next_event_id(&self, prefix: &str, timestamp_ms: u64) -> String {
        let seq = self.next_timeline_seq.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-{timestamp_ms}-{seq}")
    }

    async fn record_timeline_best_effort(&self, entry: TimelineEntryParams<'_>) {
        let event_id = self.next_event_id(entry.prefix, entry.timestamp_ms);
        let (safe_title, _) =
            redact_event_text(&self.redactor, entry.title, MAX_PROTOCOL_TEXT_BYTES);
        let (safe_body, _) = redact_event_text(&self.redactor, entry.body, MAX_PROTOCOL_TEXT_BYTES);
        {
            let mut ring = self.lock_timeline();
            ring.push_redacted(
                &self.redactor,
                RawTimelineEvent {
                    event_id: &event_id,
                    pane_id: entry.pane_id,
                    actor: entry.actor,
                    kind: entry.kind,
                    title: &safe_title,
                    body: &safe_body,
                    diff: None,
                    timestamp_ms: entry.timestamp_ms,
                },
            );
        }

        if let Err(err) = self
            .store
            .insert_timeline_event(NewTimelineEventRecord {
                event_id,
                pane_id: entry.pane_id.map(|id| id.0),
                actor: map_store_actor(entry.actor),
                kind: entry.kind.as_str().to_owned(),
                title: safe_title,
                body: safe_body,
                diff_origin: None,
                diff_path: None,
                diff_additions: 0,
                diff_deletions: 0,
                timestamp_ms: entry.timestamp_ms,
            })
            .await
        {
            tracing::warn!(error = %err, "failed to persist control-plane timeline event");
        }
    }
}

fn read_decision_files_from_roots(
    roots: &[PathBuf],
    now_ms: u64,
    redactor: &Redactor,
) -> Vec<PendingAskSummary> {
    let mut asks = Vec::new();
    let mut seen_ids = HashSet::new();

    for (root_idx, root) in roots.iter().enumerate() {
        for filename in DECISION_FILE_CANDIDATES {
            if asks.len() >= MAX_PENDING_ASKS {
                return asks;
            }
            let path = root.join(filename);
            match read_decisions_file(&path, now_ms, redactor) {
                Ok(entries) => {
                    for mut ask in entries {
                        if asks.len() >= MAX_PENDING_ASKS {
                            break;
                        }
                        if !seen_ids.insert(ask.ask_id.clone()) {
                            let disambiguated = format!("{}-r{root_idx}", ask.ask_id);
                            ask.ask_id =
                                truncate_utf8(&disambiguated, MAX_PROTOCOL_TAG_BYTES).to_owned();
                            seen_ids.insert(ask.ask_id.clone());
                        }
                        asks.push(ask);
                    }
                }
                Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    tracing::debug!(error = %err, "skipped unreadable pending decisions file");
                }
            }
        }
    }

    asks
}

fn normalize_approval_timeout_ms(requested_ms: u64) -> u64 {
    if requested_ms == 0 {
        DEFAULT_APPROVAL_TIMEOUT_MS
    } else {
        requested_ms.clamp(MIN_APPROVAL_TIMEOUT_MS, MAX_BROKER_APPROVAL_TIMEOUT_MS)
    }
}

const fn cas_reject_code(reason: CasRejectReason) -> &'static str {
    match reason {
        CasRejectReason::NotFound => "approval_not_found",
        CasRejectReason::DigestMismatch => "approval_digest_mismatch",
        CasRejectReason::AlreadyResolved(_) => "approval_already_resolved",
        CasRejectReason::Expired => "approval_expired",
    }
}

const fn map_store_risk_level(level: ApprovalRiskLevel) -> StoreApprovalRiskLevel {
    match level {
        ApprovalRiskLevel::Normal => StoreApprovalRiskLevel::Normal,
        ApprovalRiskLevel::Elevated => StoreApprovalRiskLevel::Elevated,
        ApprovalRiskLevel::Critical => StoreApprovalRiskLevel::Critical,
    }
}

const fn map_store_outcome(outcome: ApprovalOutcome) -> StoreApprovalOutcome {
    match outcome {
        ApprovalOutcome::Approved => StoreApprovalOutcome::Approved,
        ApprovalOutcome::Denied => StoreApprovalOutcome::Denied,
        ApprovalOutcome::Superseded => StoreApprovalOutcome::Superseded,
        ApprovalOutcome::TimedOut => StoreApprovalOutcome::TimedOut,
    }
}

const fn map_store_actor(actor: TimelineActor) -> StoreTimelineActor {
    match actor {
        TimelineActor::User => StoreTimelineActor::User,
        TimelineActor::Claude => StoreTimelineActor::Claude,
        TimelineActor::Codex => StoreTimelineActor::Codex,
        TimelineActor::Agy => StoreTimelineActor::Agy,
        TimelineActor::Subagent => StoreTimelineActor::Subagent,
        TimelineActor::Hook => StoreTimelineActor::Hook,
        TimelineActor::System => StoreTimelineActor::System,
    }
}

const fn map_protocol_actor(actor: StoreTimelineActor) -> TimelineActor {
    match actor {
        StoreTimelineActor::User => TimelineActor::User,
        StoreTimelineActor::Claude => TimelineActor::Claude,
        StoreTimelineActor::Codex => TimelineActor::Codex,
        StoreTimelineActor::Agy => TimelineActor::Agy,
        StoreTimelineActor::Subagent => TimelineActor::Subagent,
        StoreTimelineActor::Hook => TimelineActor::Hook,
        StoreTimelineActor::System => TimelineActor::System,
    }
}

const fn map_protocol_diff_origin(origin: StoreTimelineDiffOrigin) -> TimelineDiffOrigin {
    match origin {
        StoreTimelineDiffOrigin::ToolExact => TimelineDiffOrigin::ToolExact,
        StoreTimelineDiffOrigin::WorktreeDelta => TimelineDiffOrigin::WorktreeDelta,
    }
}

fn actor_from_agent_tag(tag: &str) -> TimelineActor {
    match tag.trim().to_ascii_lowercase().as_str() {
        "claude" => TimelineActor::Claude,
        "codex" => TimelineActor::Codex,
        "agy" => TimelineActor::Agy,
        "user" => TimelineActor::User,
        "subagent" => TimelineActor::Subagent,
        "system" => TimelineActor::System,
        _ => TimelineActor::Hook,
    }
}

fn parse_hook_agent_and_actor(hook_name: &str) -> (String, TimelineActor) {
    if let Some((prefix, _rest)) = hook_name.split_once(':') {
        let trimmed = prefix.trim();
        if !trimmed.is_empty() {
            return (trimmed.to_owned(), actor_from_agent_tag(trimmed));
        }
    }
    ("hook".to_owned(), TimelineActor::Hook)
}

fn timeline_record_to_summary(record: TimelineEventRecord) -> TimelineEventSummary {
    let summary_full = match (record.title.is_empty(), record.body.is_empty()) {
        (false, false) => format!("{}: {}", record.title, record.body),
        (false, true) => record.title,
        (true, false) => record.body,
        (true, true) => String::new(),
    };
    let summary = truncate_utf8(&summary_full, MAX_PROTOCOL_TEXT_BYTES).to_owned();
    let event_id = truncate_utf8(&record.event_id, MAX_PROTOCOL_TAG_BYTES).to_owned();
    let kind = truncate_utf8(&record.kind, MAX_PROTOCOL_TAG_BYTES).to_owned();

    TimelineEventSummary {
        event_id,
        pane_id: record.pane_id.map(PaneId),
        actor: map_protocol_actor(record.actor),
        kind,
        summary,
        diff_origin: record.diff_origin.map(map_protocol_diff_origin),
        timestamp_ms: record.timestamp_ms,
    }
}
