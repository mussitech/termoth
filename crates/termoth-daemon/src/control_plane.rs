use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::Duration;

use crate::approval_policy::{
    AskOrigin, Caller, LevelCell, Resolver, authorize, is_question, judgeable, rule_for,
};
use crate::offload::Offload;
use crate::project;
use crate::read_tools;
use termoth_adapters::{
    AdapterError, MthopBridge, MthopSession, MthopSnapshot, MthopWalWatcher, PackScan, counted,
    mthop_bus_state, notice_ask, read_decisions_file, scan_packs, validate_real_directory,
};
use termoth_protocol::{
    ApprovalDecider, ApprovalDecision, ApprovalDecisionRecord, ApprovalId, ApprovalLevel,
    ApprovalOutcome, ApprovalRiskLevel, AskContext, DaemonMessage, ExactCommand, HookDetail,
    HookEventNotice, HookEventSummary, HookHistory, HookHistoryEntry, HookHistoryQuery,
    MAX_HOOK_EVENTS, MAX_MTHOP_PEERS, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES,
    MAX_PROTOCOL_TEXT_BYTES, MAX_TIMELINE_EVENTS, MthopBusState, MthopPeerSummary, PackStatus,
    PackSummary, PaneId, PendingAskSummary, SubmitApprovalRequest, TimelineActor,
    TimelineDiffOrigin, TimelineEventSummary, ToolLabel,
};
use termoth_redact::{Redactor, RiskClassifier, strip_terminal_escapes_and_invisibles};
use termoth_store::{
    AgentTag, ApprovalOutcome as StoreApprovalOutcome, ApprovalRiskLevel as StoreApprovalRiskLevel,
    Decider, EventPrefix, HookEventQuery, HookEventRecord, HookPoint, HookSource,
    NewApprovalRecord, NewHookEventRecord, NewTimelineEventRecord, StoreError,
    TimelineActor as StoreTimelineActor, TimelineBody,
    TimelineDiffOrigin as StoreTimelineDiffOrigin, TimelineEventId, TimelineEventRecord,
    TimelineKind, TimelineLabel, ToolName,
};
use termoth_timeline::{
    ApprovalBrokerState, ApprovalResolution, ApprovalState, CasRejectReason, MAX_PENDING_APPROVALS,
    PendingApproval, RawTimelineEvent, TimelineError, TimelineEvent, TimelineEventKind,
    TimelineRing, truncate_utf8,
};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::task::JoinHandle;

use crate::DaemonError;
use crate::live_text::{LiveHookMeta, LiveHookText};
use crate::pane_actor::ClientId;
use crate::scan_monitor::{
    Claim, FIRST_SCAN_WAIT, SCAN_STALE_AFTER, ScanMonitor, ScanView, Waiting,
};
use crate::store_worker::{StoreHandle, now_unix_u64};
use crate::transport::{ClientOutbound, OutboundStatus};

/// Minimum accepted approval wait timeout enforced by `termothd` (1 second).
pub const MIN_APPROVAL_TIMEOUT_MS: u64 = 1_000;

/// Default approval wait timeout used when `SubmitApprovalRequest::timeout_ms == 0` (30 seconds).
pub const DEFAULT_APPROVAL_TIMEOUT_MS: u64 = 30_000;

/// Maximum approval wait timeout enforced by the `termothd` control-plane broker (5 minutes).
pub const MAX_BROKER_APPROVAL_TIMEOUT_MS: u64 = 300_000;

/// Maximum pre-redaction byte size accepted for individual control-plane text fields
/// (`SubmitApprovalRequest`, `ResolveApprovalWithReason::reason`, and `EmitHookEvent`).
///
/// Sits well above [`MAX_PROTOCOL_TEXT_BYTES`] (8 KiB) so secrets crossing the 8 KiB
/// truncation boundary are still redacted in full before truncation, while preventing
/// unbounded CPU scanning on multi-megabyte IPC inputs.
pub(crate) const MAX_CONTROL_PLANE_INPUT_BYTES: usize = 64 * 1024;

const MAX_DECISION_ROOTS: usize = 64;
/// A pane with this many scans still running starts no more.
const MAX_LEFT_SCANS: usize = 4;
/// Idle monitors kept for directories that were left, the most recently used first.
const MAX_LEFT_MONITORS: usize = MAX_DECISION_ROOTS;
/// A first scan running this long is said to be unread. Longer than a slow healthy one, shorter
/// than the app's polls, so the notice does not flash.
const NOTICE_AFTER: Duration = Duration::from_secs(2);
pub(crate) const MAX_BLOCKING_IO_CONCURRENCY: usize = 2;
const MAX_HOOK_LIST_PAYLOAD_BYTES: usize = 12 * 1024 * 1024;
const MTHOP_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MTHOP_WATCH_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

const DECISION_FILE_CANDIDATES: &[&str] = &[
    "decisoes-pendentes.md",
    "decisions-pending.md",
    "pending-decisions.md",
];

const ANSWERED_IN_PANE: &str = "superseded by direct terminal input";
const SHUTTING_DOWN: &str = "daemon shutting down";

/// Whether the agent shows its own question for this ask while its hook waits, so that the person
/// can answer it in the pane. Anything else, an unknown agent or event included, does not.
///
/// Claude Code does for `PermissionRequest`. Codex asks only after its hook returned, and
/// Antigravity has no such event.
fn asks_in_the_pane(agent_kind: &str, hook_event: &str) -> bool {
    agent_kind == "claude" && hook_event == "PermissionRequest"
}

/// How an ask ends when no person answered it and the daemon can no longer wait, as its pane or
/// the daemon itself goes. `Superseded` has the hook print `{}`, which may let the tool of a still
/// living agent run, so only an ask the agent also shows gets it. Every other is refused.
fn unanswered_outcome(agent_kind: &str, hook_event: &str) -> ApprovalOutcome {
    if asks_in_the_pane(agent_kind, hook_event) {
        ApprovalOutcome::Superseded
    } else {
        ApprovalOutcome::Denied
    }
}

fn unanswered(
    ask: Option<&PendingApproval>,
    reason: &str,
    resolved_at_ms: u64,
) -> ApprovalResolution {
    ApprovalResolution {
        outcome: ask.map_or(ApprovalOutcome::Denied, |ask| {
            unanswered_outcome(&ask.agent_kind, &ask.hook_event)
        }),
        reason: Some(reason.to_owned()),
        resolved_at_ms,
    }
}

/// The answer to a submission the shutdown overtakes before it is an approval with an id.
pub(crate) fn refused_at_shutdown(agent_kind: &str, hook_event: &str) -> DaemonMessage {
    DaemonMessage::ApprovalSubmissionOutcome {
        approval_id: ApprovalId(0),
        outcome: unanswered_outcome(agent_kind, hook_event),
        reason: Some(SHUTTING_DOWN.to_owned()),
    }
}

const CAS_RECONCILED_REASON: &str = "approval state reconciled after store CAS conflict";
const NOT_DELIVERED_REASON: &str = "approval requester already timed out or disconnected";

/// Longest the shutdown spends saving the refusals of all pending approvals, the wait for the
/// writes already queued included. Just under the database's busy timeout: saving starts after
/// that wait and goes one write at a time, so it never puts a second write behind a stuck one.
const SHUTDOWN_SAVE_TIMEOUT: Duration = Duration::from_millis(4_500);

/// How long after shutdown starts an unanswered submission is given up. Shorter than the time
/// connections get to drain.
const SHUTDOWN_ANSWER_GRACE: Duration = Duration::from_secs(1);

/// Where a committed decision stands with its requester.
enum Handoff {
    /// Nothing left to send: whether it reached the requester's channel.
    Settled(bool),
    /// An approval, still to be sent.
    Unsent(oneshot::Sender<ApprovalResolution>),
}

struct BrokerInner {
    state: ApprovalBrokerState,
    persisting: HashSet<ApprovalId>,
    resolving: HashSet<ApprovalId>,
    /// Approvals a person is approving and whose non-delivery nothing has recorded yet.
    approving: HashSet<ApprovalId>,
    /// Panes closing or gone: none of their asks may be approved any more. Kept for the run, as
    /// an ask whose save failed stays pending, and no pane id is given out twice.
    closing: HashSet<PaneId>,
    expired_while_resolving: HashSet<ApprovalId>,
    superseded_during_persist: HashMap<ApprovalId, String>,
    /// Refusals the shutdown has still to save: claimed, and no task is writing them.
    to_save: Vec<ApprovalId>,
    /// Unredacted commands of open approvals: memory only, dropped with their submission. No entry
    /// means the command may no longer be asked for; `None` means the hook sent none.
    exact: HashMap<ApprovalId, Option<ExactCommand>>,
    /// Who asked and under which level, kept as long as [`Self::exact`].
    origins: HashMap<ApprovalId, AskOrigin>,
    waiters: HashMap<ApprovalId, oneshot::Sender<ApprovalResolution>>,
    shutting_down: bool,
}

impl BrokerInner {
    /// Commits a person's saved decision. A refusal is sent under the same lock, so a requester
    /// that gives up afterwards still gets it. An approval is sent once the lock is released, and
    /// one that gave up by then does not get it.
    fn commit_decision(
        &mut self,
        approval_id: ApprovalId,
        resolution: &ApprovalResolution,
    ) -> Handoff {
        self.resolving.remove(&approval_id);
        let expired = self.expired_while_resolving.remove(&approval_id);
        self.state.commit_resolved(approval_id, resolution.clone());
        match self.waiters.remove(&approval_id) {
            Some(waiter) if !expired => {
                if resolution.outcome == ApprovalOutcome::Approved {
                    Handoff::Unsent(waiter)
                } else {
                    Handoff::Settled(waiter.send(resolution.clone()).is_ok())
                }
            }
            _ => Handoff::Settled(false),
        }
    }

    /// Claims the expiry of an approval its requester no longer waits for. `None` when there is
    /// nothing for this caller to save.
    fn claim_expiry(&mut self, approval_id: ApprovalId) -> Option<[u8; 32]> {
        if self.persisting.contains(&approval_id) {
            return None;
        }
        if self.resolving.contains(&approval_id) {
            // Another task is mid-SQLite-CAS resolution: mark `expired_while_resolving`
            // and remove the waiter, so the resolving task either reports `applied: false`
            // on `Ok(true)` or spawns bounded cleanup on `Err`/cancellation.
            self.expired_while_resolving.insert(approval_id);
            self.waiters.remove(&approval_id);
            return None;
        }
        let entry = self.state.get(approval_id)?;
        if !matches!(entry.state, ApprovalState::Pending) {
            return None;
        }
        let digest = entry.payload_sha256;
        self.resolving.insert(approval_id);
        Some(digest)
    }

    /// Releases the claim of a transition that was not saved, and says whether its expiry is
    /// still to be written. At shutdown the claim stays, so it cannot be decided any more.
    fn release_unsaved(&mut self, approval_id: ApprovalId) -> bool {
        self.approving.remove(&approval_id);
        if self.shutting_down {
            return false;
        }
        self.resolving.remove(&approval_id);
        self.expired_while_resolving.remove(&approval_id)
    }

    /// [`Self::release_unsaved`] for a claim of a batch: at shutdown it is also refused at once
    /// and left for the shutdown to save.
    fn release_batch_claim(&mut self, approval_id: ApprovalId) -> bool {
        if self.shutting_down {
            self.refuse_claimed(approval_id);
        }
        self.release_unsaved(approval_id)
    }

    /// Tells the requester of a claimed approval that the daemon refuses it.
    fn refuse_claimed(&mut self, approval_id: ApprovalId) {
        self.to_save.push(approval_id);
        let refusal = unanswered(self.state.get(approval_id), SHUTTING_DOWN, now_unix_u64());
        if let Some(waiter) = self.waiters.remove(&approval_id) {
            let _ = waiter.send(refusal);
        }
    }
}

type DecisionReader = dyn Fn(&Path, &Redactor) -> Vec<PendingAskSummary> + Send + Sync;

/// What one directory has to show, if anything yet.
type DecisionResult = Option<Arc<Vec<PendingAskSummary>>>;
/// A directory worth waiting for, by its position in the roots.
type DecisionWait = (usize, Waiting<Vec<PendingAskSummary>>);
type DecisionMonitor = ScanMonitor<Vec<PendingAskSummary>>;
/// One directory's turn in a request, with the scan to start if one is due.
type DecisionTurn = (
    DecisionMonitor,
    ScanView<Vec<PendingAskSummary>>,
    Option<Claim<Vec<PendingAskSummary>>>,
);
/// `Err` for a directory where no scan may start and none is running, with what it has to show.
type Admitted = Result<DecisionTurn, DecisionResult>;

/// What one request found when it started the scans.
struct Started {
    results: Vec<DecisionResult>,
    waits: Vec<DecisionWait>,
    /// Directories that are skipped, stuck or failed.
    unread: usize,
}

/// A live pane and its directory.
type PaneCwd = (PaneId, PathBuf);

#[derive(Default)]
struct Scanned {
    monitor: DecisionMonitor,
    /// The panes charged with the latest scan.
    owners: Vec<PaneId>,
    /// The last request that had the directory among its roots.
    seen: u64,
}

#[derive(Default)]
struct Book {
    monitors: HashMap<PathBuf, Scanned>,
    request: u64,
}

/// The built-in decision files, scanned in the background one directory at a time each, so a
/// directory that never answers hides only its own asks and costs only one thread. Pane output
/// can name any directory, so the threads are bounded: a pane is charged with at most
/// [`MAX_LEFT_SCANS`] running scans, its current directory's included, and each workspace root
/// adds at most one. Panes that have closed keep theirs until the read returns. See
/// [`DecisionScans::admit`].
struct DecisionScans {
    book: StdMutex<Book>,
    read: Arc<DecisionReader>,
    /// Configured roots, scanned whatever panes are in them.
    workspace_roots: Vec<PathBuf>,
}

impl DecisionScans {
    fn new(workspace_roots: Vec<PathBuf>) -> Self {
        Self {
            book: StdMutex::default(),
            read: Arc::new(read_decision_files),
            workspace_roots,
        }
    }

    /// The asks of the last finished scan of each root, starting the next scans. Only roots
    /// with nothing to show are waited for, all within one [`FIRST_SCAN_WAIT`]. Ids are made
    /// unique across roots, in root order.
    async fn collect(
        &self,
        roots: &[PathBuf],
        panes: &[PaneCwd],
        redactor: &Arc<Redactor>,
        now_ms: u64,
    ) -> Vec<PendingAskSummary> {
        let deadline = tokio::time::Instant::now() + FIRST_SCAN_WAIT;
        let Started {
            mut results,
            mut waits,
            unread,
        } = self.start(roots, panes, redactor);
        // Running out of time is expected: what is not there yet shows in a later reply.
        let _ = tokio::time::timeout_at(deadline, async {
            for (_, waiting) in &mut waits {
                waiting.ended().await;
            }
        })
        .await;
        for (root_idx, waiting) in waits {
            if let Some(result) = results.get_mut(root_idx) {
                *result = waiting.result(SCAN_STALE_AFTER);
            }
        }

        let mut asks = Vec::new();
        if unread > 0 {
            // First, so that a full list cuts other decisions before it.
            asks.push(notice_ask(
                "decisions",
                format!("Pending decisions: {} not read", counted(unread, "folder")),
                "Their decisions show once the folders answer again.",
                now_ms,
            ));
        }
        let mut seen_ids = HashSet::new();
        for (root_idx, found) in results.iter().enumerate() {
            let Some(found) = found else {
                continue;
            };
            let room = MAX_PENDING_ASKS.saturating_sub(asks.len());
            for found in found.iter().take(room) {
                let mut ask = found.clone();
                ask.created_at_ms = now_ms;
                if !seen_ids.insert(ask.ask_id.clone()) {
                    let disambiguated = format!("{}-r{root_idx}", ask.ask_id);
                    ask.ask_id = truncate_utf8(&disambiguated, MAX_PROTOCOL_TAG_BYTES).to_owned();
                    seen_ids.insert(ask.ask_id.clone());
                }
                asks.push(ask);
            }
        }
        asks
    }

    /// Starts the due scans. The book is not locked while threads are created.
    fn start(&self, roots: &[PathBuf], panes: &[PaneCwd], redactor: &Arc<Redactor>) -> Started {
        let mut started = Started {
            results: vec![None; roots.len()],
            waits: Vec::new(),
            unread: 0,
        };
        let turns = self.admit(roots, panes);
        for (root_idx, (turn, result)) in turns.into_iter().zip(&mut started.results).enumerate() {
            let (monitor, mut view, claim) = match turn {
                Ok(turn) => turn,
                Err(old) => {
                    *result = old;
                    started.unread += 1;
                    continue;
                }
            };
            if let Some(claim) = claim {
                let read = Arc::clone(&self.read);
                let redactor = Arc::clone(redactor);
                view = claim.start("termoth-decision-scan", view, move |roots, before| {
                    // Not kept for as long as a read that never returns.
                    drop(before);
                    roots
                        .iter()
                        .flat_map(|root| read(root, &redactor))
                        .collect()
                });
            }
            match view {
                ScanView::Ready(found) => *result = Some(found),
                ScanView::Pending(Some(waiting)) => started.waits.push((root_idx, waiting)),
                // Not waited for twice, and said once it is clearly not just slow.
                ScanView::Pending(None) => {
                    started.unread += usize::from(monitor.is_overdue(NOTICE_AFTER));
                }
                ScanView::Stuck | ScanView::Failed => started.unread += 1,
            }
        }
        started
    }

    /// The turn of each root.
    ///
    /// A scan starts in a workspace root, or where there is a pane with fewer than
    /// [`MAX_LEFT_SCANS`] running scans charged to it, and is charged to those panes. While
    /// a pane stays where it is, only a request that saw it elsewhere can add to its count, so
    /// a directory it was let into normally goes on being scanned. Each scan is marked as running and charged under the one lock, so
    /// concurrent requests cannot pass the limit together.
    fn admit(&self, roots: &[PathBuf], panes: &[PaneCwd]) -> Vec<Admitted> {
        let mut book = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Book { monitors, request } = &mut *book;
        *request += 1;
        let request = *request;
        for scanned in monitors.values() {
            scanned.monitor.drop_stale(SCAN_STALE_AFTER);
        }
        for root in roots {
            if let Some(scanned) = monitors.get_mut(root) {
                scanned.seen = request;
            }
        }
        let mut idle: Vec<(u64, PathBuf)> = monitors
            .iter()
            .filter(|(_, scanned)| scanned.seen != request && !scanned.monitor.is_in_use())
            .map(|(root, scanned)| (scanned.seen, root.clone()))
            .collect();
        idle.sort_unstable_by(|a, b| b.cmp(a));
        for (_, root) in idle.into_iter().skip(MAX_LEFT_MONITORS) {
            monitors.remove(&root);
        }

        roots
            .iter()
            .map(|root| {
                let under_limit: Vec<PaneId> = panes
                    .iter()
                    .filter(|(_, cwd)| cwd == root)
                    .map(|(pane, _)| *pane)
                    .filter(|pane| {
                        let running = monitors.values().filter(|scanned| {
                            scanned.owners.contains(pane)
                                && scanned.monitor.is_overdue(Duration::ZERO)
                        });
                        running.count() < MAX_LEFT_SCANS
                    })
                    .collect();
                let may_start = !under_limit.is_empty() || self.workspace_roots.contains(root);
                if !may_start && !monitors.contains_key(root) {
                    return Err(None);
                }
                let scanned = monitors.entry(root.clone()).or_default();
                scanned.seen = request;
                let monitor = scanned.monitor.clone();
                let (view, claim, running) = monitor.claim(
                    vec![root.clone()],
                    may_start,
                    Duration::ZERO,
                    SCAN_STALE_AFTER,
                );
                if claim.is_some() {
                    scanned.owners = under_limit;
                }
                if !may_start && !running {
                    return Err(match view {
                        ScanView::Ready(old) => Some(old),
                        _ => None,
                    });
                }
                Ok((monitor, view, claim))
            })
            .collect()
    }
}

struct MthopReader {
    db_path: Option<PathBuf>,
    redactor: Arc<Redactor>,
    bridge: StdMutex<Option<MthopBridge>>,
    cached_snapshot: StdMutex<Option<MthopSnapshot>>,
    bus_state: StdMutex<MthopBusState>,
    refresh_slots: Arc<Semaphore>,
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
            bus_state: StdMutex::new(MthopBusState::Unreadable),
            refresh_slots: Arc::new(Semaphore::new(MAX_BLOCKING_IO_CONCURRENCY)),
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
                Ok(snapshot) => return self.ready(snapshot),
                Err(err) => {
                    *bridge_guard = None;
                    if matches!(mthop_bus_state(&err), MthopBusState::Unreadable) {
                        // Rotated or replaced file, or a transient error: re-open below.
                        tracing::debug!(error = %err, "mthop snapshot failed; re-opening read-only bridge");
                    } else {
                        return self.failed(now_ms, &err);
                    }
                }
            }
        }

        match MthopBridge::open(db_path) {
            Ok(bridge) => match bridge.snapshot(now_ms, &self.redactor) {
                Ok(snapshot) => {
                    *bridge_guard = Some(bridge);
                    self.ready(snapshot)
                }
                Err(err) => self.failed(now_ms, &err),
            },
            Err(err) => self.failed(now_ms, &err),
        }
    }

    fn ready(&self, snapshot: MthopSnapshot) -> MthopSnapshot {
        self.set_bus_state(MthopBusState::Ready);
        self.store_cached(&snapshot);
        snapshot
    }

    fn failed(&self, now_ms: u64, err: &AdapterError) -> MthopSnapshot {
        let state = mthop_bus_state(err);
        if let MthopBusState::UnsupportedVersion { found, expected } = state {
            tracing::warn!(
                found,
                expected,
                "mthop bus.db schema version mismatch; returning empty read-only snapshot"
            );
        } else {
            tracing::debug!(error = %err, "mthop read-only snapshot skipped");
        }
        self.set_bus_state(state);
        let empty = empty_mthop_snapshot(now_ms);
        self.store_cached(&empty);
        empty
    }

    fn set_bus_state(&self, state: MthopBusState) {
        *self
            .bus_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
    }

    async fn refresh_state(self: &Arc<Self>) -> MthopBusState {
        self.refresh_snapshot().await;
        *self
            .bus_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn refresh_snapshot(self: &Arc<Self>) -> MthopSnapshot {
        if self.db_path.is_none() {
            return empty_mthop_snapshot(now_unix_u64());
        }
        let Ok(permit) = Arc::clone(&self.refresh_slots).acquire_owned().await else {
            return self.cached_or_empty();
        };
        let reader = Arc::clone(self);
        match tokio::task::spawn_blocking(move || {
            let _permit = permit;
            reader.refresh_blocking()
        })
        .await
        {
            Ok(snapshot) => snapshot,
            Err(_) => self.cached_or_empty(),
        }
    }

    fn cached_or_empty(&self) -> MthopSnapshot {
        self.cached_snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| empty_mthop_snapshot(now_unix_u64()))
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
        sessions: Vec::new(),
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
    control_plane: Arc<ControlPlane>,
    approval_id: ApprovalId,
    pane_id: Option<PaneId>,
    payload_sha256: [u8; 32],
    armed: bool,
}

impl Drop for SubmitDropGuard {
    fn drop(&mut self) {
        // The submission ends here however it ended, and the exact command with it.
        self.control_plane
            .lock_broker()
            .exact
            .remove(&self.approval_id);
        if !self.armed {
            return;
        }
        enum CleanupAction {
            None,
            BestEffortStoreExpire,
            ExpirePending,
            RecordNotDelivered,
        }

        let action = {
            let mut inner = self.control_plane.lock_broker();
            if inner.persisting.remove(&self.approval_id) {
                inner.superseded_during_persist.remove(&self.approval_id);
                inner.expired_while_resolving.remove(&self.approval_id);
                inner.waiters.remove(&self.approval_id);
                inner.state.rollback_pending(self.approval_id);
                CleanupAction::BestEffortStoreExpire
            } else {
                inner.waiters.remove(&self.approval_id);
                let still_pending = inner
                    .state
                    .get(self.approval_id)
                    .is_some_and(|entry| matches!(entry.state, ApprovalState::Pending));
                if still_pending {
                    if inner.resolving.contains(&self.approval_id) {
                        inner.expired_while_resolving.insert(self.approval_id);
                        CleanupAction::RecordNotDelivered
                    } else {
                        CleanupAction::ExpirePending
                    }
                } else {
                    CleanupAction::None
                }
            }
        };

        match action {
            CleanupAction::None => {}
            CleanupAction::RecordNotDelivered => {
                self.control_plane.record_undelivered(self.approval_id);
            }
            CleanupAction::BestEffortStoreExpire => {
                if let Ok(handle) = tokio::runtime::Handle::try_current()
                    && let Ok(permit) =
                        Arc::clone(&self.control_plane.cleanup_slots).try_acquire_owned()
                {
                    let store = self.control_plane.store.clone();
                    let approval_id = self.approval_id;
                    let digest = self.payload_sha256;
                    let now_ms = now_unix_u64();
                    let control_plane = Arc::clone(&self.control_plane);
                    // Pane ids start at 1: zero stands for a request without a pane.
                    let pane_id = self.pane_id.unwrap_or(PaneId(0));
                    handle.spawn(async move {
                        let _permit = permit;
                        let resolved = store
                            .resolve_approval_cas(
                                approval_id.0,
                                digest,
                                StoreApprovalOutcome::TimedOut,
                                now_ms,
                            )
                            .await;
                        // The request is already rolled back: nothing retries this write.
                        match resolved {
                            // An approval event was recorded: tell the clients to read the
                            // history again. Not as a resolution, which a client would report
                            // to a person who was never asked.
                            Ok(true) => control_plane.broadcast(DaemonMessage::HookEventNotice(
                                HookEventNotice {
                                    pane_id,
                                    hook_name: String::new(),
                                    detail: String::new(),
                                    timestamp_ms: now_ms,
                                },
                            )),
                            Ok(false) => {}
                            Err(_) => store.forget_wait(approval_id.0),
                        }
                    });
                } else {
                    self.control_plane.store.forget_wait(self.approval_id.0);
                }
            }
            CleanupAction::ExpirePending => {
                self.control_plane
                    .spawn_expire_cleanup(self.approval_id, "approval request cancelled");
            }
        }
    }
}

struct ResolvingGuard<'a> {
    control_plane: &'a Arc<ControlPlane>,
    approval_id: ApprovalId,
    armed: bool,
}

impl Drop for ResolvingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let needs_expire = {
                let mut inner = self.control_plane.lock_broker();
                inner.release_unsaved(self.approval_id)
            };
            if needs_expire {
                self.control_plane.spawn_expire_cleanup(
                    self.approval_id,
                    "approval expired during cancelled resolution",
                );
            }
        }
    }
}

struct ResolvingBatchGuard<'a> {
    control_plane: &'a Arc<ControlPlane>,
    remaining: HashSet<ApprovalId>,
}

impl Drop for ResolvingBatchGuard<'_> {
    fn drop(&mut self) {
        if !self.remaining.is_empty() {
            let mut expired_ids = Vec::new();
            {
                let mut inner = self.control_plane.lock_broker();
                for id in self.remaining.drain() {
                    if inner.release_batch_claim(id) {
                        expired_ids.push(id);
                    }
                }
            }
            for id in expired_ids {
                self.control_plane
                    .spawn_expire_cleanup(id, "approval expired during cancelled transition");
            }
        }
    }
}

/// Reconciles in-memory broker state when SQLite CAS returns `Ok(false)` for an already-persisted
/// approval (meaning SQLite already resolved or removed the row). Transitions the entry out of
/// `Pending` to `Superseded`, drops any remaining waiter fail-closed, and decrements
/// `pending_count`.
fn reconcile_cas_false(
    inner: &mut BrokerInner,
    approval_id: ApprovalId,
    resolved_at_ms: u64,
) -> bool {
    inner.resolving.remove(&approval_id);
    inner.approving.remove(&approval_id);
    inner.expired_while_resolving.remove(&approval_id);
    let waiter = inner.waiters.remove(&approval_id);
    drop(waiter);
    inner.state.commit_resolved(
        approval_id,
        ApprovalResolution {
            outcome: ApprovalOutcome::Superseded,
            reason: Some(CAS_RECONCILED_REASON.to_owned()),
            resolved_at_ms,
        },
    )
}

/// Formats an IPC-safe error message without echoing raw local filesystem paths or terminal
/// escape sequences.
#[must_use]
pub fn sanitize_ipc_error_message(err: &DaemonError) -> String {
    match err {
        DaemonError::Io(io_err) => format!("IPC I/O error ({:?})", io_err.kind()),
        DaemonError::Pty(_) => "PTY session error".to_owned(),
        DaemonError::AlreadyRunning(_) => {
            "another termothd instance already owns the IPC endpoint".to_owned()
        }
        DaemonError::DatabaseInUse(_) => {
            "another termothd instance already owns the database".to_owned()
        }
        DaemonError::UnsafeLockFile { lock, reason, .. } => {
            format!("unsafe {lock} lock file: {reason}")
        }
        DaemonError::LockFailed { lock, source, .. } => {
            format!("cannot use the {lock} lock file ({:?})", source.kind())
        }
        DaemonError::ListenFailed { source, .. } => {
            format!("failed to listen on the IPC endpoint ({:?})", source.kind())
        }
        DaemonError::InvalidEndpoint { reason, .. } => format!("invalid IPC endpoint: {reason}"),
        DaemonError::Store(store_err) => match store_err {
            StoreError::Io { source, .. } => {
                format!("state store I/O error ({:?})", source.kind())
            }
            StoreError::UnsafePath { reason, .. } => {
                format!("unsafe state store path: {reason}")
            }
            StoreError::InsecurePermissions { mode, expected, .. } => {
                format!(
                    "insecure state store permissions {mode:#05o} (expected owner-only {expected:#05o})"
                )
            }
            StoreError::Sqlite(_) => "state store database error".to_owned(),
            other => strip_terminal_escapes_and_invisibles(&other.to_string(), true),
        },
        DaemonError::UnsafeSocketPath { reason, .. } => {
            format!("unsafe IPC socket path: {reason}")
        }
        DaemonError::InsecurePermissions { mode, expected, .. } => {
            format!("insecure IPC permissions {mode:#05o} (expected owner-only {expected:#05o})")
        }
        other => strip_terminal_escapes_and_invisibles(&other.to_string(), true),
    }
}

/// Outcome returned by [`ControlPlane::resolve_approval`] indicating whether the committed
/// decision was actually delivered to a live waiting requester.
#[derive(Debug)]
pub(crate) struct ResolvedApproval {
    pub(crate) applied: bool,
    pub(crate) reason: Option<String>,
}

/// Typed control-plane rejection returned by [`ControlPlane::resolve_approval`].
#[derive(Debug)]
pub(crate) enum ResolveFailure {
    InvalidRequest(&'static str),
    Cas(CasRejectReason),
    CasConflict,
    PaneClosing,
    /// The level, or who is calling, does not allow it. The ask keeps waiting.
    Refused(&'static str),
    Store(DaemonError),
}

impl ResolveFailure {
    pub(crate) fn into_error_message(self) -> DaemonMessage {
        match self {
            Self::InvalidRequest(msg) => DaemonMessage::Error {
                code: "invalid_request".to_owned(),
                message: msg.to_owned(),
            },
            Self::Cas(reason) => DaemonMessage::Error {
                code: cas_reject_code(reason).to_owned(),
                message: reason.to_string(),
            },
            Self::CasConflict => DaemonMessage::Error {
                code: "approval_cas_conflict".to_owned(),
                message: "approval compare-and-swap update did not match a pending record"
                    .to_owned(),
            },
            Self::PaneClosing => DaemonMessage::Error {
                code: "pane_closing".to_owned(),
                message: "the terminal of this approval is closing".to_owned(),
            },
            Self::Refused(why) => DaemonMessage::Error {
                code: "approval_refused".to_owned(),
                message: why.to_owned(),
            },
            Self::Store(err) => DaemonMessage::Error {
                code: "store_error".to_owned(),
                message: sanitize_ipc_error_message(&err),
            },
        }
    }
}

struct ClaimedTransition {
    approval_id: ApprovalId,
    payload_sha256: [u8; 32],
    resolution: ApprovalResolution,
}

struct TimelineEntryParams<'a> {
    prefix: EventPrefix,
    stored_body: TimelineBody,
    pane_id: Option<PaneId>,
    actor: TimelineActor,
    title: &'a str,
    body: &'a str,
    timestamp_ms: u64,
}

/// Daemon control-plane coordinator owning the CAS approval broker, timeline ring,
/// read-only `mthop` v5 snapshot reader, workspace pending-decisions aggregator,
/// and connected-client event broadcaster.
pub(crate) struct ControlPlane {
    level: LevelCell,
    /// Wakes the connections that are told the level.
    level_told: watch::Sender<ApprovalLevel>,
    /// Looks up the paths a reading tool names, off the async runtime.
    read_probes: Offload,
    store: StoreHandle,
    redactor: Arc<Redactor>,
    risk_classifier: Arc<RiskClassifier>,
    submit_lock: Arc<AsyncMutex<()>>,
    /// Set once the daemon has started to shut down.
    stopping: watch::Sender<bool>,
    pending_slots: Arc<Semaphore>,
    cleanup_slots: Arc<Semaphore>,
    decision_scans: DecisionScans,
    broker: Arc<StdMutex<BrokerInner>>,
    timeline: Arc<StdMutex<TimelineRing>>,
    next_timeline_seq: AtomicU64,
    clients: Arc<StdMutex<HashMap<ClientId, ClientOutbound>>>,
    mthop: Arc<MthopReader>,
    workspace_roots: Vec<PathBuf>,
    packs_dir: Option<PathBuf>,
    pack_scan_interval: Duration,
    pack_monitor: ScanMonitor<PackScan>,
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
        let risk_classifier = Arc::new(RiskClassifier::new()?);
        let mut broker_state = ApprovalBrokerState::with_shared_engines(
            Arc::clone(&redactor),
            Arc::clone(&risk_classifier),
        );
        let next_id = store.initial_max_approval_id().saturating_add(1);
        broker_state.seed_next_approval_id(next_id);

        let mthop = Arc::new(MthopReader::new(mthop_db_path, Arc::clone(&redactor)));

        // Marks the ids of this run's timeline events. Never zero, which older ids have.
        let run = (crate::server::random_instance_id() >> 32) | 1;

        Ok(Self {
            store,
            redactor,
            risk_classifier,
            submit_lock: Arc::new(AsyncMutex::new(())),
            level: LevelCell::default(),
            level_told: watch::Sender::new(LevelCell::default().get()),
            read_probes: read_tools::probes(),
            stopping: watch::Sender::new(false),
            pending_slots: Arc::new(Semaphore::new(MAX_PENDING_APPROVALS)),
            cleanup_slots: Arc::new(Semaphore::new(MAX_PENDING_APPROVALS)),
            decision_scans: DecisionScans::new(workspace_roots.clone()),
            broker: Arc::new(StdMutex::new(BrokerInner {
                state: broker_state,
                persisting: HashSet::new(),
                resolving: HashSet::new(),
                approving: HashSet::new(),
                closing: HashSet::new(),
                expired_while_resolving: HashSet::new(),
                superseded_during_persist: HashMap::new(),
                to_save: Vec::new(),
                exact: HashMap::new(),
                origins: HashMap::new(),
                waiters: HashMap::new(),
                shutting_down: false,
            })),
            timeline: Arc::new(StdMutex::new(TimelineRing::new())),
            next_timeline_seq: AtomicU64::new(run << 32 | 1),
            clients: Arc::new(StdMutex::new(HashMap::new())),
            mthop,
            workspace_roots,
            packs_dir: None,
            pack_scan_interval: Duration::ZERO,
            pack_monitor: ScanMonitor::default(),
        })
    }

    /// Reads workflow packs from `packs_dir`, at most once per `scan_interval`.
    pub(crate) fn with_packs(
        mut self,
        packs_dir: Option<PathBuf>,
        scan_interval: Duration,
    ) -> Self {
        self.packs_dir = packs_dir;
        self.pack_scan_interval = scan_interval;
        self
    }

    fn spawn_expire_cleanup(self: &Arc<Self>, approval_id: ApprovalId, reason: &'static str) {
        if let Ok(handle) = tokio::runtime::Handle::try_current()
            && let Ok(permit) = Arc::clone(&self.cleanup_slots).try_acquire_owned()
        {
            let cp = Arc::clone(self);
            handle.spawn(async move {
                let _permit = permit;
                cp.expire_pending_approval(approval_id, reason).await;
            });
        }
    }

    /// Attempts to acquire one global pending-approval slot without waiting so callers fail fast
    /// before spawning a wait task or contending on `submit_lock`.
    pub(crate) fn try_acquire_pending_slot(&self) -> Result<OwnedSemaphorePermit, DaemonError> {
        Arc::clone(&self.pending_slots)
            .try_acquire_owned()
            .map_err(|_| DaemonError::LimitExceeded("maximum pending approval capacity reached"))
    }

    fn lock_broker(&self) -> MutexGuard<'_, BrokerInner> {
        self.broker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// From now on no ask of `pane_id` is approved.
    pub(crate) fn refuse_approvals_for(&self, pane_id: PaneId) {
        self.lock_broker().closing.insert(pane_id);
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
        _pending_permit: OwnedSemaphorePermit,
        hook_detail: Option<HookDetail>,
        // The command and the folder as the hook read them, held in memory only.
        (exact, context): (Option<ExactCommand>, Option<AskContext>),
        // Where the asking hook runs, and whether a pane is gone.
        (asker, pane_gone): (Caller, impl Fn(PaneId) -> bool + Send),
    ) -> DaemonMessage {
        if *disconnect_rx.borrow() {
            return DaemonMessage::Error {
                code: "client_disconnected".to_owned(),
                message: "approval requester disconnected".to_owned(),
            };
        }
        if request.pane_id == Some(PaneId(0)) {
            return DaemonMessage::Error {
                code: "invalid_request".to_owned(),
                message: "approval pane_id must not be zero".to_owned(),
            };
        }
        if request.payload_sha256 == [0u8; 32] {
            return DaemonMessage::Error {
                code: "invalid_request".to_owned(),
                message: "approval payload_sha256 must not be all zeros".to_owned(),
            };
        }
        if request.agent_kind.len() > MAX_CONTROL_PLANE_INPUT_BYTES
            || request.hook_event.len() > MAX_CONTROL_PLANE_INPUT_BYTES
            || request.summary.len() > MAX_CONTROL_PLANE_INPUT_BYTES
            || request.redacted_command.len() > MAX_CONTROL_PLANE_INPUT_BYTES
            || request.reason.len() > MAX_CONTROL_PLANE_INPUT_BYTES
        {
            return DaemonMessage::Error {
                code: "invalid_request".to_owned(),
                message: "approval request text field exceeds maximum input size".to_owned(),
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

        let hook_detail = sanitize_hook_detail(&self.redactor, hook_detail);
        let exact = exact.and_then(ExactCommand::bounded);
        let tool = hook_detail.tool.as_deref();
        let (checked, inside) = project::check(
            &self.read_probes,
            tool,
            exact.as_ref(),
            context.as_ref(),
            &self.risk_classifier,
        )
        .await;
        // A file tool is titled by its file; the app and `termoth asks` show that its content was
        // never seen.
        if let Some(edit) = context.as_ref().and_then(|context| context.edit.as_ref()) {
            if let Some(tool) = tool {
                request.summary =
                    project::file_title(&request.summary, tool, &edit.path, inside.as_deref());
            }
            let note = format!("content not seen, {} bytes", edit.bytes);
            // A card previews the start of the command text, so the file leads it.
            let title = request.summary.replace(['\n', '\r'], " ");
            let mut preview = title.clone();
            // Only what the title does not say already, so that the notice is read once.
            for line in request.redacted_command.lines() {
                let named =
                    tool.map(|tool| project::file_title(line, tool, &edit.path, inside.as_deref()));
                if !title.contains(named.as_deref().unwrap_or(line)) {
                    preview.push('\n');
                    preview.push_str(line);
                }
            }
            request.redacted_command = format!("{preview}\n{note}");
            request.summary = format!("{} ({note})", request.summary);
        }

        // Run RiskClassifier + multi-pass redaction OUTSIDE both `submit_lock` and `lock_broker()`
        // so mutexes never block on regex/classification work and invalid sanitized inputs never
        // burn a monotonic approval ID.
        let prepared = ApprovalBrokerState::prepare_submission(
            &self.redactor,
            &self.risk_classifier,
            &request,
        );
        if prepared.agent_kind().trim().is_empty() || prepared.hook_event().trim().is_empty() {
            return DaemonMessage::Error {
                code: "invalid_request".to_owned(),
                message: "approval metadata must not be empty after redaction".to_owned(),
            };
        }

        // The level of a new ask is the one in force now, whatever changes while it waits.
        let level = self.level.get();
        let question = is_question(Some(&hook_detail));
        let judgeable = judgeable(Some(&hook_detail), exact.as_ref(), checked);
        let rule = rule_for(
            level,
            prepared.risk_level(),
            Some(&hook_detail),
            checked.reads_open,
        );

        if *disconnect_rx.borrow() {
            return DaemonMessage::Error {
                code: "client_disconnected".to_owned(),
                message: "approval requester disconnected".to_owned(),
            };
        }

        // Serialize ONLY monotonic ID allocation + durable SQLite insert (never held during wait)
        // so concurrent submits commit strictly in increasing `approval_id` order against
        // `approval_watermark`.
        let submit_guard = self.submit_lock.lock().await;

        if *disconnect_rx.borrow() {
            drop(submit_guard);
            return DaemonMessage::Error {
                code: "client_disconnected".to_owned(),
                message: "approval requester disconnected".to_owned(),
            };
        }

        let (approval_id, wire_request, new_record, live_text) = {
            let now_ms = now_unix_u64();
            let mut inner = self.lock_broker();
            if inner.shutting_down {
                return refused_at_shutdown(prepared.agent_kind(), prepared.hook_event());
            }
            let (approval_id, wire_request) = match inner.state.submit_prepared(prepared, now_ms) {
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
                        message: strip_terminal_escapes_and_invisibles(&err.to_string(), true),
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

            inner.persisting.insert(approval_id);
            inner.exact.insert(approval_id, exact);
            inner.origins.insert(
                approval_id,
                AskOrigin {
                    level,
                    asker,
                    pane: request.pane_id,
                    question,
                    judgeable,
                },
            );

            let new_record = NewApprovalRecord {
                approval_id: pending.approval_id.0,
                pane_id: pending.pane_id.map(|id| id.0),
                agent: AgentTag::parse(&pending.agent_kind),
                hook_point: HookPoint::parse(&pending.hook_event),
                tool: ToolName::from_summary(&pending.summary),
                payload_sha256: pending.payload_sha256,
                risk_level: map_store_risk_level(pending.risk_level),
                created_at_ms: pending.created_at_ms,
                deadline_ms: pending.deadline_ms,
            };
            let live_text = LiveHookText {
                hook_name: format!("{}:{}", pending.agent_kind, pending.hook_event),
                agent_kind: pending.agent_kind,
                detail: pending.summary,
                meta: LiveHookMeta {
                    hook: hook_detail,
                    risk_level: Some(pending.risk_level),
                },
            };
            (approval_id, wire_request, new_record, live_text)
        };

        let payload_sha256 = wire_request.payload_sha256;
        // Arm `SubmitDropGuard` IMMEDIATELY after registering into `state` / `persisting` (BEFORE
        // `store.record_approval().await`) so task cancellation at any `.await` rolls back memory
        // and cleans up SQLite + UI cards without leaving zombies or orphaned `outcome = NULL` rows.
        let mut drop_guard = SubmitDropGuard {
            control_plane: Arc::clone(self),
            approval_id,
            pane_id: request.pane_id,
            payload_sha256,
            armed: true,
        };

        let persist_pane_id = request.pane_id;
        let persist_agent = live_text.agent_kind.clone();
        let persist_created_ms = new_record.created_at_ms;
        if let Err(err) = self.store.record_approval(new_record, live_text).await {
            drop_guard.armed = false;
            {
                let mut inner = self.lock_broker();
                inner.persisting.remove(&approval_id);
                inner.superseded_during_persist.remove(&approval_id);
                inner.expired_while_resolving.remove(&approval_id);
                inner.state.rollback_pending(approval_id);
            }
            drop(submit_guard);
            return DaemonMessage::Error {
                code: "store_error".to_owned(),
                message: sanitize_ipc_error_message(&err),
            };
        }

        let (waiter_tx, mut waiter_rx) = oneshot::channel::<ApprovalResolution>();
        // Asked again, as it may have exited while this waited: its asks were ended before this one
        // was listed. Asked before the lock, as a pane that goes later is seen by its exit.
        let pane_lost = request.pane_id.is_some_and(&pane_gone);
        let early_outcome = {
            let mut inner = self.lock_broker();
            inner.persisting.remove(&approval_id);
            let lost = inner
                .superseded_during_persist
                .remove(&approval_id)
                .or_else(|| pane_lost.then(|| "pane exited".to_owned()))
                .or_else(|| inner.shutting_down.then(|| SHUTTING_DOWN.to_owned()));
            let early = if let Some(reason) = lost {
                let outcome = unanswered(inner.state.get(approval_id), &reason, 0).outcome;
                Some((outcome, reason))
            } else if *disconnect_rx.borrow() {
                Some((
                    ApprovalOutcome::TimedOut,
                    "approval requester disconnected".to_owned(),
                ))
            } else {
                inner.waiters.insert(approval_id, waiter_tx);
                None
            };
            if early.is_some() {
                // Claim `resolving` atomically under the same lock before dropping `lock_broker()`
                // so there is zero window where `list_pending_asks` or `resolve_approval` can
                // observe or approve a doomed approval.
                inner.resolving.insert(approval_id);
            }
            early
        };
        drop(submit_guard);

        if let Some((outcome, reason)) = early_outcome {
            let resolving_guard = ResolvingGuard {
                control_plane: self,
                approval_id,
                armed: true,
            };
            let (resolution, finalized) = self
                .finalize_early_outcome(
                    approval_id,
                    payload_sha256,
                    outcome,
                    reason,
                    resolving_guard,
                )
                .await;
            if finalized {
                drop_guard.armed = false;
            }
            return DaemonMessage::ApprovalSubmissionOutcome {
                approval_id,
                outcome: resolution.outcome,
                reason: resolution.reason,
            };
        }

        self.record_timeline_best_effort(TimelineEntryParams {
            prefix: EventPrefix::ApprovalRequest,
            stored_body: TimelineBody::NotKept,
            pane_id: persist_pane_id,
            actor: actor_from_agent_tag(&persist_agent),
            title: &wire_request.summary,
            body: &wire_request.redacted_command,
            timestamp_ms: persist_created_ms,
        })
        .await;

        if let Some(decider) = rule
            && !*disconnect_rx.borrow()
        {
            let resolved = self
                .resolve_approval(
                    approval_id,
                    payload_sha256,
                    ApprovalDecision::Approve,
                    None,
                    Resolver::Rule(decider),
                )
                .await;
            // Left pending, so it waits for the person like any other.
            if let Err(fail) = resolved {
                tracing::debug!(%approval_id, error = ?fail.into_error_message(), "not approved at once");
            }
        }

        let should_broadcast = !*disconnect_rx.borrow() && {
            let inner = self.lock_broker();
            !inner.shutting_down
                && !inner.resolving.contains(&approval_id)
                && inner
                    .state
                    .get(approval_id)
                    .is_some_and(|entry| matches!(entry.state, ApprovalState::Pending))
        };
        if should_broadcast {
            self.broadcast(DaemonMessage::ApprovalRequest(wire_request));
        }

        enum WaitOutcome {
            Resolved(ApprovalResolution),
            ChannelClosed,
            GivenUp(&'static str),
        }
        const TIMED_OUT: &str = "approval request timed out";
        const DISCONNECTED: &str = "approval requester disconnected";

        let wait_outcome = match waiter_rx.try_recv() {
            Ok(resolution) => WaitOutcome::Resolved(resolution),
            Err(oneshot::error::TryRecvError::Closed) => WaitOutcome::ChannelClosed,
            Err(oneshot::error::TryRecvError::Empty) => {
                if *disconnect_rx.borrow() {
                    WaitOutcome::GivenUp(DISCONNECTED)
                } else {
                    let sleep = tokio::time::sleep(Duration::from_millis(timeout_ms));
                    tokio::pin!(sleep);
                    tokio::select! {
                        biased;
                        res = &mut waiter_rx => match res {
                            Ok(resolution) => WaitOutcome::Resolved(resolution),
                            Err(_) => WaitOutcome::ChannelClosed,
                        },
                        _ = disconnect_rx.changed() => WaitOutcome::GivenUp(DISCONNECTED),
                        () = &mut sleep => WaitOutcome::GivenUp(TIMED_OUT),
                    }
                }
            }
        };

        match wait_outcome {
            WaitOutcome::Resolved(resolution) => {
                drop_guard.armed = false;
                DaemonMessage::ApprovalSubmissionOutcome {
                    approval_id,
                    outcome: resolution.outcome,
                    reason: resolution.reason,
                }
            }
            WaitOutcome::GivenUp(reason) => {
                let resolution = self.give_up(approval_id, &mut waiter_rx, reason).await;
                drop_guard.armed = false;
                DaemonMessage::ApprovalSubmissionOutcome {
                    approval_id,
                    outcome: resolution.outcome,
                    reason: resolution.reason,
                }
            }
            WaitOutcome::ChannelClosed => {
                drop_guard.armed = false;
                DaemonMessage::Error {
                    code: "approval_resolution_failed".to_owned(),
                    message: "approval resolution did not complete cleanly".to_owned(),
                }
            }
        }
    }

    async fn finalize_early_outcome(
        self: &Arc<Self>,
        approval_id: ApprovalId,
        payload_sha256: [u8; 32],
        outcome: ApprovalOutcome,
        reason: String,
        mut resolving_guard: ResolvingGuard<'_>,
    ) -> (ApprovalResolution, bool) {
        let now_ms = now_unix_u64();
        let resolution = ApprovalResolution {
            outcome,
            reason: Some(reason),
            resolved_at_ms: now_ms,
        };

        match self
            .store
            .resolve_approval_cas(
                approval_id.0,
                payload_sha256,
                map_store_outcome(outcome),
                now_ms,
            )
            .await
        {
            Ok(true) => {
                let waiter = {
                    let mut inner = self.lock_broker();
                    inner.resolving.remove(&approval_id);
                    resolving_guard.armed = false;
                    inner.expired_while_resolving.remove(&approval_id);
                    inner.state.commit_resolved(approval_id, resolution.clone());
                    inner.waiters.remove(&approval_id)
                };
                if let Some(tx) = waiter {
                    let _ = tx.send(resolution.clone());
                }
                self.broadcast(DaemonMessage::ApprovalResolved {
                    approval_id,
                    applied: false,
                    reason: resolution.reason.clone(),
                });
                (resolution, true)
            }
            Ok(false) => {
                let reconciled = {
                    let mut inner = self.lock_broker();
                    resolving_guard.armed = false;
                    reconcile_cas_false(&mut inner, approval_id, now_ms)
                };
                if reconciled {
                    self.broadcast(DaemonMessage::ApprovalResolved {
                        approval_id,
                        applied: false,
                        reason: Some(CAS_RECONCILED_REASON.to_owned()),
                    });
                }
                (resolution, true)
            }
            Err(err) => {
                tracing::warn!(
                    approval_id = %approval_id,
                    error = %err,
                    "failed to persist early terminal approval state"
                );
                {
                    let mut inner = self.lock_broker();
                    resolving_guard.armed = false;
                    inner.release_unsaved(approval_id);
                }
                (resolution, false)
            }
        }
    }

    /// Gives up the wait and returns what the requester is answered. The channel closes under the
    /// lock that claims the expiry, so each decision lands wholly before or after: one already
    /// sent is the answer (a refusal is sent with its commit), and any later one is not sent and
    /// is recorded as not delivered. An approval committed but not yet sent is not sent either.
    async fn give_up(
        self: &Arc<Self>,
        approval_id: ApprovalId,
        waiter_rx: &mut oneshot::Receiver<ApprovalResolution>,
        reason: &str,
    ) -> ApprovalResolution {
        let claim = {
            let mut inner = self.lock_broker();
            waiter_rx.close();
            if let Ok(sent) = waiter_rx.try_recv() {
                return sent;
            }
            inner.claim_expiry(approval_id)
        };
        self.save_expiry(approval_id, reason, claim).await;
        ApprovalResolution {
            outcome: ApprovalOutcome::TimedOut,
            reason: Some(reason.to_owned()),
            resolved_at_ms: now_unix_u64(),
        }
    }

    /// Expires an approval whose submission is gone.
    async fn expire_pending_approval(self: &Arc<Self>, approval_id: ApprovalId, reason: &str) {
        let claim = self.lock_broker().claim_expiry(approval_id);
        self.save_expiry(approval_id, reason, claim).await;
    }

    /// Saves the expiry claimed by [`BrokerInner::claim_expiry`].
    async fn save_expiry(
        self: &Arc<Self>,
        approval_id: ApprovalId,
        reason: &str,
        claim: Option<[u8; 32]>,
    ) {
        // Nothing to save here. Only an approval still being saved gets recorded as undelivered.
        let Some(payload_sha256) = claim else {
            self.record_undelivered(approval_id);
            return;
        };

        let now_ms = now_unix_u64();
        let fallback_timeout = ApprovalResolution {
            outcome: ApprovalOutcome::TimedOut,
            reason: Some(reason.to_owned()),
            resolved_at_ms: now_ms,
        };

        let mut resolving_guard = ResolvingGuard {
            control_plane: self,
            approval_id,
            armed: true,
        };

        match self
            .store
            .resolve_approval_cas(
                approval_id.0,
                payload_sha256,
                StoreApprovalOutcome::TimedOut,
                now_ms,
            )
            .await
        {
            Ok(true) => {
                let waiter = {
                    let mut inner = self.lock_broker();
                    inner.resolving.remove(&approval_id);
                    resolving_guard.armed = false;
                    inner.expired_while_resolving.remove(&approval_id);
                    inner
                        .state
                        .commit_resolved(approval_id, fallback_timeout.clone());
                    inner.waiters.remove(&approval_id)
                };
                if let Some(tx) = waiter {
                    let _ = tx.send(fallback_timeout.clone());
                }
                self.broadcast(DaemonMessage::ApprovalResolved {
                    approval_id,
                    applied: false,
                    reason: fallback_timeout.reason,
                });
            }
            Ok(false) => {
                let reconciled = {
                    let mut inner = self.lock_broker();
                    resolving_guard.armed = false;
                    reconcile_cas_false(&mut inner, approval_id, now_ms)
                };
                if reconciled {
                    self.broadcast(DaemonMessage::ApprovalResolved {
                        approval_id,
                        applied: false,
                        reason: Some(CAS_RECONCILED_REASON.to_owned()),
                    });
                }
            }
            Err(err) => {
                tracing::warn!(
                    approval_id = %approval_id,
                    error = %err,
                    "failed to persist approval timeout resolution"
                );
                let mut inner = self.lock_broker();
                resolving_guard.armed = false;
                inner.release_unsaved(approval_id);
            }
        }
    }

    pub(crate) fn set_approval_level(&self, level: ApprovalLevel) {
        // Under the broker's lock, so an approval is judged wholly before or after the change.
        let _broker = self.lock_broker();
        self.level.set(level);
        self.level_told.send_replace(level);
    }

    /// The level in force, and each change of it.
    pub(crate) fn watch_level(&self) -> watch::Receiver<ApprovalLevel> {
        self.level_told.subscribe()
    }

    pub(crate) async fn list_decisions(
        &self,
        limit: u32,
    ) -> Result<Vec<ApprovalDecisionRecord>, DaemonError> {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let decided = self.store.list_deciders(limit).await?;
        Ok(decided
            .into_iter()
            .map(|(hook_event_id, decider)| ApprovalDecisionRecord {
                hook_event_id,
                decider: map_decider(decider),
            })
            .collect())
    }

    /// The exact command of the approval that is still open under this id and digest. `None`
    /// when the hook sent none. Not found once a resolution has started or the text was dropped.
    pub(crate) fn exact_command(
        &self,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
    ) -> Result<Option<ExactCommand>, ResolveFailure> {
        let inner = self.lock_broker();
        if inner.persisting.contains(&approval_id) || inner.resolving.contains(&approval_id) {
            return Err(ResolveFailure::Cas(CasRejectReason::NotFound));
        }
        inner
            .state
            .check_pending_cas(approval_id, expected_payload_sha256, now_unix_u64())
            .map_err(ResolveFailure::Cas)?;
        if !inner
            .waiters
            .get(&approval_id)
            .is_some_and(|tx| !tx.is_closed())
        {
            return Err(ResolveFailure::Cas(CasRejectReason::NotFound));
        }
        inner
            .exact
            .get(&approval_id)
            .cloned()
            .ok_or(ResolveFailure::Cas(CasRejectReason::NotFound))
    }

    /// Resolves a pending approval with atomic compare-and-swap SHA-256 verification across
    /// durable SQLite storage first, committing in-memory state and waking waiters ONLY after
    /// SQLite confirms `Ok(true)`.
    pub(crate) async fn resolve_approval(
        self: &Arc<Self>,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
        reason: Option<String>,
        resolver: Resolver,
    ) -> Result<ResolvedApproval, ResolveFailure> {
        if reason
            .as_ref()
            .is_some_and(|text| text.len() > MAX_CONTROL_PLANE_INPUT_BYTES)
        {
            return Err(ResolveFailure::InvalidRequest(
                "approval resolution reason exceeds maximum input size",
            ));
        }

        // Redact/sanitize user reason OUTSIDE `lock_broker()`.
        let redacted_reason = reason.map(|text| {
            self.redactor
                .redact_and_sanitize(&text, false, MAX_PROTOCOL_TEXT_BYTES)
        });
        let now_ms = now_unix_u64();

        enum ResolveClaim {
            ClaimedResolve {
                outcome: ApprovalOutcome,
                pane_id: Option<PaneId>,
                summary: String,
                decider: ApprovalDecider,
            },
            Refused(&'static str),
            ClaimedExpired {
                payload_sha256: [u8; 32],
            },
            CasConflict,
            PaneClosing,
            Rejected(CasRejectReason),
        }

        let claim = {
            let mut inner = self.lock_broker();
            let current = self.level.get();
            let origin = inner.origins.get(&approval_id).copied();
            if inner.persisting.contains(&approval_id) {
                ResolveClaim::Rejected(CasRejectReason::NotFound)
            } else if inner.resolving.contains(&approval_id) {
                ResolveClaim::CasConflict
            } else {
                match inner
                    .state
                    .check_pending_cas(approval_id, expected_payload_sha256, now_ms)
                {
                    // Left pending: the close ends it, and it may still be refused.
                    Ok(entry)
                        if matches!(decision, ApprovalDecision::Approve)
                            && entry
                                .pane_id
                                .is_some_and(|pane| inner.closing.contains(&pane)) =>
                    {
                        ResolveClaim::PaneClosing
                    }
                    Ok(entry) => {
                        let has_live_waiter = inner
                            .waiters
                            .get(&approval_id)
                            .is_some_and(|tx| !tx.is_closed());
                        let allowed =
                            authorize(resolver, decision, current, origin, entry.risk_level);
                        if let (true, Err(why)) = (has_live_waiter, allowed) {
                            ResolveClaim::Refused(why)
                        } else if let (true, Ok(decider)) = (has_live_waiter, allowed) {
                            let pane_id = entry.pane_id;
                            let summary = entry.summary.clone();
                            inner.resolving.insert(approval_id);
                            if matches!(decision, ApprovalDecision::Approve) {
                                inner.approving.insert(approval_id);
                            }
                            let outcome = match decision {
                                ApprovalDecision::Approve => ApprovalOutcome::Approved,
                                ApprovalDecision::Deny => ApprovalOutcome::Denied,
                            };
                            ResolveClaim::ClaimedResolve {
                                outcome,
                                pane_id,
                                summary,
                                decider,
                            }
                        } else {
                            let digest = entry.payload_sha256;
                            inner.resolving.insert(approval_id);
                            ResolveClaim::ClaimedExpired {
                                payload_sha256: digest,
                            }
                        }
                    }
                    Err(CasRejectReason::Expired) => {
                        if let Some(digest) = inner.state.get(approval_id).map(|e| e.payload_sha256)
                        {
                            inner.resolving.insert(approval_id);
                            ResolveClaim::ClaimedExpired {
                                payload_sha256: digest,
                            }
                        } else {
                            ResolveClaim::Rejected(CasRejectReason::NotFound)
                        }
                    }
                    Err(other) => ResolveClaim::Rejected(other),
                }
            }
        };

        match claim {
            ResolveClaim::Rejected(reason) => Err(ResolveFailure::Cas(reason)),
            ResolveClaim::CasConflict => Err(ResolveFailure::CasConflict),
            ResolveClaim::PaneClosing => Err(ResolveFailure::PaneClosing),
            ResolveClaim::Refused(why) => Err(ResolveFailure::Refused(why)),
            ResolveClaim::ClaimedExpired { payload_sha256 } => {
                let mut resolving_guard = ResolvingGuard {
                    control_plane: self,
                    approval_id,
                    armed: true,
                };
                let expired_reason = Some("approval request timed out".to_owned());
                let resolution = ApprovalResolution {
                    outcome: ApprovalOutcome::TimedOut,
                    reason: expired_reason.clone(),
                    resolved_at_ms: now_ms,
                };
                match self
                    .store
                    .resolve_approval_cas(
                        approval_id.0,
                        payload_sha256,
                        StoreApprovalOutcome::TimedOut,
                        now_ms,
                    )
                    .await
                {
                    Ok(true) => {
                        let waiter = {
                            let mut inner = self.lock_broker();
                            inner.resolving.remove(&approval_id);
                            resolving_guard.armed = false;
                            inner.expired_while_resolving.remove(&approval_id);
                            inner.state.commit_resolved(approval_id, resolution.clone());
                            inner.waiters.remove(&approval_id)
                        };
                        if let Some(tx) = waiter {
                            let _ = tx.send(resolution);
                        }
                        self.broadcast(DaemonMessage::ApprovalResolved {
                            approval_id,
                            applied: false,
                            reason: expired_reason,
                        });
                        Err(ResolveFailure::Cas(CasRejectReason::Expired))
                    }
                    Ok(false) => {
                        let reconciled = {
                            let mut inner = self.lock_broker();
                            resolving_guard.armed = false;
                            reconcile_cas_false(&mut inner, approval_id, now_ms)
                        };
                        if reconciled {
                            self.broadcast(DaemonMessage::ApprovalResolved {
                                approval_id,
                                applied: false,
                                reason: Some(CAS_RECONCILED_REASON.to_owned()),
                            });
                        }
                        Err(ResolveFailure::CasConflict)
                    }
                    Err(err) => {
                        let needs_expire = {
                            let mut inner = self.lock_broker();
                            resolving_guard.armed = false;
                            inner.release_unsaved(approval_id)
                        };
                        if needs_expire {
                            self.spawn_expire_cleanup(
                                approval_id,
                                "approval expired during failed resolution",
                            );
                        }
                        Err(ResolveFailure::Store(err))
                    }
                }
            }
            ResolveClaim::ClaimedResolve {
                outcome,
                pane_id,
                summary,
                decider,
            } => {
                let mut resolving_guard = ResolvingGuard {
                    control_plane: self,
                    approval_id,
                    armed: true,
                };
                let resolution = ApprovalResolution {
                    outcome,
                    reason: reason_for_agent(outcome, decider, redacted_reason.as_deref()),
                    resolved_at_ms: now_ms,
                };

                let store_res = self
                    .store
                    .resolve_approval_decided(
                        approval_id.0,
                        expected_payload_sha256,
                        map_store_outcome(resolution.outcome),
                        resolution.resolved_at_ms,
                        Some(map_store_decider(decider)),
                    )
                    .await;

                let applied = match store_res {
                    Ok(applied) => applied,
                    Err(err) => {
                        let needs_expire = {
                            let mut inner = self.lock_broker();
                            resolving_guard.armed = false;
                            inner.release_unsaved(approval_id)
                        };
                        if needs_expire {
                            self.spawn_expire_cleanup(
                                approval_id,
                                "approval expired during failed resolution",
                            );
                        }
                        return Err(ResolveFailure::Store(err));
                    }
                };

                if !applied {
                    let reconciled = {
                        let mut inner = self.lock_broker();
                        resolving_guard.armed = false;
                        reconcile_cas_false(&mut inner, approval_id, now_ms)
                    };
                    if reconciled {
                        self.broadcast(DaemonMessage::ApprovalResolved {
                            approval_id,
                            applied: false,
                            reason: Some(CAS_RECONCILED_REASON.to_owned()),
                        });
                    }
                    return Err(ResolveFailure::CasConflict);
                }

                // SQLite CAS committed `Ok(true)`: now transition in-memory state and wake waiter.
                let (handoff, recorded) = {
                    let mut inner = self.lock_broker();
                    resolving_guard.armed = false;
                    // Already taken: the dropped submission recorded it as not delivered.
                    let recorded = resolution.outcome == ApprovalOutcome::Approved
                        && !inner.approving.remove(&approval_id);
                    (inner.commit_decision(approval_id, &resolution), recorded)
                };

                let delivered = match handoff {
                    Handoff::Settled(delivered) => delivered,
                    Handoff::Unsent(waiter) => waiter.send(resolution.clone()).is_ok(),
                };
                // The caller is told what it typed, not who it is.
                let reply_reason = redacted_reason
                    .or_else(|| (!delivered).then(|| NOT_DELIVERED_REASON.to_owned()));

                let stored_body = if delivered {
                    TimelineBody::Resolved(map_store_outcome(resolution.outcome))
                } else {
                    TimelineBody::NotDelivered
                };
                let outcome_label = if delivered {
                    match resolution.outcome {
                        ApprovalOutcome::Approved => "approved",
                        ApprovalOutcome::Denied => "denied",
                        ApprovalOutcome::Superseded => "superseded",
                        ApprovalOutcome::TimedOut => "timed_out",
                    }
                } else {
                    "not_delivered"
                };
                let body = match reply_reason.as_deref() {
                    Some(text) if !text.is_empty() => format!("{outcome_label}: {text}"),
                    _ => outcome_label.to_owned(),
                };
                if !recorded {
                    self.record_timeline_best_effort(TimelineEntryParams {
                        prefix: EventPrefix::ApprovalResolution,
                        stored_body,
                        pane_id,
                        actor: if decider == ApprovalDecider::Person {
                            TimelineActor::User
                        } else {
                            TimelineActor::System
                        },
                        title: &summary,
                        body: &body,
                        timestamp_ms: resolution.resolved_at_ms,
                    })
                    .await;
                }

                self.broadcast(DaemonMessage::ApprovalResolved {
                    approval_id,
                    applied: delivered,
                    reason: reply_reason.clone(),
                });

                Ok(ResolvedApproval {
                    applied: delivered,
                    reason: reply_reason,
                })
            }
        }
    }

    /// Ends all pending approvals bound to `pane_id`, whose process is gone: see
    /// [`unanswered_outcome`].
    ///
    /// Fast-paths with a single integer check when no approvals are pending. Approvals still in
    /// `persisting` are marked in `superseded_during_persist` so `submit_approval` immediately
    /// ends them right after SQLite insertion without ever broadcasting a stale card.
    pub(crate) async fn supersede_for_pane(self: &Arc<Self>, pane_id: PaneId, reason: &str) {
        let claims = self.claim_for_pane(pane_id, reason, |_| true);
        self.commit_claimed_transitions(claims).await;
    }

    /// For input to the pane: supersedes only the approvals it can be an answer to. The others
    /// stay pending for the person to decide.
    pub(crate) async fn supersede_answered_in_pane(self: &Arc<Self>, pane_id: PaneId) {
        let claims = self.claim_for_pane(pane_id, ANSWERED_IN_PANE, |ask| {
            asks_in_the_pane(&ask.agent_kind, &ask.hook_event)
        });
        self.commit_claimed_transitions(claims).await;
    }

    /// [`Self::supersede_answered_in_pane`] for a caller that cannot wait: on return none of them
    /// can be approved any more, and they are saved in the background.
    pub(crate) fn supersede_answered_in_pane_now(self: &Arc<Self>, pane_id: PaneId) {
        // Asked first: a claim that nobody commits would never be released.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let claims = self.claim_for_pane(pane_id, ANSWERED_IN_PANE, |ask| {
            asks_in_the_pane(&ask.agent_kind, &ask.hook_event)
        });
        if !claims.is_empty() {
            let cp = Arc::clone(self);
            handle.spawn(async move { cp.commit_claimed_transitions(claims).await });
        }
    }

    fn claim_for_pane(
        &self,
        pane_id: PaneId,
        reason: &str,
        which: fn(&PendingApproval) -> bool,
    ) -> Vec<ClaimedTransition> {
        let now_ms = now_unix_u64();
        let mut inner = self.lock_broker();
        if !inner.state.has_pending_for_pane(pane_id) {
            return Vec::new();
        }
        let candidates = inner.state.pending_ids_for_pane(pane_id);
        let mut out = Vec::with_capacity(candidates.len());
        for id in candidates {
            if !inner.state.get(id).is_some_and(which) {
                continue;
            }
            inner.exact.remove(&id);
            inner.origins.remove(&id);
            if inner.persisting.contains(&id) {
                inner
                    .superseded_during_persist
                    .insert(id, reason.to_owned());
                continue;
            }
            if inner.resolving.contains(&id) {
                continue;
            }
            let Some(payload_sha256) = inner.state.get(id).map(|e| e.payload_sha256) else {
                continue;
            };
            inner.resolving.insert(id);
            let resolution = unanswered(inner.state.get(id), reason, now_ms);
            // A refusal is told at once: it holds whether or not it can be saved.
            if resolution.outcome == ApprovalOutcome::Denied
                && let Some(waiter) = inner.waiters.remove(&id)
            {
                let _ = waiter.send(resolution.clone());
            }
            out.push(ClaimedTransition {
                approval_id: id,
                payload_sha256,
                resolution,
            });
        }
        out
    }

    /// Returns once a submission that is still unanswered at shutdown must be given up: it is
    /// stuck on the store, and its requester has to hear a refusal before connections close.
    pub(crate) async fn shutdown_grace_elapsed(&self) {
        // The sender lives as long as `self`, so the wait cannot fail.
        let _ = self
            .stopping
            .subscribe()
            .wait_for(|stopping| *stopping)
            .await;
        tokio::time::sleep(SHUTDOWN_ANSWER_GRACE).await;
    }

    /// Refuses every pending approval at once, for good: from here no claim is released, so none
    /// can be decided. A decision already being saved is left to finish.
    pub(crate) fn refuse_all_pending(&self) {
        self.stopping.send_replace(true);
        let mut inner = self.lock_broker();
        inner.shutting_down = true;
        inner.exact.clear();
        inner.origins.clear();
        for id in inner.state.all_pending_ids() {
            if inner.persisting.contains(&id) {
                inner
                    .superseded_during_persist
                    .insert(id, SHUTTING_DOWN.to_owned());
            } else if inner.resolving.insert(id) {
                inner.refuse_claimed(id);
            }
        }
    }

    /// Saves the refusals of [`Self::refuse_all_pending`], within [`SHUTDOWN_SAVE_TIMEOUT`] for
    /// all of them together. One left unsaved stays claimed, and the next start supersedes it in
    /// the database.
    pub(crate) async fn save_refusals(self: &Arc<Self>) {
        let now_ms = now_unix_u64();
        let claims: Vec<ClaimedTransition> = {
            let mut inner = self.lock_broker();
            // Nothing claimed, so nothing to wait for: waiting for the store can take the whole
            // limit on a locked database. A person's decision still being saved is claimed too.
            if inner.resolving.is_empty() {
                return;
            }
            std::mem::take(&mut inner.to_save)
                .into_iter()
                .filter_map(|id| {
                    let entry = inner.state.get(id)?;
                    matches!(entry.state, ApprovalState::Pending).then(|| ClaimedTransition {
                        approval_id: id,
                        payload_sha256: entry.payload_sha256,
                        resolution: unanswered(Some(entry), SHUTTING_DOWN, now_ms),
                    })
                })
                .collect()
        };
        let claimed: Vec<ApprovalId> = claims.iter().map(|claim| claim.approval_id).collect();
        // Giving up drops the commit. A claim it has not saved stays held.
        let _ = tokio::time::timeout(SHUTDOWN_SAVE_TIMEOUT, async {
            // Returns once the writes already queued are done.
            if self.store.flush().await.is_ok() {
                self.commit_claimed_transitions(claims).await;
            }
        })
        .await;

        let unsaved: Vec<ApprovalId> = {
            let inner = self.lock_broker();
            claimed
                .into_iter()
                .filter(|id| {
                    inner
                        .state
                        .get(*id)
                        .is_some_and(|entry| matches!(entry.state, ApprovalState::Pending))
                })
                .collect()
        };
        if unsaved.is_empty() {
            return;
        }
        tracing::warn!(
            unsaved = unsaved.len(),
            "pending approvals refused but not saved at shutdown; the next start supersedes them"
        );
        for approval_id in unsaved {
            self.broadcast(DaemonMessage::ApprovalResolved {
                approval_id,
                applied: false,
                reason: Some(SHUTTING_DOWN.to_owned()),
            });
        }
    }

    async fn commit_claimed_transitions(self: &Arc<Self>, claims: Vec<ClaimedTransition>) {
        if claims.is_empty() {
            return;
        }
        let mut guard = ResolvingBatchGuard {
            control_plane: self,
            remaining: claims.iter().map(|c| c.approval_id).collect(),
        };

        for claim in claims {
            match self
                .store
                .resolve_approval_cas(
                    claim.approval_id.0,
                    claim.payload_sha256,
                    map_store_outcome(claim.resolution.outcome),
                    claim.resolution.resolved_at_ms,
                )
                .await
            {
                Ok(true) => {
                    // No claim here approves. One not told at its claim is told with its commit.
                    {
                        let mut inner = self.lock_broker();
                        inner.resolving.remove(&claim.approval_id);
                        guard.remaining.remove(&claim.approval_id);
                        inner.expired_while_resolving.remove(&claim.approval_id);
                        inner
                            .state
                            .commit_resolved(claim.approval_id, claim.resolution.clone());
                        if let Some(tx) = inner.waiters.remove(&claim.approval_id) {
                            let _ = tx.send(claim.resolution.clone());
                        }
                    }
                    self.broadcast(DaemonMessage::ApprovalResolved {
                        approval_id: claim.approval_id,
                        applied: false,
                        reason: claim.resolution.reason,
                    });
                }
                Ok(false) => {
                    let reconciled = {
                        let mut inner = self.lock_broker();
                        guard.remaining.remove(&claim.approval_id);
                        reconcile_cas_false(
                            &mut inner,
                            claim.approval_id,
                            claim.resolution.resolved_at_ms,
                        )
                    };
                    if reconciled {
                        self.broadcast(DaemonMessage::ApprovalResolved {
                            approval_id: claim.approval_id,
                            applied: false,
                            reason: Some(CAS_RECONCILED_REASON.to_owned()),
                        });
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        approval_id = %claim.approval_id,
                        error = %err,
                        "failed to persist approval state transition"
                    );
                    let needs_expire = {
                        let mut inner = self.lock_broker();
                        guard.remaining.remove(&claim.approval_id);
                        inner.release_batch_claim(claim.approval_id)
                    };
                    if needs_expire {
                        self.spawn_expire_cleanup(
                            claim.approval_id,
                            "approval expired during failed transition",
                        );
                    }
                }
            }
        }
    }

    async fn sweep_expired_and_persist(self: &Arc<Self>) {
        let now_ms = now_unix_u64();
        let claims = {
            let mut inner = self.lock_broker();
            if inner.state.pending_count() == 0 {
                return;
            }
            let candidates = inner.state.all_pending_ids();
            let mut out = Vec::new();
            for id in candidates {
                if inner.persisting.contains(&id) || inner.resolving.contains(&id) {
                    continue;
                }
                let Some((deadline_ms, payload_sha256)) = inner
                    .state
                    .get(id)
                    .map(|entry| (entry.deadline_ms, entry.payload_sha256))
                else {
                    continue;
                };
                if now_ms >= deadline_ms {
                    inner.resolving.insert(id);
                    out.push(ClaimedTransition {
                        approval_id: id,
                        payload_sha256,
                        resolution: ApprovalResolution {
                            outcome: ApprovalOutcome::TimedOut,
                            reason: Some("approval request timed out".to_owned()),
                            resolved_at_ms: now_ms,
                        },
                    });
                }
            }
            out
        };

        self.commit_claimed_transitions(claims).await;
    }

    /// Redacts an external or shell hook event, records it (`hook_events` + `timeline_events`)
    /// without its text, keeps the text in memory ([`TimelineRing`] and the hook text cache), and
    /// broadcasts it.
    pub(crate) async fn emit_hook_event(
        &self,
        notice: HookEventNotice,
        hook_detail: Option<HookDetail>,
    ) -> Result<(), DaemonError> {
        if notice.hook_name.len() > MAX_CONTROL_PLANE_INPUT_BYTES
            || notice.detail.len() > MAX_CONTROL_PLANE_INPUT_BYTES
        {
            return Err(DaemonError::InvalidRequest(
                "hook event field exceeds maximum input size",
            ));
        }

        let hook_name =
            self.redactor
                .redact_and_sanitize(&notice.hook_name, true, MAX_PROTOCOL_TAG_BYTES);
        if hook_name.trim().is_empty() {
            return Err(DaemonError::InvalidRequest("hook_name must not be empty"));
        }
        let detail =
            self.redactor
                .redact_and_sanitize(&notice.detail, false, MAX_PROTOCOL_TEXT_BYTES);
        // A client may not date an event ahead of the daemon clock.
        let now_ms = now_unix_u64();
        let timestamp_ms = match notice.timestamp_ms {
            0 => now_ms,
            sent => sent.min(now_ms),
        };
        let pane_opt = (notice.pane_id.0 != 0).then_some(notice.pane_id);
        let (agent_kind, actor) = parse_hook_agent_and_actor(&hook_name);

        let source = HookSource::parse(&hook_name);
        let stored_id = self.next_event_id(EventPrefix::Hook, timestamp_ms);
        let event_id = stored_id.to_string();

        // The ring gets the text before any store await: a list never finds the row without it,
        // even if this future is cancelled.
        let timeline_event = TimelineEvent::new_redacted(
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
        {
            let mut ring = self.lock_timeline();
            ring.push(timeline_event);
        }

        self.store
            .record_hook_event(
                NewHookEventRecord {
                    pane_id: pane_opt.map(|id| id.0),
                    source,
                    tool: source
                        .is_tool_hook()
                        .then(|| ToolName::known_in_summary(&detail))
                        .flatten(),
                    exit_code: None,
                    duration_ms: None,
                    outcome: None,
                    timestamp_ms,
                },
                LiveHookText {
                    agent_kind,
                    hook_name: hook_name.clone(),
                    detail: detail.clone(),
                    meta: LiveHookMeta {
                        hook: sanitize_hook_detail(&self.redactor, hook_detail),
                        risk_level: None,
                    },
                },
            )
            .await?;

        self.store
            .insert_timeline_event(NewTimelineEventRecord {
                event_id: stored_id,
                pane_id: pane_opt.map(|id| id.0),
                actor: map_store_actor(actor),
                kind: TimelineKind::Hook,
                title: TimelineLabel::Hook(source),
                body: TimelineBody::NotKept,
                diff_origin: None,
                diff_additions: 0,
                diff_deletions: 0,
                timestamp_ms,
            })
            .await?;

        self.broadcast(DaemonMessage::HookEventNotice(HookEventNotice {
            pane_id: notice.pane_id,
            hook_name,
            detail,
            timestamp_ms,
        }));

        Ok(())
    }

    /// The events of [`Self::hook_history`] without what only newer clients read.
    pub(crate) async fn list_hook_events(
        &self,
        limit: Option<u32>,
    ) -> Result<Vec<HookEventSummary>, DaemonError> {
        let query = HookHistoryQuery {
            limit,
            ..HookHistoryQuery::default()
        };
        let history = self.hook_history(query, 0).await?;
        Ok(history
            .events
            .into_iter()
            .map(|entry| entry.event)
            .collect())
    }

    /// Lists hook execution events from SQLite's `hook_events` table, with the text this process
    /// still holds in memory (newest first, up to [`MAX_HOOK_EVENTS`] and bounded safely below
    /// `MAX_FRAME_BYTES`). `instance_id` is this daemon's.
    pub(crate) async fn hook_history(
        &self,
        query: HookHistoryQuery,
        instance_id: u64,
    ) -> Result<HookHistory, DaemonError> {
        let limit = query.limit.map_or(MAX_HOOK_EVENTS, |n| {
            usize::try_from(n)
                .unwrap_or(MAX_HOOK_EVENTS)
                .min(MAX_HOOK_EVENTS)
        });
        let after_seq = query
            .after
            .filter(|cursor| cursor.instance_id == instance_id)
            .and_then(|cursor| i64::try_from(cursor.hook_event_id).ok());
        let page = self
            .store
            .list_hook_events(HookEventQuery {
                limit,
                approvals_only: query.approvals_only,
                after_seq,
            })
            .await?;
        let entries = page.rows.into_iter().map(|(record, meta)| {
            let recorded_by = meta.is_some().then_some(instance_id);
            let meta = meta.unwrap_or_default();
            HookHistoryEntry {
                event: hook_record_to_summary(&self.redactor, record),
                instance_id: recorded_by,
                tool: meta.hook.tool.map(ToolLabel),
                risk_level: meta.risk_level,
                detail_kind: meta.hook.kind,
            }
        });
        let (events, cut) = take_within_bytes(entries, MAX_HOOK_LIST_PAYLOAD_BYTES);
        Ok(HookHistory {
            instance_id,
            events,
            truncated: page.more || cut,
            reset: page.after_lost || (query.after.is_some() && after_seq.is_none()),
        })
    }

    /// Collects and deterministically merges all pending asks across P0..P3:
    /// - P0/P1: live pending CAS approvals (`ApprovalBrokerState`)
    /// - P2: read-only `mthop` v5 unanswered `needs_reply` asks (`MthopBridge`)
    /// - P3: workspace pending-decisions markdown files (`termoth-adapters::work_state`)
    pub(crate) async fn list_pending_asks(
        self: &Arc<Self>,
        panes: Vec<PaneCwd>,
    ) -> Vec<PendingAskSummary> {
        self.sweep_expired_and_persist().await;

        let pending_snapshot = {
            let inner = self.lock_broker();
            let BrokerInner {
                state,
                persisting,
                resolving,
                waiters,
                ..
            } = &*inner;
            state.snapshot_pending_where(|entry| {
                !persisting.contains(&entry.approval_id)
                    && !resolving.contains(&entry.approval_id)
                    && waiters
                        .get(&entry.approval_id)
                        .is_some_and(|tx| !tx.is_closed())
            })
        };

        let mut asks: Vec<PendingAskSummary> = pending_snapshot
            .into_iter()
            .map(|entry| entry.to_pending_ask_summary(&self.redactor))
            .collect();

        let mthop_snapshot = self.mthop.refresh_snapshot().await;
        asks.extend(mthop_snapshot.pending_asks);

        let roots = self.decision_roots(&panes);
        let decision_asks = self
            .decision_scans
            .collect(&roots, &panes, &self.redactor, now_unix_u64())
            .await;
        asks.extend(decision_asks);

        // Rust's `sort_by_key` is a stable sort: preserves internal priority-tier ordering
        // (P0/P1 oldest-first, P2 overdue/deadline-first, P3 deterministic file/line order)
        // while strictly ordering P0Critical -> P1Approval -> P2Reply -> P3Decision.
        asks.sort_by_key(|ask| ask.priority);
        asks.truncate(MAX_PENDING_ASKS);

        let notice = |key: &str, title: &str, detail: &str| PackScan {
            asks: vec![notice_ask(key, title.to_owned(), detail, now_unix_u64()).into()],
            ..PackScan::default()
        };
        let pack_scan = match self.pack_view(roots.clone()) {
            Some(ScanView::Ready(scan)) => (*scan).clone(),
            Some(ScanView::Stuck) => notice(
                "stuck",
                "Workflow packs: scan is not finishing",
                "Pack asks are hidden until a watched folder answers again.",
            ),
            Some(ScanView::Failed) => notice(
                "failed",
                "Workflow packs: scan failed",
                "Pack asks are hidden until a scan succeeds.",
            ),
            Some(ScanView::Pending(_)) | None => PackScan::default(),
        };
        append_pack_asks(&mut asks, pack_scan, &roots, now_unix_u64());
        asks
    }

    /// Returns a fresh read-only snapshot of discovered `mthop` v5 peers.
    pub(crate) async fn list_mthop_peers(&self) -> Vec<MthopPeerSummary> {
        let mut peers = self.mthop.refresh_snapshot().await.peers;
        peers.truncate(MAX_MTHOP_PEERS);
        peers
    }

    /// The same peers as [`Self::list_mthop_peers`], each with its session from one snapshot.
    pub(crate) async fn list_mthop_sessions(&self) -> (Vec<MthopPeerSummary>, Vec<MthopSession>) {
        let snapshot = self.mthop.refresh_snapshot().await;
        (snapshot.peers, snapshot.sessions)
    }

    /// Why the peer list may be empty, from a fresh read-only attempt on the bus.
    pub(crate) async fn mthop_bus_state(&self) -> MthopBusState {
        self.mthop.refresh_state().await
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
        // The ring holds the text, so its events are taken first: the newest ones and every one
        // the store also returned.
        let stored_ids: HashSet<&str> = stored.iter().map(|r| r.event_id.as_str()).collect();
        let in_mem_events: Vec<TimelineEvent> = {
            let ring = self.lock_timeline();
            let events = ring.list(pane_id, ring.capacity());
            let newest_from = events.len().saturating_sub(bounded);
            events
                .into_iter()
                .enumerate()
                .filter(|(index, event)| {
                    *index >= newest_from || stored_ids.contains(event.event_id.as_str())
                })
                .map(|(_, event)| event.clone())
                .collect()
        };
        let in_mem: Vec<TimelineEventSummary> = in_mem_events
            .into_iter()
            .map(|event| event.to_summary_with_redactor(&self.redactor))
            .collect();

        let mut seen: HashSet<String> = HashSet::with_capacity(stored.len() + in_mem.len());
        let mut merged: Vec<TimelineEventSummary> = Vec::with_capacity(stored.len() + in_mem.len());

        for summary in in_mem {
            if summary.event_id.is_empty() || seen.insert(summary.event_id.clone()) {
                merged.push(summary);
            }
        }
        for record in stored {
            // Pane numbers restart with the daemon: a row of an earlier run names no live pane.
            let this_run = self.recorded_in_this_run(&record.event_id);
            if !this_run && pane_id.is_some() {
                continue;
            }
            let mut summary = timeline_record_to_summary(&self.redactor, record);
            summary.pane_id = summary.pane_id.filter(|_| this_run);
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

    /// Lists the workflow pack files with their load status and caps, from the last finished
    /// scan.
    pub(crate) fn list_packs(&self, panes: Vec<PaneCwd>) -> Vec<PackSummary> {
        match self.pack_view(self.decision_roots(&panes)) {
            Some(ScanView::Ready(scan)) => scan.packs.clone(),
            Some(ScanView::Stuck) => scan_problem("workflow pack scan is not finishing"),
            Some(ScanView::Failed) => scan_problem("workflow pack scan failed"),
            Some(ScanView::Pending(_)) | None => Vec::new(),
        }
    }

    /// The last finished pack scan, refreshed in the background. Nothing here is persisted.
    fn pack_view(&self, roots: Vec<PathBuf>) -> Option<ScanView<PackScan>> {
        let packs_dir = self.packs_dir.clone()?;
        let redactor = Arc::clone(&self.redactor);
        Some(self.pack_monitor.view(
            "termoth-pack-scan",
            roots,
            self.pack_scan_interval,
            SCAN_STALE_AFTER,
            move |roots, before| {
                let scan = scan_packs(
                    &packs_dir,
                    roots,
                    DECISION_FILE_CANDIDATES,
                    now_unix_u64(),
                    &redactor,
                );
                // Warned when the count changes, not on every scan.
                let invalid = invalid_pack_count(&scan);
                if invalid > 0 && before.as_deref().map(invalid_pack_count) != Some(invalid) {
                    tracing::warn!(invalid, "some workflow pack files are invalid");
                }
                scan
            },
        ))
    }

    /// Configured workspace roots, then live pane directories, bounded and deduplicated.
    fn decision_roots(&self, panes: &[PaneCwd]) -> Vec<PathBuf> {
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
            for (_, cwd) in panes {
                if cwd.is_absolute() {
                    roots.insert(cwd.clone());
                    if roots.len() >= MAX_DECISION_ROOTS {
                        break;
                    }
                }
            }
        }
        roots.into_iter().collect()
    }

    /// Whether the id is one [`Self::next_event_id`] made since this daemon started.
    fn recorded_in_this_run(&self, event_id: &str) -> bool {
        let run = self.next_timeline_seq.load(Ordering::Relaxed) >> 32;
        event_id
            .rsplit('-')
            .next()
            .and_then(|seq| seq.parse::<u64>().ok())
            .is_some_and(|seq| seq >> 32 == run)
    }

    fn next_event_id(&self, prefix: EventPrefix, timestamp_ms: u64) -> TimelineEventId {
        TimelineEventId {
            prefix,
            timestamp_ms,
            seq: self.next_timeline_seq.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Records, once, that an approval being saved will reach nobody. Queued behind that write:
    /// the task writing it may not live to report it.
    fn record_undelivered(&self, approval_id: ApprovalId) {
        let (pane_id, summary) = {
            let inner = self.lock_broker();
            match inner.state.get(approval_id) {
                Some(entry) if inner.approving.contains(&approval_id) => {
                    (entry.pane_id, entry.summary.clone())
                }
                _ => return,
            }
        };
        let body = format!("not_delivered: {NOT_DELIVERED_REASON}");
        let (event, record) = self.timeline_entry(TimelineEntryParams {
            prefix: EventPrefix::ApprovalResolution,
            stored_body: TimelineBody::NotDelivered,
            pane_id,
            actor: TimelineActor::User,
            title: &summary,
            body: &body,
            timestamp_ms: now_unix_u64(),
        });
        {
            let mut inner = self.lock_broker();
            // Gone: the task saving the approval has reported it in the meantime.
            if !inner.approving.contains(&approval_id) {
                return;
            }
            if !self.store.try_insert_timeline_event(record) {
                // Left marked, so the task saving the approval records it.
                tracing::warn!("store queue unavailable; undelivered approval not recorded yet");
                return;
            }
            inner.approving.remove(&approval_id);
        }
        self.lock_timeline().push(event);
    }

    async fn record_timeline_best_effort(&self, entry: TimelineEntryParams<'_>) {
        let (event, record) = self.timeline_entry(entry);
        self.lock_timeline().push(event);
        if let Err(err) = self.store.insert_timeline_event(record).await {
            tracing::warn!(error = %err, "failed to persist control-plane timeline event");
        }
    }

    /// The event for the ring and what is stored of it.
    fn timeline_entry(
        &self,
        entry: TimelineEntryParams<'_>,
    ) -> (TimelineEvent, NewTimelineEventRecord) {
        let stored_id = self.next_event_id(entry.prefix, entry.timestamp_ms);
        let event_id = stored_id.to_string();
        let safe_title =
            self.redactor
                .redact_and_sanitize(entry.title, true, MAX_PROTOCOL_TEXT_BYTES);
        let safe_body =
            self.redactor
                .redact_and_sanitize(entry.body, false, MAX_PROTOCOL_TEXT_BYTES);
        let timeline_event = TimelineEvent::new_redacted(
            &self.redactor,
            RawTimelineEvent {
                event_id: &event_id,
                pane_id: entry.pane_id,
                actor: entry.actor,
                kind: TimelineEventKind::Approval,
                title: &safe_title,
                body: &safe_body,
                diff: None,
                timestamp_ms: entry.timestamp_ms,
            },
        );
        let record = NewTimelineEventRecord {
            event_id: stored_id,
            pane_id: entry.pane_id.map(|id| id.0),
            actor: map_store_actor(entry.actor),
            kind: TimelineKind::Approval,
            title: TimelineLabel::Tool(ToolName::from_summary(entry.title)),
            body: entry.stored_body,
            diff_origin: None,
            diff_additions: 0,
            diff_deletions: 0,
            timestamp_ms: entry.timestamp_ms,
        };
        (timeline_event, record)
    }
}

fn invalid_pack_count(scan: &PackScan) -> usize {
    scan.packs
        .iter()
        .filter(|pack| pack.status == PackStatus::Invalid)
        .count()
}

fn scan_problem(detail: &str) -> Vec<PackSummary> {
    vec![PackSummary {
        file_name: String::new(),
        status: PackStatus::Invalid,
        id: String::new(),
        name: String::new(),
        version: String::new(),
        detail: detail.to_owned(),
        day_limit: None,
        night_limit: None,
    }]
}

/// Adds the pack lines after the others, which are already sorted and cut to
/// [`MAX_PENDING_ASKS`], without displacing any of them. Asks from a root that is no longer
/// current are left out, and lines that do not fit are counted in the list.
fn append_pack_asks(
    asks: &mut Vec<PendingAskSummary>,
    scan: PackScan,
    roots: &[PathBuf],
    now_ms: u64,
) {
    let mut lines = scan.asks;
    lines.retain(|ask| ask.roots.is_empty() || ask.roots.iter().any(|root| roots.contains(root)));
    let room = MAX_PENDING_ASKS.saturating_sub(asks.len());
    let mut full = None;
    if lines.len() > room {
        // One of the free places goes to the line that says what was cut.
        let keep = room.saturating_sub(1);
        let at_least = if scan.at_least { "at least " } else { "" };
        let text = format!(
            "Workflow packs: {at_least}{} not shown, the list is full",
            counted(lines.len() - keep, "line")
        );
        lines.truncate(keep);
        if room > 0 {
            full = Some(notice_ask(
                "list-full",
                text,
                "Resolve other asks to see them.",
                now_ms,
            ));
        } else if let Some(last) = asks.iter_mut().rev().find(|ask| ask.approval_id.is_none()) {
            // No free place: noted on the last line, never on an approval.
            last.detail.insert_str(0, &format!("[{text}] "));
            let end = last.detail.floor_char_boundary(MAX_PROTOCOL_TEXT_BYTES);
            last.detail.truncate(end);
        }
    }
    // Cut in turns above, listed by pack and root here.
    lines.sort_by_key(|ask| ask.group);
    asks.extend(lines.into_iter().map(|ask| ask.summary));
    asks.extend(full);
}

/// The built-in decision files of one directory, in candidate order. It can block for ever, so
/// only [`DecisionScans`] calls it.
fn read_decision_files(root: &Path, redactor: &Redactor) -> Vec<PendingAskSummary> {
    let mut asks = Vec::new();
    if let Err(err) = validate_real_directory(root) {
        tracing::debug!(error = %err, "skipped unsafe decision root directory");
        return asks;
    }
    let now_ms = now_unix_u64();
    for filename in DECISION_FILE_CANDIDATES {
        if asks.len() >= MAX_PENDING_ASKS {
            break;
        }
        match read_decisions_file(&root.join(filename), now_ms, redactor) {
            Ok(entries) => asks.extend(entries),
            Err(AdapterError::Io(ref err)) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                tracing::debug!(error = %err, "skipped unreadable pending decisions file");
            }
        }
    }
    asks.truncate(MAX_PENDING_ASKS);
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

fn timeline_record_to_summary(
    redactor: &Redactor,
    record: TimelineEventRecord,
) -> TimelineEventSummary {
    let summary_full = match (record.title.is_empty(), record.body.is_empty()) {
        (false, false) => format!("{}: {}", record.title, record.body),
        (false, true) => record.title,
        (true, false) => record.body,
        (true, true) => String::new(),
    };
    let summary = redactor.redact_and_sanitize(&summary_full, false, MAX_PROTOCOL_TEXT_BYTES);
    let event_id = redactor.redact_and_sanitize(&record.event_id, true, MAX_PROTOCOL_TAG_BYTES);
    let kind = redactor.redact_and_sanitize(&record.kind, true, MAX_PROTOCOL_TAG_BYTES);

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

/// Redacts and bounds the tool name a hook client sent.
fn sanitize_hook_detail(redactor: &Redactor, detail: Option<HookDetail>) -> HookDetail {
    let mut detail = detail.unwrap_or_default();
    detail.tool = detail
        .tool
        .filter(|tool| tool.len() <= MAX_CONTROL_PLANE_INPUT_BYTES)
        .map(|tool| redactor.redact_and_sanitize(&tool, true, MAX_PROTOCOL_TAG_BYTES))
        .filter(|tool| !tool.trim().is_empty());
    detail
}

/// Takes entries up to about `max_bytes` of text, and at least one. The flag says whether any
/// were left out.
fn take_within_bytes(
    entries: impl Iterator<Item = HookHistoryEntry>,
    max_bytes: usize,
) -> (Vec<HookHistoryEntry>, bool) {
    let mut out = Vec::new();
    let mut approx_bytes = 0usize;
    for entry in entries {
        let event = &entry.event;
        let entry_bytes = event.hook_name.len()
            + event.agent_kind.len()
            + event.detail.len()
            + event.outcome.as_ref().map_or(0, String::len)
            + entry.tool.as_ref().map_or(0, |tool| tool.0.len())
            + 80;
        if !out.is_empty() && approx_bytes.saturating_add(entry_bytes) > max_bytes {
            return (out, true);
        }
        approx_bytes = approx_bytes.saturating_add(entry_bytes);
        out.push(entry);
    }
    (out, false)
}

fn hook_record_to_summary(redactor: &Redactor, record: HookEventRecord) -> HookEventSummary {
    HookEventSummary {
        hook_event_id: u64::try_from(record.seq).unwrap_or(0),
        pane_id: record.pane_id.map(PaneId),
        hook_name: redactor.redact_and_sanitize(&record.hook_name, true, MAX_PROTOCOL_TAG_BYTES),
        agent_kind: redactor.redact_and_sanitize(&record.agent_kind, true, MAX_PROTOCOL_TAG_BYTES),
        detail: redactor.redact_and_sanitize(&record.detail, false, MAX_PROTOCOL_TEXT_BYTES),
        outcome: record
            .outcome
            .map(|text| redactor.redact_and_sanitize(&text, true, MAX_PROTOCOL_TAG_BYTES)),
        exit_code: record.exit_code,
        duration_ms: record.duration_ms,
        created_at_ms: record.timestamp_ms,
    }
}

/// What the refused agent is told. Without a reason the hook says a person refused it, so anyone
/// else is named here, ahead of what they typed.
fn reason_for_agent(
    outcome: ApprovalOutcome,
    decider: ApprovalDecider,
    typed: Option<&str>,
) -> Option<String> {
    if outcome != ApprovalOutcome::Denied || decider == ApprovalDecider::Person {
        return typed.map(str::to_owned);
    }
    let who = format!("Denied in Termoth by: {}", decider.label());
    Some(match typed {
        Some(typed) => format!("{who}. {typed}"),
        None => who,
    })
}

fn map_store_decider(decider: ApprovalDecider) -> Decider {
    match decider {
        ApprovalDecider::Person => Decider::Person,
        ApprovalDecider::ReadOnlyCommand => Decider::ReadOnlyCommand,
        ApprovalDecider::FullAutomation => Decider::FullAutomation,
        ApprovalDecider::AgentInPane(pane) => Decider::AgentInPane(pane.0),
        ApprovalDecider::CommandLine => Decider::CommandLine,
        ApprovalDecider::UnknownCaller => Decider::UnknownCaller,
    }
}

fn map_decider(decider: Decider) -> ApprovalDecider {
    match decider {
        Decider::Person => ApprovalDecider::Person,
        Decider::ReadOnlyCommand => ApprovalDecider::ReadOnlyCommand,
        Decider::FullAutomation => ApprovalDecider::FullAutomation,
        Decider::AgentInPane(pane) => ApprovalDecider::AgentInPane(PaneId(pane)),
        Decider::CommandLine => ApprovalDecider::CommandLine,
        Decider::UnknownCaller => ApprovalDecider::UnknownCaller,
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::sync::mpsc;
    use std::time::Instant;

    use std::task::{Context, Waker};

    use termoth_adapters::PackAsk;

    use super::*;
    use crate::approval_policy::Caller;

    const APP: Resolver = Resolver::App(Caller::Outside);
    use crate::{StoreConfig, read_framed};

    #[test]
    fn a_hook_history_cut_by_size_says_so() {
        let entry = HookHistoryEntry {
            event: HookEventSummary {
                hook_event_id: 1,
                pane_id: None,
                hook_name: String::new(),
                agent_kind: String::new(),
                detail: "x".repeat(100),
                outcome: None,
                exit_code: None,
                duration_ms: None,
                created_at_ms: 0,
            },
            instance_id: None,
            tool: None,
            risk_level: None,
            detail_kind: Default::default(),
        };
        let (kept, cut) = take_within_bytes(vec![entry; 3].into_iter(), 400);
        assert_eq!((kept.len(), cut), (2, true));
    }

    #[tokio::test]
    async fn a_decision_read_that_never_returns_holds_back_nothing() -> Result<(), Box<dyn Error>> {
        const LIMIT: Duration = Duration::from_secs(30);
        let store = StoreHandle::open(&StoreConfig::InMemory)?;
        let redactor = Arc::new(Redactor::new()?);
        let stalled = std::env::temp_dir().join("termoth-stalled");
        let healthy = std::env::temp_dir().join("termoth-healthy");
        let mut control_plane =
            ControlPlane::new(store, redactor, None, vec![stalled.clone(), healthy])?;

        let (release, blocked) = mpsc::channel::<()>();
        let blocked = StdMutex::new(blocked);
        let stalled_reads = Arc::new(AtomicU64::new(0));
        let reads = Arc::clone(&stalled_reads);
        control_plane.decision_scans.read = Arc::new(move |root, _| {
            if root != stalled {
                return vec![notice_ask("healthy", "healthy".to_owned(), "", 1)];
            }
            reads.fetch_add(1, Ordering::SeqCst);
            if let Ok(blocked) = blocked.lock() {
                let _ = blocked.recv_timeout(LIMIT);
            }
            Vec::new()
        });
        let control_plane = Arc::new(control_plane);

        let (_disconnect, disconnect_rx) = watch::channel(false);
        let permit = control_plane.try_acquire_pending_slot()?;
        let submitter = Arc::clone(&control_plane);
        let digest = [7; 32];
        let submit = tokio::spawn(async move {
            let request = SubmitApprovalRequest {
                pane_id: None,
                agent_kind: "codex".to_owned(),
                hook_event: "PreToolUse".to_owned(),
                summary: "Inspect status".to_owned(),
                redacted_command: "git status".to_owned(),
                payload_sha256: digest,
                risk_level: ApprovalRiskLevel::Normal,
                reason: "routine check".to_owned(),
                timeout_ms: 30_000,
            };
            submitter
                .submit_approval(
                    request,
                    disconnect_rx,
                    permit,
                    None,
                    (None, None),
                    (Caller::Unknown, |_| false),
                )
                .await
        });

        // Both the approval and the other directory show up while one read is still blocked.
        let deadline = Instant::now() + LIMIT;
        let approval_id = loop {
            let asks = control_plane.list_pending_asks(Vec::new()).await;
            // Also fails when the call itself sat on the blocked read.
            assert!(Instant::now() < deadline, "asks never settled: {asks:?}");
            let approval = asks.iter().find_map(|ask| ask.approval_id);
            let other = asks.iter().any(|ask| ask.title == "healthy");
            let started = stalled_reads.load(Ordering::SeqCst) > 0;
            if let (Some(id), true, true) = (approval, other, started) {
                break id;
            }
            tokio::task::yield_now().await;
        };
        let resolved = control_plane
            .resolve_approval(approval_id, digest, ApprovalDecision::Approve, None, APP)
            .await
            .map_err(|err| format!("{err:?}"))?;
        assert!(resolved.applied);
        let reply = submit.await?;
        assert!(
            matches!(
                reply,
                DaemonMessage::ApprovalSubmissionOutcome {
                    outcome: ApprovalOutcome::Approved,
                    ..
                }
            ),
            "{reply:?}"
        );
        assert_eq!(stalled_reads.load(Ordering::SeqCst), 1);

        drop(release);
        Ok(())
    }

    fn status_request() -> SubmitApprovalRequest {
        SubmitApprovalRequest {
            pane_id: None,
            agent_kind: "codex".to_owned(),
            hook_event: "PreToolUse".to_owned(),
            summary: "Inspect status".to_owned(),
            redacted_command: "git status".to_owned(),
            payload_sha256: [7; 32],
            risk_level: ApprovalRiskLevel::Normal,
            reason: "routine check".to_owned(),
            timeout_ms: 30_000,
        }
    }

    #[tokio::test]
    async fn an_ask_of_a_closing_pane_is_not_approved() -> Result<(), Box<dyn Error>> {
        const LIMIT: Duration = Duration::from_secs(30);
        let store = StoreHandle::open(&StoreConfig::InMemory)?;
        let redactor = Arc::new(Redactor::new()?);
        let control_plane = Arc::new(ControlPlane::new(store, redactor, None, Vec::new())?);
        let (_disconnect, disconnect_rx) = watch::channel(false);
        let permit = control_plane.try_acquire_pending_slot()?;
        let submitter = Arc::clone(&control_plane);
        let submit = tokio::spawn(async move {
            let request = SubmitApprovalRequest {
                pane_id: Some(PaneId(3)),
                ..status_request()
            };
            submitter
                .submit_approval(
                    request,
                    disconnect_rx,
                    permit,
                    None,
                    (None, None),
                    (Caller::Unknown, |_| false),
                )
                .await
        });
        let deadline = Instant::now() + LIMIT;
        let approval_id = loop {
            if let Some(id) = control_plane.lock_broker().waiters.keys().next().copied() {
                break id;
            }
            assert!(Instant::now() < deadline, "the submission never waited");
            tokio::task::yield_now().await;
        };

        control_plane.refuse_approvals_for(PaneId(3));
        let approved = control_plane
            .resolve_approval(approval_id, [7; 32], ApprovalDecision::Approve, None, APP)
            .await;
        assert!(matches!(approved, Err(ResolveFailure::PaneClosing)));
        assert!(
            control_plane
                .lock_broker()
                .waiters
                .contains_key(&approval_id)
        );

        control_plane
            .supersede_for_pane(PaneId(3), "pane closed")
            .await;
        let reply = submit.await?;
        let DaemonMessage::ApprovalSubmissionOutcome { outcome, .. } = reply else {
            return Err(format!("unexpected reply: {reply:?}").into());
        };
        assert_eq!(outcome, ApprovalOutcome::Denied);
        Ok(())
    }

    /// A refusal committed after the requester's wait ended and before it gives up: a running
    /// submission cannot be paused there, so this drives [`ControlPlane::give_up`] itself.
    async fn refuse_then_give_up() -> Result<(ApprovalOutcome, bool), Box<dyn Error>> {
        let store = StoreHandle::open(&StoreConfig::InMemory)?;
        let redactor = Arc::new(Redactor::new()?);
        let control_plane = Arc::new(ControlPlane::new(store, redactor, None, Vec::new())?);
        let prepared = ApprovalBrokerState::prepare_submission(
            &control_plane.redactor,
            &control_plane.risk_classifier,
            &status_request(),
        );
        let resolution = ApprovalResolution {
            outcome: ApprovalOutcome::Denied,
            reason: None,
            resolved_at_ms: now_unix_u64(),
        };
        let (waiter, mut waiter_rx) = oneshot::channel();
        let (approval_id, handoff) = {
            let mut inner = control_plane.lock_broker();
            let (approval_id, _) = inner.state.submit_prepared(prepared, now_unix_u64())?;
            inner.waiters.insert(approval_id, waiter);
            let handoff = inner.commit_decision(approval_id, &resolution);
            (approval_id, handoff)
        };
        let answer = control_plane
            .give_up(approval_id, &mut waiter_rx, "approval request timed out")
            .await;
        Ok((answer.outcome, matches!(handoff, Handoff::Settled(true))))
    }

    /// Commits `decision` for a waiting requester, which then gives up before anything else
    /// happens. Returns what the requester is answered and whether the decision reached it.
    async fn give_up_after_commit(
        decision: ApprovalOutcome,
    ) -> Result<(ApprovalOutcome, bool), Box<dyn Error>> {
        const LIMIT: Duration = Duration::from_secs(30);
        let store = StoreHandle::open(&StoreConfig::InMemory)?;
        let redactor = Arc::new(Redactor::new()?);
        let control_plane = Arc::new(ControlPlane::new(store, redactor, None, Vec::new())?);
        let (disconnect, disconnect_rx) = watch::channel(false);
        let permit = control_plane.try_acquire_pending_slot()?;
        let submitter = Arc::clone(&control_plane);
        let submit = tokio::spawn(async move {
            submitter
                .submit_approval(
                    status_request(),
                    disconnect_rx,
                    permit,
                    None,
                    (None, None),
                    (Caller::Unknown, |_| false),
                )
                .await
        });

        let resolution = ApprovalResolution {
            outcome: decision,
            reason: None,
            resolved_at_ms: now_unix_u64(),
        };
        let deadline = Instant::now() + LIMIT;
        let handoff = loop {
            {
                let mut inner = control_plane.lock_broker();
                if let Some(id) = inner.waiters.keys().next().copied() {
                    break inner.commit_decision(id, &resolution);
                }
            }
            assert!(Instant::now() < deadline, "the submission never waited");
            tokio::task::yield_now().await;
        };
        disconnect.send(true)?;

        let reply = submit.await?;
        let DaemonMessage::ApprovalSubmissionOutcome { outcome, .. } = reply else {
            return Err(format!("unexpected reply: {reply:?}").into());
        };
        let delivered = match handoff {
            Handoff::Settled(delivered) => delivered,
            Handoff::Unsent(waiter) => waiter.send(resolution).is_ok(),
        };
        Ok((outcome, delivered))
    }

    /// The history records what `delivered` says, so it must match the answer.
    #[tokio::test]
    async fn a_requester_that_gave_up_gets_a_committed_refusal_but_never_an_unsent_approval()
    -> Result<(), Box<dyn Error>> {
        assert_eq!(
            give_up_after_commit(ApprovalOutcome::Approved).await?,
            (ApprovalOutcome::TimedOut, false)
        );
        assert_eq!(
            give_up_after_commit(ApprovalOutcome::Denied).await?,
            (ApprovalOutcome::Denied, true)
        );
        assert_eq!(
            refuse_then_give_up().await?,
            (ApprovalOutcome::Denied, true)
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_submission_dropped_while_it_is_stored_sends_the_history_notice()
    -> Result<(), Box<dyn Error>> {
        const LIMIT: Duration = Duration::from_secs(30);
        let store = StoreHandle::open(&StoreConfig::InMemory)?;
        let redactor = Arc::new(Redactor::new()?);
        let control_plane = Arc::new(ControlPlane::new(store, redactor, None, Vec::new())?);
        let (_disconnect, disconnect_rx) = watch::channel(false);

        // One poll stops at the store write. Repeated in case the write had already finished.
        loop {
            let request = SubmitApprovalRequest {
                pane_id: None,
                agent_kind: "codex".to_owned(),
                hook_event: "PreToolUse".to_owned(),
                summary: "Inspect status".to_owned(),
                redacted_command: "git status".to_owned(),
                payload_sha256: [7; 32],
                risk_level: ApprovalRiskLevel::Normal,
                reason: "routine check".to_owned(),
                timeout_ms: 30_000,
            };
            let permit = control_plane.try_acquire_pending_slot()?;
            let mut submit = Box::pin(control_plane.submit_approval(
                request,
                disconnect_rx.clone(),
                permit,
                None,
                (None, None),
                (Caller::Unknown, |_| false),
            ));
            let _ = submit
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
            let storing = !control_plane.lock_broker().persisting.is_empty();
            drop(submit);
            if storing {
                break;
            }
            // Refills the task budget, without which a poll can stop before the write.
            tokio::task::yield_now().await;
        }

        let (outbound, receiver) = ClientOutbound::channel();
        let _registration = control_plane.register_client(1, outbound);
        let (writer, mut reader) = tokio::io::duplex(4096);
        tokio::spawn(receiver.run_writer(writer));
        let notice = tokio::time::timeout(LIMIT, async {
            while let Some((_, frame)) = read_framed::<_, DaemonMessage>(&mut reader).await? {
                if let DaemonMessage::HookEventNotice(notice) = frame.payload {
                    return Ok(Some(notice));
                }
            }
            Ok::<_, DaemonError>(None)
        })
        .await??;
        assert_eq!(notice.map(|notice| notice.pane_id), Some(PaneId(0)));
        Ok(())
    }

    /// Reads nothing below `/data/me/nas` once the flag is set, until the sender is dropped.
    fn scans_with_a_mount() -> (DecisionScans, Arc<AtomicBool>, mpsc::Sender<()>) {
        let (release, blocked) = mpsc::channel::<()>();
        let blocked = StdMutex::new(blocked);
        let stalled = Arc::new(AtomicBool::new(false));
        let stall = Arc::clone(&stalled);
        let mut scans = DecisionScans::new(Vec::new());
        scans.read = Arc::new(move |root, _| {
            if !root.starts_with("/data/me/nas") || !stall.load(Ordering::SeqCst) {
                return vec![notice_ask("ok", root.display().to_string(), "", 1)];
            }
            if let Ok(blocked) = blocked.lock() {
                let _ = blocked.recv_timeout(Duration::from_secs(30));
            }
            Vec::new()
        });
        (scans, stalled, release)
    }

    /// One asks request with pane `n` in the `n`th directory.
    async fn asks_from(
        scans: &DecisionScans,
        redactor: &Arc<Redactor>,
        cwds: &[&str],
    ) -> Vec<PendingAskSummary> {
        let panes: Vec<PaneCwd> = (1..)
            .map(PaneId)
            .zip(cwds.iter().map(PathBuf::from))
            .collect();
        let roots: BTreeSet<PathBuf> = panes.iter().map(|(_, cwd)| cwd.clone()).collect();
        let roots: Vec<PathBuf> = roots.into_iter().collect();
        scans.collect(&roots, &panes, redactor, 1).await
    }

    /// Asks until every directory in `read` has been read.
    async fn wait_until_read(
        scans: &DecisionScans,
        redactor: &Arc<Redactor>,
        cwds: &[&str],
        read: &[&str],
    ) -> Vec<PendingAskSummary> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let asks = asks_from(scans, redactor, cwds).await;
            if read
                .iter()
                .all(|dir| asks.iter().any(|ask| ask.title == *dir))
            {
                return asks;
            }
            assert!(Instant::now() < deadline, "never read: {asks:?}");
            tokio::task::yield_now().await;
        }
    }

    fn stuck_scans(scans: &DecisionScans) -> usize {
        let book = scans
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let monitors = book.monitors.values();
        monitors
            .filter(|scanned| scanned.monitor.is_in_use())
            .count()
    }

    #[tokio::test]
    async fn a_pane_walking_a_stalled_mount_holds_back_only_itself() -> Result<(), Box<dyn Error>> {
        let redactor = Arc::new(Redactor::new()?);
        let (mut scans, stalled, release) = scans_with_a_mount();
        scans.workspace_roots.push(PathBuf::from("/data/me/ws"));
        // Read while the mount answers, so their monitors are kept.
        let visited: Vec<String> = (0..8).map(|dir| format!("/data/me/nas/{dir}")).collect();
        for cwd in &visited {
            wait_until_read(&scans, &redactor, &[cwd], &[cwd]).await;
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        while stuck_scans(&scans) > 0 {
            assert!(Instant::now() < deadline, "healthy scans never ended");
            tokio::task::yield_now().await;
        }

        stalled.store(true, Ordering::SeqCst);
        let mut last = Vec::new();
        for cwd in &visited {
            asks_from(&scans, &redactor, &[cwd]).await;
            last = asks_from(&scans, &redactor, &[cwd]).await;
        }
        assert_eq!(stuck_scans(&scans), MAX_LEFT_SCANS);
        // Over the limit, what was read before still shows.
        assert!(last.iter().any(|ask| ask.title == "/data/me/nas/7"));

        // Another pane in a stuck directory takes nothing off the first one's count.
        let both = ["/data/me/nas/new", "/data/me/nas/0"];
        let asks = asks_from(&scans, &redactor, &both).await;
        assert_eq!(stuck_scans(&scans), MAX_LEFT_SCANS);
        assert!(
            asks.iter()
                .any(|ask| ask.title.contains("1 folder not read"))
        );
        // That pane has its own limit, and a healthy directory is still read.
        for dir in 0..=MAX_LEFT_SCANS {
            let cwd = format!("/data/me/nas/other/{dir}");
            asks_from(&scans, &redactor, &["/data/me/nas/new", &cwd]).await;
        }
        assert_eq!(stuck_scans(&scans), 2 * MAX_LEFT_SCANS);
        // A third pane: the first two are at their limits.
        let both = ["/data/me/nas/new", "/data/me/nas/new", "/data/me/project"];
        wait_until_read(&scans, &redactor, &both, &["/data/me/project"]).await;
        // A workspace root is read even when the only pane in it is at its limit.
        wait_until_read(&scans, &redactor, &["/data/me/ws"], &["/data/me/ws"]).await;

        drop(release);
        Ok(())
    }

    #[test]
    fn pack_lines_never_displace_other_asks_and_follow_current_roots() {
        let current = PathBuf::from("current");
        let pack = |key: &str, root: Option<&PathBuf>| PackAsk {
            roots: root.into_iter().cloned().collect(),
            ..notice_ask(key, key.to_owned(), "", 1).into()
        };
        let old = PathBuf::from("closed");
        let lines = || {
            vec![
                pack("notice", None),
                pack("old", Some(&old)),
                pack("a", Some(&current)),
                pack("b", Some(&current)),
            ]
        };
        for others in [0, MAX_PENDING_ASKS - 2, MAX_PENDING_ASKS] {
            let core: Vec<_> = (0..others)
                .map(|index| notice_ask(&index.to_string(), "core".to_owned(), "", 1))
                .collect();
            let mut asks = core.clone();
            let scan = PackScan {
                asks: lines(),
                ..PackScan::default()
            };
            append_pack_asks(&mut asks, scan, std::slice::from_ref(&current), 1);

            assert!(asks.len() <= MAX_PENDING_ASKS);
            let ids = |list: &[PendingAskSummary]| -> Vec<String> {
                list.iter().map(|ask| ask.ask_id.clone()).collect()
            };
            assert_eq!(ids(&asks[..others]), ids(&core));
            assert!(asks.iter().all(|ask| ask.title != "old"));
            let said_cut = asks
                .iter()
                .any(|ask| ask.title.contains("not shown") || ask.detail.contains("not shown"));
            assert_eq!(said_cut, others > 0, "{others} other asks");
        }
    }
}
