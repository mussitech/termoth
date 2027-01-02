use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, Weak};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use interprocess::local_socket::tokio::prelude::*;
use termoth_protocol::{
    APPROVAL_POLICY_MIN_MINOR, AgentReport, AppPresence, ApprovalDecision, ApprovalId,
    ApprovalLevel, ApprovalPolicyRequest, ClientMessage, ClientRequest, DaemonMessage, FindOutcome,
    HookDetail, KeyEvent, MAX_FIND_QUERY_BYTES, MAX_MTHOP_PEERS, MthopResumeOutcome,
    MthopResumeRefusal, PROTOCOL_MAJOR, PROTOCOL_MINOR, PaneId, PanePidInfo, PaneStatus, PaneWait,
    SpawnPaneRequest,
};
use termoth_redact::Redactor;
use termoth_timeline::MAX_PENDING_APPROVALS;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::approval_policy::{Caller, Resolver};
use crate::apps::Apps;
use crate::control_plane::{
    ControlPlane, MthopWatcherHandle, refused_at_shutdown, sanitize_ipc_error_message,
};
use crate::cwd_probe::{CwdProbes, Unused};
use crate::mthop_dismiss::MthopDismisser;
use crate::mthop_forget::MthopForgetter;
use crate::mthop_quota::MthopQuotaReader;
use crate::mthop_resume::MthopResumer;
use crate::pane_actor::{
    ClientId, PaneHandle, PaneSpawnParams, normalize_local_cwd, validate_spawn_request,
    validate_terminal_size,
};
use crate::pane_start::PaneStarts;
use crate::peer_pane::{PeerLocator, caller_of};
use crate::settings::LiveSettings;
use crate::store_worker::StoreHandle;
use crate::transport::{
    BoundListener, ClientOutbound, EndpointClaim, IpcEndpoint, OutboundStatus, SharedStream,
    peer_pid, read_framed,
};
use crate::{DaemonConfig, DaemonError};

const MAX_KEY_EVENT_LEN: usize = 64;
const MAX_INFLIGHT_SUBMITS_PER_CONN: usize = 16;
/// Shared by forget, resume and close requests, which start programs.
const MAX_INFLIGHT_FORGETS_PER_CONN: usize = 4;
/// Apart from the other `mthop` requests: a quota read is slow and must not hold them up.
const MAX_INFLIGHT_QUOTA_PER_CONN: usize = 2;
/// Apart too: asking whether questions can be closed must not use up the slots that close them.
const MAX_INFLIGHT_DISMISS_SUPPORT_PER_CONN: usize = 2;
/// A new search of a pane ends the one before, so only searches of many panes, or replies the
/// client does not read, hold several of these.
const MAX_INFLIGHT_FINDS_PER_CONN: usize = 16;
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(25);
const SUBMIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Soft limit on open files that the daemon asks for. At 64 panes and 64 clients it holds about
/// 400 descriptors, and macOS may start a process with 256. Programs in panes inherit the value,
/// so it is no higher than what `select()` can take.
#[cfg(unix)]
const OPEN_FILE_LIMIT: u64 = 1024;

#[derive(Default)]
struct PaneRegistry {
    shutting_down: bool,
    live: BTreeMap<PaneId, PaneHandle>,
    closing: BTreeMap<PaneId, PaneHandle>,
    /// What [`ClientMessage::SpawnPaneTagged`] called each live pane.
    tags: BTreeMap<PaneId, u64>,
}

struct DaemonState {
    config: DaemonConfig,
    store: StoreHandle,
    redactor: Arc<Redactor>,
    control_plane: Arc<ControlPlane>,
    cwd_probes: CwdProbes,
    pane_starts: PaneStarts,
    /// One [`DaemonState::spawn_tagged`] at a time per tag. Held by those who wait, so a start
    /// that fails or is dropped leaves nothing behind.
    tag_orders: StdMutex<BTreeMap<u64, Weak<tokio::sync::Mutex<()>>>>,
    panes: StdMutex<PaneRegistry>,
    pane_slots: Arc<Semaphore>,
    peer_locator: Arc<PeerLocator>,
    mthop_forgetter: Arc<MthopForgetter>,
    mthop_resumer: Arc<MthopResumer>,
    mthop_quota: MthopQuotaReader,
    mthop_dismisser: Arc<MthopDismisser>,
    connection_slots: Arc<Semaphore>,
    apps: Apps,
    next_pane_id: AtomicU64,
    instance_id: u64,
    next_client_id: AtomicU64,
    settings: LiveSettings,
    exited_tx: mpsc::UnboundedSender<PaneId>,
    shutdown_requested: AtomicBool,
    shutdown_notify: Notify,
    connections_draining: AtomicBool,
    connections_drain_notify: Notify,
}

impl DaemonState {
    fn lock_panes(&self) -> MutexGuard<'_, PaneRegistry> {
        self.panes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn request_shutdown(&self) {
        if !self.shutdown_requested.swap(true, Ordering::AcqRel) {
            self.shutdown_notify.notify_waiters();
        }
    }

    fn begin_connection_drain(&self) {
        if !self.connections_draining.swap(true, Ordering::AcqRel) {
            self.connections_drain_notify.notify_waiters();
        }
    }

    async fn spawn_pane(
        &self,
        request: SpawnPaneRequest,
        initial_title: Option<String>,
        tag: Option<u64>,
    ) -> Result<PaneId, DaemonError> {
        if self.shutdown_requested.load(Ordering::Acquire) {
            return Err(DaemonError::ShuttingDown);
        }
        validate_spawn_request(&request, initial_title.as_deref())?;

        let pane_slot_permit = self
            .pane_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| DaemonError::LimitExceeded("maximum live pane limit reached"))?;

        let requested = match request.cwd.as_deref().map(normalize_local_cwd) {
            Some(Some(dir)) => Some(self.cwd_probes.find_dir(PathBuf::from(dir)).await),
            Some(None) => Some(Err(Unused::Invalid)),
            None => None,
        };
        // Registered before the check, so no later request to stop is missed.
        let shutdown_notified = self.shutdown_notify.notified();
        tokio::pin!(shutdown_notified);
        shutdown_notified.as_mut().enable();
        // The daemon may have been told to stop during that wait.
        if self.shutdown_requested.load(Ordering::Acquire) {
            return Err(DaemonError::ShuttingDown);
        }

        let pane_id = PaneId(self.next_pane_id.fetch_add(1, Ordering::Relaxed));
        if let Some(Err(cause)) = &requested {
            tracing::info!(
                %pane_id,
                ?cause,
                "spawn cwd not used; starting in the default directory"
            );
        }
        let cwd = requested.and_then(Result::ok);
        let params = PaneSpawnParams {
            pane_id,
            request,
            cwd,
            initial_title,
            pane_config: self.settings.pane_config(self.config.pane_config),
            pty_grace_period_ms: self.config.pty_grace_period_ms,
            idle_compress_after: self.config.idle_compress_after,
            dec2026_max_hold: self.config.dec2026_max_hold,
            max_subscribers: self.config.max_subscribers_per_pane,
            pane_slot_permit,
            store: self.store.clone(),
            control_plane: Arc::clone(&self.control_plane),
            redactor: Arc::clone(&self.redactor),
            exited_tx: self.exited_tx.clone(),
        };
        // A stop does not wait for the process to start.
        let handle = tokio::select! {
            biased;
            () = &mut shutdown_notified => return Err(DaemonError::ShuttingDown),
            spawned = PaneHandle::spawn(params, &self.pane_starts) => spawned?,
        };

        // Synchronously register the spawned handle BEFORE any `.await` so `abort_all()` during
        // shutdown can never drop a live `PaneHandle` before it is tracked for reaping.
        let closing_handle = {
            let mut reg = self.lock_panes();
            if reg.shutting_down || self.shutdown_requested.load(Ordering::Acquire) {
                reg.closing.insert(pane_id, handle.clone());
                Some(handle)
            } else {
                // One that ended already has had its exit handled, and would stay for good.
                if !handle.has_ended() {
                    reg.live.insert(pane_id, handle);
                    // Together with the pane: a list never shows one of them without the other.
                    if let Some(tag) = tag {
                        reg.tags.retain(|_, has| *has != tag);
                        reg.tags.insert(pane_id, tag);
                    }
                }
                None
            }
        };
        if let Some(handle) = closing_handle {
            let _ = handle.close(true).await;
            self.finish_close_pane(pane_id);
            return Err(DaemonError::ShuttingDown);
        }
        Ok(pane_id)
    }

    /// [`Self::spawn_pane`] for a tag, which has one live pane at most: the first request starts
    /// it, and one that comes meanwhile or later gets that pane. Its size, folder, program and
    /// environment are checked and not applied.
    async fn spawn_tagged(
        &self,
        request: SpawnPaneRequest,
        tag: u64,
    ) -> Result<PaneId, DaemonError> {
        if self.shutdown_requested.load(Ordering::Acquire) {
            return Err(DaemonError::ShuttingDown);
        }
        validate_spawn_request(&request, None)?;
        let order = self.tag_order(tag);
        let _held = order.lock().await;
        if let Some(pane_id) = self.live_pane_tagged(tag).await {
            return Ok(pane_id);
        }
        self.spawn_pane(request, None, Some(tag)).await
    }

    fn tag_order(&self, tag: u64) -> Arc<tokio::sync::Mutex<()>> {
        let mut orders = self
            .tag_orders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        orders.retain(|_, order| order.strong_count() > 0);
        if let Some(order) = orders.get(&tag).and_then(Weak::upgrade) {
            return order;
        }
        let order = Arc::default();
        orders.insert(tag, Arc::downgrade(&order));
        order
    }

    /// The pane of `tag` whose process has not ended.
    async fn live_pane_tagged(&self, tag: u64) -> Option<PaneId> {
        let (pane_id, handle) = {
            let reg = self.lock_panes();
            let (&pane_id, _) = reg.tags.iter().find(|&(_, &has)| has == tag)?;
            (pane_id, reg.live.get(&pane_id)?.clone())
        };
        let summary = handle.summary().await.ok()?;
        (!matches!(summary.status, PaneStatus::Exited { .. })).then_some(pane_id)
    }

    fn get_pane(&self, pane_id: PaneId) -> Option<PaneHandle> {
        self.lock_panes().live.get(&pane_id).cloned()
    }

    /// Whether this daemon runs that pane, one being closed included. An approval or event that
    /// names any other is kept as of no pane: an id not yet given out would pass to a later pane.
    // shortcut: a pane is listed only once its start returns, so a hook run faster than that would
    // lose its pane; list it before the start if that is ever seen.
    fn has_pane(&self, pane_id: PaneId) -> bool {
        let reg = self.lock_panes();
        reg.live.contains_key(&pane_id) || reg.closing.contains_key(&pane_id)
    }

    fn begin_close_pane(&self, pane_id: PaneId) -> Option<PaneHandle> {
        let mut reg = self.lock_panes();
        let handle = reg.live.remove(&pane_id)?;
        reg.tags.remove(&pane_id);
        reg.closing.insert(pane_id, handle.clone());
        // Under the panes' lock, so no client sees the pane closing and still approves.
        self.control_plane.refuse_approvals_for(pane_id);
        Some(handle)
    }

    fn finish_close_pane(&self, pane_id: PaneId) {
        self.lock_panes().closing.remove(&pane_id);
    }

    async fn list_panes(&self) -> Vec<termoth_protocol::PaneSummary> {
        let handles: Vec<PaneHandle> = self.lock_panes().live.values().cloned().collect();
        let mut summaries = Vec::with_capacity(handles.len());
        for handle in handles {
            if let Ok(summary) = handle.summary().await {
                summaries.push(summary);
            }
        }
        summaries
    }

    /// Asks no pane actor, so that a closing one holds up nothing.
    fn agent_states(&self) -> (Vec<AgentReport>, Vec<PaneWait>) {
        let mut reports = Vec::new();
        let mut waits = Vec::new();
        for (&pane_id, handle) in &self.lock_panes().live {
            let (activity, since_ms) = handle.turn_state();
            reports.extend(activity.map(|activity| AgentReport { pane_id, activity }));
            waits.extend(since_ms.map(|since_ms| PaneWait { pane_id, since_ms }));
        }
        (reports, waits)
    }

    fn list_pane_pids(&self) -> Vec<PanePidInfo> {
        let reg = self.lock_panes();
        reg.live
            .iter()
            .map(|(&pane_id, handle)| PanePidInfo {
                pane_id,
                shell_pid: handle.shell_pid(),
            })
            .collect()
    }
}

/// Persistent headless terminal daemon server (`termothd`).
///
/// Owns the local IPC listener, pane actor registry, tracked connection tasks, and serialized
/// SQLite store worker. Disconnecting UI or CLI clients detaches subscriptions without terminating
/// running panes.
pub struct DaemonServer {
    listener: BoundListener,
    state: Arc<DaemonState>,
    exited_rx: mpsc::UnboundedReceiver<PaneId>,
    connections: JoinSet<()>,
    mthop_watcher: Option<MthopWatcherHandle>,
}

impl fmt::Debug for DaemonServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonServer")
            .field("endpoint", self.listener.endpoint())
            .field("active_connections", &self.connections.len())
            .field("mthop_watcher", &self.mthop_watcher)
            .finish_non_exhaustive()
    }
}

impl DaemonServer {
    /// Takes ownership of the IPC endpoint and the database, opens the store, and only then
    /// listens for clients.
    ///
    /// Nothing is written to a database this process does not own: a taken endpoint fails with
    /// [`DaemonError::AlreadyRunning`] and a database owned by another daemon with
    /// [`DaemonError::DatabaseInUse`]. Until the store is ready clients find no listener, and a
    /// store that fails to open never creates one.
    pub async fn bind(config: DaemonConfig) -> Result<Self, DaemonError> {
        let redactor = Arc::new(Redactor::new()?);
        // Claimed first, so a duplicate daemon learns it should connect instead.
        let claim = EndpointClaim::acquire(config.endpoint.clone()).await?;
        let store = StoreHandle::open(&config.store)?;
        #[cfg(unix)]
        raise_open_file_limit();
        let started = ControlPlane::new(
            store.clone(),
            Arc::clone(&redactor),
            config.mthop_db_path.clone(),
            config.workspace_roots.clone(),
        )
        .map(|control_plane| {
            control_plane.with_packs(config.packs_dir.clone(), config.pack_scan_interval)
        })
        .and_then(|control_plane| Ok((Arc::new(control_plane), claim.listen()?)));
        let (control_plane, listener) = match started {
            Ok(started) => started,
            Err(err) => {
                // Release the database before reporting, so a retry can open it.
                let _ = store.close().await;
                return Err(err);
            }
        };
        let (exited_tx, exited_rx) = mpsc::unbounded_channel();

        let pane_slots = Arc::new(Semaphore::new(config.max_panes.max(1)));
        let connection_slots = Arc::new(Semaphore::new(config.max_connections.max(1)));
        let mthop_watcher = control_plane.start_mthop_watcher();
        let mthop_resumer = Arc::new(MthopResumer::new(config.mthop_db_path.clone()));
        let mthop_quota =
            MthopQuotaReader::new(config.mthop_db_path.clone(), Arc::clone(&redactor));
        let mthop_dismisser = Arc::new(MthopDismisser::new(
            config.mthop_db_path.clone(),
            Arc::clone(&redactor),
        ));
        let mthop_forgetter = Arc::new(MthopForgetter::new(
            config.mthop_db_path.clone(),
            Arc::clone(&redactor),
        ));

        let instance_id = random_instance_id();
        let state = Arc::new(DaemonState {
            config,
            store,
            redactor,
            control_plane,
            cwd_probes: CwdProbes::default(),
            pane_starts: PaneStarts::for_daemon(instance_id),
            tag_orders: StdMutex::default(),
            panes: StdMutex::new(PaneRegistry::default()),
            pane_slots,
            peer_locator: Arc::new(PeerLocator::new()),
            mthop_forgetter,
            mthop_resumer,
            mthop_quota,
            mthop_dismisser,
            connection_slots,
            apps: Apps::default(),
            next_pane_id: AtomicU64::new(1),
            next_client_id: AtomicU64::new(1),
            instance_id,
            settings: LiveSettings::default(),
            exited_tx,
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            connections_draining: AtomicBool::new(false),
            connections_drain_notify: Notify::new(),
        });

        Ok(Self {
            listener,
            state,
            exited_rx,
            connections: JoinSet::new(),
            mthop_watcher,
        })
    }

    /// Returns the bound local IPC endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &IpcEndpoint {
        self.listener.endpoint()
    }

    /// Runs the daemon accept loop until `shutdown_rx` resolves or a client issues
    /// `ClientMessage::Shutdown`, then gracefully aborts active connections, closes all panes via
    /// Drain-on-Close, flushes SQLite writes, and removes the Unix socket file.
    pub async fn serve_until(
        mut self,
        mut shutdown_rx: oneshot::Receiver<()>,
    ) -> Result<(), DaemonError> {
        tracing::info!(endpoint = %self.listener.endpoint(), "termothd listening");

        loop {
            // Register the shutdown waiter BEFORE reading `shutdown_requested` so a concurrent
            // `request_shutdown()` can never slip between the load and `tokio::select!`.
            let shutdown_notified = self.state.shutdown_notify.notified();
            tokio::pin!(shutdown_notified);
            shutdown_notified.as_mut().enable();

            if self.state.shutdown_requested.load(Ordering::Acquire) {
                break;
            }

            tokio::select! {
                biased;

                _ = &mut shutdown_rx => {
                    self.state.request_shutdown();
                    break;
                }

                () = &mut shutdown_notified => {
                    break;
                }

                Some(_) = self.connections.join_next(), if !self.connections.is_empty() => {}

                maybe_exited = self.exited_rx.recv() => {
                    if let Some(pane_id) = maybe_exited {
                        {
                            let mut reg = self.state.lock_panes();
                            reg.live.remove(&pane_id);
                            reg.closing.remove(&pane_id);
                            reg.tags.remove(&pane_id);
                        }
                        // A locked database holds this for seconds per ask. Shutdown does not
                        // wait: it refuses the asks left over and saves them itself, under one
                        // limit for all.
                        let control_plane = Arc::clone(&self.state.control_plane);
                        control_plane.refuse_approvals_for(pane_id);
                        let superseded = control_plane.supersede_for_pane(pane_id, "pane exited");
                        tokio::pin!(superseded);
                        tokio::select! {
                            biased;
                            _ = &mut shutdown_rx => self.state.request_shutdown(),
                            () = &mut shutdown_notified => {}
                            () = &mut superseded => continue,
                        }
                        // While the wait still holds its claims, so that none is released.
                        control_plane.refuse_all_pending();
                        break;
                    }
                }

                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok(stream) => {
                            match self.state.connection_slots.clone().try_acquire_owned() {
                                Ok(conn_permit) => {
                                    let state = Arc::clone(&self.state);
                                    self.connections.spawn(handle_connection(
                                        stream,
                                        state,
                                        conn_permit,
                                    ));
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        max_connections = self.state.config.max_connections,
                                        "rejecting IPC connection: maximum concurrent connection limit reached"
                                    );
                                    drop(stream);
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "IPC accept error");
                            let backoff_shutdown = self.state.shutdown_notify.notified();
                            tokio::pin!(backoff_shutdown);
                            backoff_shutdown.as_mut().enable();
                            if self.state.shutdown_requested.load(Ordering::Acquire) {
                                break;
                            }
                            tokio::select! {
                                biased;
                                _ = &mut shutdown_rx => {
                                    self.state.request_shutdown();
                                    break;
                                }
                                () = backoff_shutdown => {
                                    break;
                                }
                                () = tokio::time::sleep(ACCEPT_ERROR_BACKOFF) => {}
                            }
                        }
                    }
                }
            }
        }

        self.graceful_shutdown().await
    }

    async fn graceful_shutdown(mut self) -> Result<(), DaemonError> {
        // The socket stays this daemon's until its panes are gone and its database is closed, but
        // nobody is served any more.
        let listener = &self.listener;
        let teardown = async {
            // Mark shutdown under the pane registry lock before aborting connections so any
            // in-flight `spawn_pane` finishing its current poll registers into `closing`.
            self.state.lock_panes().shutting_down = true;
            self.state.request_shutdown();

            // Refused before anything here waits, so that none can be approved meanwhile.
            self.state.control_plane.refuse_all_pending();

            if let Some(watcher) = self.mthop_watcher.take() {
                watcher.stop().await;
            }

            // Saved before draining connections, so SQLite records clean outcomes.
            self.state.control_plane.save_refusals().await;

            // Signal all tracked client connection tasks to flush in-flight replies (including
            // `ApprovalSubmissionOutcome`: see `refused_at_shutdown`) and close cleanly before draining `panes`.
            // Fall back to hard abort only if a connection stalls past `SUBMIT_DRAIN_TIMEOUT`.
            self.state.begin_connection_drain();
            let conn_drain = tokio::time::timeout(SUBMIT_DRAIN_TIMEOUT, async {
                while self.connections.join_next().await.is_some() {}
            })
            .await;
            if conn_drain.is_err() {
                self.connections.abort_all();
                while self.connections.join_next().await.is_some() {}
            }

            let (live_handles, closing_handles): (Vec<PaneHandle>, Vec<PaneHandle>) = {
                let mut reg = self.state.lock_panes();
                (
                    std::mem::take(&mut reg.live).into_values().collect(),
                    std::mem::take(&mut reg.closing).into_values().collect(),
                )
            };

            let close_timeout = Duration::from_millis(self.state.config.pty_grace_period_ms)
                .saturating_add(Duration::from_secs(5));

            // A start under way closes its own process; give it the time a pane gets.
            let starts_settled =
                tokio::time::timeout(close_timeout, self.state.pane_starts.settled());

            let mut close_tasks = Vec::with_capacity(live_handles.len() + closing_handles.len());
            for handle in live_handles.into_iter().chain(closing_handles) {
                close_tasks.push(tokio::spawn(async move {
                    let _ = tokio::time::timeout(close_timeout, handle.close_and_wait(false)).await;
                }));
            }
            for task in close_tasks {
                let _ = task.await;
            }

            // Commits queued writes and releases the database. On timeout the worker keeps the
            // database lock until it really stops.
            if tokio::time::timeout(Duration::from_secs(5), self.state.store.close())
                .await
                .is_err()
            {
                tracing::warn!("store close timed out; queued writes may be lost");
            }
            (starts_settled,)
        };
        let (starts_settled,) = tokio::select! {
            settled = teardown => settled,
            never = turn_away(listener) => match never {},
        };
        self.listener.cleanup_socket();
        drop(self.listener);
        // Last: a caller that gives up on this wait has lost nothing else of the shutdown.
        let _ = starts_settled.await;
        tracing::info!("termothd shutdown complete");
        Ok(())
    }
}

/// Closes each new connection at once while the daemon ends, so that an app started meanwhile does
/// not wait on one that serves nobody, and starts its own when the socket is gone.
async fn turn_away(listener: &BoundListener) -> Infallible {
    loop {
        match listener.accept().await {
            Ok(stream) => drop(stream),
            Err(_) => tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await,
        }
    }
}

/// Raises the soft limit on open files to [`OPEN_FILE_LIMIT`], or to the hard limit if that is
/// lower. Never lowers it.
#[cfg(unix)]
fn raise_open_file_limit() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    let limit = getrlimit(Resource::Nofile);
    let wanted = limit
        .maximum
        .map_or(OPEN_FILE_LIMIT, |hard| hard.min(OPEN_FILE_LIMIT));
    // `None` is no limit at all.
    if limit.current.is_some_and(|soft| soft < wanted) {
        let raised = Rlimit {
            current: Some(wanted),
            maximum: limit.maximum,
        };
        if let Err(err) = setrlimit(Resource::Nofile, raised) {
            tracing::warn!(error = %err, "failed to raise the open file limit");
        }
    }
}

/// An id for this daemon start, from the standard library's randomly keyed hasher. Not a secret.
pub(crate) fn random_instance_id() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos()),
    );
    hasher.finish()
}

/// Aborts a spawned connection writer task if the owning connection handler is cancelled or times
/// out waiting for the writer to drain.
struct WriterTaskGuard(Option<JoinHandle<()>>);

impl WriterTaskGuard {
    async fn finish_or_abort(mut self, timeout: Duration) {
        if let Some(mut handle) = self.0.take()
            && tokio::time::timeout(timeout, &mut handle).await.is_err()
        {
            handle.abort();
        }
    }
}

impl Drop for WriterTaskGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

enum DispatchOutcome {
    Reply(DaemonMessage),
    Handled,
    Disconnect,
}

/// What one connection holds of the panes.
struct ConnectionPanes {
    peer_pid: Option<u32>,
    /// When the connection was accepted, which its process had started before.
    connected_at_ms: u64,
    /// The pane id the client says its environment holds.
    declared_pane: Option<PaneId>,
    attached: HashSet<PaneId>,
    find_slots: Arc<Semaphore>,
    /// The protocol minor of the last request.
    peer_minor: u16,
}

/// Who resolves by a request any client may send. One older than the levels, outside every
/// terminal, may be the app of that time as well as a command line, so it is not called either.
fn other_resolver(state: &DaemonState, connection: &ConnectionPanes) -> Resolver {
    let caller = match caller(state, connection) {
        Caller::Outside if connection.peer_minor < APPROVAL_POLICY_MIN_MINOR => Caller::Unknown,
        caller => caller,
    };
    Resolver::Other(caller, connection.declared_pane)
}

/// Where a connection's process stands now, among the panes as they are now.
fn caller(state: &DaemonState, connection: &ConnectionPanes) -> Caller {
    caller_of(
        connection.peer_pid,
        connection.connected_at_ms,
        &state.list_pane_pids(),
        std::process::id(),
    )
}

/// Tells one client the level in force and each change of it. Only the newest is sent, and it is
/// retried while the client's queue is full, so that it is never left on a stricter one.
async fn tell_level(mut level: watch::Receiver<ApprovalLevel>, to: ClientOutbound) {
    loop {
        let now = *level.borrow_and_update();
        let told = DaemonMessage::ApprovalLevelChanged(now);
        match to.send_reply(0, told).await {
            Ok(OutboundStatus::Full) => {}
            Ok(OutboundStatus::Sent) => {
                if level.changed().await.is_err() {
                    break;
                }
            }
            Ok(OutboundStatus::Closed) | Err(_) => break,
        }
    }
}

async fn handle_connection(
    stream: LocalSocketStream,
    state: Arc<DaemonState>,
    _conn_permit: OwnedSemaphorePermit,
) {
    let client_id: ClientId = state.next_client_id.fetch_add(1, Ordering::Relaxed);
    let peer_pid = peer_pid(&stream);
    let mut reader = SharedStream::new(stream);
    let writer = reader.clone();
    let (outbound, outbound_rx) = ClientOutbound::channel();
    let writer_guard = WriterTaskGuard(Some(tokio::spawn(outbound_rx.run_writer(writer))));
    let client_guard = state
        .control_plane
        .register_client(client_id, outbound.clone());
    let (disconnect_tx, disconnect_rx) = watch::channel(false);
    let conn_submit_slots = Arc::new(Semaphore::new(MAX_INFLIGHT_SUBMITS_PER_CONN));
    let mut pending_submits: JoinSet<()> = JoinSet::new();
    let mut level_feed: JoinSet<()> = JoinSet::new();
    let conn_forget_slots = Arc::new(Semaphore::new(MAX_INFLIGHT_FORGETS_PER_CONN));
    let conn_quota_slots = Arc::new(Semaphore::new(MAX_INFLIGHT_QUOTA_PER_CONN));
    let conn_support_slots = Arc::new(Semaphore::new(MAX_INFLIGHT_DISMISS_SUPPORT_PER_CONN));
    let mut panes = ConnectionPanes {
        peer_pid,
        connected_at_ms: crate::store_worker::now_unix_u64(),
        declared_pane: None,
        attached: HashSet::new(),
        find_slots: Arc::new(Semaphore::new(MAX_INFLIGHT_FINDS_PER_CONN)),
        peer_minor: 0,
    };
    let mut shutdown_requested_by_client = false;

    'conn: loop {
        // Pin `read_framed` outside the inner `select!` loop so reaping a completed
        // `pending_submits` task NEVER cancels an in-progress frame read or discards partial
        // header/payload bytes on a multiplexed connection.
        let frame_res = {
            let drain_notified = state.connections_drain_notify.notified();
            tokio::pin!(drain_notified);
            drain_notified.as_mut().enable();
            if state.connections_draining.load(Ordering::Acquire) {
                break 'conn;
            }

            let mut read_fut = std::pin::pin!(read_framed::<_, ClientRequest>(&mut reader));
            loop {
                tokio::select! {
                    biased;
                    () = &mut drain_notified => break 'conn,
                    Some(_) = pending_submits.join_next(), if !pending_submits.is_empty() => {
                        continue;
                    }
                    res = &mut read_fut => break res,
                }
            }
        };

        match frame_res {
            Ok(Some((_lane, env))) => {
                let req_id = env.req_id;
                panes.peer_minor = env.proto_minor;
                if env.proto_minor >= APPROVAL_POLICY_MIN_MINOR && level_feed.is_empty() {
                    let level = state.control_plane.watch_level();
                    level_feed.spawn(tell_level(level, outbound.clone()));
                }
                let ClientRequest {
                    message,
                    hook_detail,
                    exact,
                    context,
                } = env.payload;
                match message {
                    ClientMessage::Shutdown => {
                        let _ = outbound
                            .send_reply(req_id, DaemonMessage::ShutdownAck)
                            .await;
                        shutdown_requested_by_client = true;
                        break;
                    }
                    ClientMessage::AppPresence(ask) => {
                        let (others, shutting_down) = state.apps.answer(client_id, ask);
                        let reply = DaemonMessage::AppPresence {
                            others,
                            shutting_down,
                        };
                        let sent = outbound.send_reply(req_id, reply).await;
                        // As for `Shutdown`: the reply is written before the daemon drains.
                        if shutting_down && ask == AppPresence::ShutdownIfLast {
                            shutdown_requested_by_client = true;
                            break;
                        }
                        if !matches!(sent, Ok(OutboundStatus::Sent)) {
                            break;
                        }
                    }
                    ClientMessage::SubmitApproval(mut request) => {
                        // Zero stays, to be refused as invalid.
                        request.pane_id = request
                            .pane_id
                            .filter(|id| id.0 == 0 || state.has_pane(*id));
                        // Gate both per-connection and global pending-approval concurrency
                        // BEFORE spawning a task or waiting on `submit_lock`.
                        let conn_permit = match Arc::clone(&conn_submit_slots).try_acquire_owned() {
                            Ok(permit) => permit,
                            Err(_) => {
                                let reply = DaemonMessage::Error {
                                    code: "too_many_pending_submits".to_owned(),
                                    message: format!(
                                        "maximum in-flight approval submissions per connection reached ({MAX_INFLIGHT_SUBMITS_PER_CONN})"
                                    ),
                                };
                                match outbound.send_reply(req_id, reply).await {
                                    Ok(OutboundStatus::Sent) => continue,
                                    Ok(OutboundStatus::Full | OutboundStatus::Closed) | Err(_) => {
                                        break;
                                    }
                                }
                            }
                        };
                        let pending_permit = match state.control_plane.try_acquire_pending_slot() {
                            Ok(permit) => permit,
                            Err(_) => {
                                drop(conn_permit);
                                let reply = DaemonMessage::Error {
                                    code: "pending_approvals_full".to_owned(),
                                    message: format!(
                                        "maximum pending approval capacity reached ({MAX_PENDING_APPROVALS})"
                                    ),
                                };
                                match outbound.send_reply(req_id, reply).await {
                                    Ok(OutboundStatus::Sent) => continue,
                                    Ok(OutboundStatus::Full | OutboundStatus::Closed) | Err(_) => {
                                        break;
                                    }
                                }
                            }
                        };

                        // Spawn blocking approval waits onto the connection's `JoinSet` so
                        // this connection (and every other connection) stays responsive for
                        // `ResolveApproval`, `ListPendingAsks`, and disconnect detection.
                        let asker = caller(&state, &panes);
                        let cp = Arc::clone(&state.control_plane);
                        let listed = Arc::clone(&state);
                        let refusal = refused_at_shutdown(&request.agent_kind, &request.hook_event);
                        let out = outbound.clone();
                        let disc = disconnect_rx.clone();
                        pending_submits.spawn(async move {
                            let _conn_permit = conn_permit;
                            // Dropping a submission cleans it up, as on any lost connection.
                            let reply = tokio::select! {
                                biased;
                                reply = cp.submit_approval(
                                    request,
                                    disc,
                                    pending_permit,
                                    hook_detail,
                                    (exact, context),
                                    (asker, move |pane_id| !listed.has_pane(pane_id)),
                                ) => reply,
                                () = cp.shutdown_grace_elapsed() => {
                                    tracing::warn!(
                                        "refused an approval still unanswered at shutdown"
                                    );
                                    refusal
                                }
                            };
                            let _ = out.send_reply(req_id, reply).await;
                        });
                    }
                    ClientMessage::ForgetMthopSessions { sessions } => {
                        let slot = if sessions.len() > MAX_MTHOP_PEERS {
                            Err((
                                "too_many_sessions",
                                format!("at most {MAX_MTHOP_PEERS} sessions in one request"),
                            ))
                        } else {
                            Arc::clone(&conn_forget_slots)
                                .try_acquire_owned()
                                .map_err(|_| {
                                    (
                                        "too_many_pending_forgets",
                                        format!(
                                            "maximum in-flight forget requests per connection reached ({MAX_INFLIGHT_FORGETS_PER_CONN})"
                                        ),
                                    )
                                })
                        };
                        let slot = match slot {
                            Ok(slot) => slot,
                            Err((code, message)) => {
                                drop(sessions);
                                let reply = DaemonMessage::Error {
                                    code: code.to_owned(),
                                    message,
                                };
                                match outbound.send_reply(req_id, reply).await {
                                    Ok(OutboundStatus::Sent) => continue,
                                    Ok(OutboundStatus::Full | OutboundStatus::Closed) | Err(_) => {
                                        break;
                                    }
                                }
                            }
                        };
                        // Runs a program, so it must not hold up this connection. Not tied to it
                        // either: what was confirmed still happens if the client leaves.
                        let forgetter = Arc::clone(&state.mthop_forgetter);
                        let out = outbound.clone();
                        tokio::spawn(async move {
                            let _slot = slot;
                            let results = forgetter.forget(sessions).await;
                            let reply = DaemonMessage::MthopSessionsForgotten { results };
                            let _ = out.send_reply(req_id, reply).await;
                        });
                    }
                    msg @ (ClientMessage::ResumeMthopSession { .. }
                    | ClientMessage::ResumeMthopSessionOn { .. }
                    | ClientMessage::ReadMthopQuota { .. }
                    | ClientMessage::ReadMthopDismissSupport
                    | ClientMessage::DismissMthopQuestions { .. }) => {
                        // The quota and the close support have limits of their own; the rest share
                        // the forget requests'.
                        let slots = match msg {
                            ClientMessage::ReadMthopQuota { .. } => &conn_quota_slots,
                            ClientMessage::ReadMthopDismissSupport => &conn_support_slots,
                            _ => &conn_forget_slots,
                        };
                        let Ok(slot) = Arc::clone(slots).try_acquire_owned() else {
                            let reply = DaemonMessage::Error {
                                code: "too_many_pending_mthop".to_owned(),
                                message: "too many mthop requests in flight".to_owned(),
                            };
                            match outbound.send_reply(req_id, reply).await {
                                Ok(OutboundStatus::Sent) => continue,
                                Ok(OutboundStatus::Full | OutboundStatus::Closed) | Err(_) => {
                                    break;
                                }
                            }
                        };
                        // Starts programs, so it must not hold up this connection.
                        let state = Arc::clone(&state);
                        let out = outbound.clone();
                        tokio::spawn(async move {
                            let _slot = slot;
                            if let Some(reply) = run_mthop_request(&state, msg).await {
                                let _ = out.send_reply(req_id, reply).await;
                            }
                        });
                    }
                    msg => {
                        match dispatch_client_message(
                            client_id,
                            req_id,
                            msg,
                            hook_detail,
                            &state,
                            &outbound,
                            &mut panes,
                        )
                        .await
                        {
                            DispatchOutcome::Reply(reply) => {
                                match outbound.send_reply(req_id, reply).await {
                                    Ok(OutboundStatus::Sent) => {}
                                    Ok(OutboundStatus::Full | OutboundStatus::Closed) | Err(_) => {
                                        tracing::debug!(
                                            client_id,
                                            "disconnecting stalled or closed IPC client"
                                        );
                                        break;
                                    }
                                }
                            }
                            DispatchOutcome::Handled => {}
                            DispatchOutcome::Disconnect => {
                                tracing::debug!(
                                    client_id,
                                    "disconnecting stalled IPC client after backpressure"
                                );
                                break;
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                // Clean disconnect by client.
                break;
            }
            Err(err) => {
                tracing::debug!(
                    client_id,
                    error = %err,
                    "disconnecting client after IPC framing/I/O error"
                );
                break;
            }
        }
    }

    state.apps.leave(client_id);

    // On client disconnect (as opposed to graceful daemon shutdown where `refuse_all_pending`
    // has already refused approvals), signal in-flight `SubmitApproval` tasks to expire
    // cleanly and commit `TimedOut` to SQLite before tearing down the connection.
    if !state.connections_draining.load(Ordering::Acquire) {
        let _ = disconnect_tx.send(true);
    }
    let drain_res = tokio::time::timeout(SUBMIT_DRAIN_TIMEOUT, async {
        while pending_submits.join_next().await.is_some() {}
    })
    .await;
    if drain_res.is_err() {
        pending_submits.abort_all();
        while pending_submits.join_next().await.is_some() {}
    }

    // Detach all pane subscriptions owned by this client WITHOUT closing any running panes.
    let attached_panes = panes.attached;
    if !attached_panes.is_empty() {
        let handles: Vec<PaneHandle> = {
            let reg = state.lock_panes();
            attached_panes
                .iter()
                .filter_map(|pane_id| reg.live.get(pane_id).cloned())
                .collect()
        };
        for handle in handles {
            handle.detach_nonblocking(client_id);
        }
    }

    // The writer ends once every sender is gone and its queue is written; the registration
    // holds one.
    level_feed.shutdown().await;
    drop(client_guard);
    drop(outbound);
    writer_guard
        .finish_or_abort(Duration::from_millis(500))
        .await;

    if shutdown_requested_by_client {
        state.request_shutdown();
    }
}

/// The requests that run programs; `None` for any other.
async fn run_mthop_request(state: &Arc<DaemonState>, msg: ClientMessage) -> Option<DaemonMessage> {
    let (session, size, account) = match msg {
        ClientMessage::ReadMthopDismissSupport => {
            let support = state.mthop_dismisser.support().await;
            return Some(DaemonMessage::MthopDismissSupport { support });
        }
        ClientMessage::DismissMthopQuestions { questions } => {
            let reply = state.mthop_dismisser.dismiss(questions).await;
            return Some(DaemonMessage::MthopQuestionsDismissed { reply });
        }
        ClientMessage::ReadMthopQuota { refresh } => {
            let quota = state.mthop_quota.read(refresh).await;
            return Some(DaemonMessage::MthopQuota { quota });
        }
        ClientMessage::ResumeMthopSession { session, size } => (session, size, None),
        ClientMessage::ResumeMthopSessionOn {
            session,
            size,
            account,
        } => (session, size, Some(account)),
        _ => return None,
    };
    let outcome = match account {
        Some(account) if !state.mthop_quota.accepts(&account) => {
            MthopResumeOutcome::Refused(MthopResumeRefusal::UnknownAccount)
        }
        account => {
            state
                .mthop_resumer
                .resume(
                    session,
                    account,
                    size,
                    &state.cwd_probes,
                    |pane_id| state.get_pane(pane_id).is_some(),
                    async |request| state.spawn_pane(request, None, None).await,
                )
                .await
        }
    };
    Some(DaemonMessage::MthopSessionResumed { outcome })
}

async fn dispatch_client_message(
    client_id: ClientId,
    req_id: u64,
    msg: ClientMessage,
    hook_detail: Option<HookDetail>,
    state: &Arc<DaemonState>,
    outbound: &ClientOutbound,
    panes: &mut ConnectionPanes,
) -> DispatchOutcome {
    match msg {
        ClientMessage::Ping => DispatchOutcome::Reply(DaemonMessage::Pong {
            proto_major: PROTOCOL_MAJOR,
            proto_minor: PROTOCOL_MINOR,
        }),
        ClientMessage::DaemonInfo => DispatchOutcome::Reply(DaemonMessage::DaemonInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            instance_id: state.instance_id,
        }),
        ClientMessage::ListPanes => {
            let panes = state.list_panes().await;
            DispatchOutcome::Reply(DaemonMessage::PaneList { panes })
        }
        ClientMessage::ReadAgentReports => {
            let (reports, _) = state.agent_states();
            DispatchOutcome::Reply(DaemonMessage::AgentReports { reports })
        }
        ClientMessage::ReadAgentStates => {
            let (reports, waits) = state.agent_states();
            DispatchOutcome::Reply(DaemonMessage::AgentStates { reports, waits })
        }
        ClientMessage::ListPanePids => {
            let panes = state.list_pane_pids();
            DispatchOutcome::Reply(DaemonMessage::PanePids {
                daemon_pid: std::process::id(),
                panes,
            })
        }
        ClientMessage::SpawnPane(request) => match state.spawn_pane(request, None, None).await {
            Ok(pane_id) => DispatchOutcome::Reply(DaemonMessage::PaneSpawned { pane_id }),
            Err(err) => DispatchOutcome::Reply(error_reply("spawn_failed", &err)),
        },
        ClientMessage::SpawnPaneWithTitle { request, title } => {
            match state.spawn_pane(request, title, None).await {
                Ok(pane_id) => DispatchOutcome::Reply(DaemonMessage::PaneSpawned { pane_id }),
                Err(err) => DispatchOutcome::Reply(error_reply("spawn_failed", &err)),
            }
        }
        ClientMessage::SpawnPaneTagged { request, tag } => {
            match state.spawn_tagged(request, tag).await {
                Ok(pane_id) => DispatchOutcome::Reply(DaemonMessage::PaneSpawned { pane_id }),
                Err(err) => DispatchOutcome::Reply(error_reply("spawn_failed", &err)),
            }
        }
        ClientMessage::ListPaneTags => {
            let tags = state.lock_panes().tags.clone().into_iter().collect();
            DispatchOutcome::Reply(DaemonMessage::PaneTags { tags })
        }
        ClientMessage::AttachPane { pane_id, size } => {
            let Some(handle) = state.get_pane(pane_id) else {
                return DispatchOutcome::Reply(pane_not_found_reply(pane_id));
            };
            match handle
                .attach(req_id, client_id, size, outbound.clone())
                .await
            {
                Ok(()) => {
                    panes.attached.insert(pane_id);
                    state.apps.join(client_id);
                    // `PaneActor::handle_attach` already enqueued `PaneAttached` onto `outbound`
                    // strictly ahead of any subsequent `RenderDelta`.
                    DispatchOutcome::Handled
                }
                Err(DaemonError::ClientBackpressure | DaemonError::Disconnected) => {
                    DispatchOutcome::Disconnect
                }
                // It ended after the look above.
                Err(DaemonError::PaneNotFound(_)) => {
                    DispatchOutcome::Reply(pane_not_found_reply(pane_id))
                }
                Err(err) => DispatchOutcome::Reply(error_reply("attach_failed", &err)),
            }
        }
        ClientMessage::DetachPane { pane_id } => {
            panes.attached.remove(&pane_id);
            if let Some(handle) = state.get_pane(pane_id) {
                let _ = handle.detach(client_id).await;
            }
            DispatchOutcome::Reply(DaemonMessage::PaneDetached { pane_id })
        }
        ClientMessage::ResizePane { pane_id, size } => {
            if let Err(err) = validate_terminal_size(size) {
                return DispatchOutcome::Reply(error_reply("invalid_size", &err));
            }
            let Some(handle) = state.get_pane(pane_id) else {
                return DispatchOutcome::Reply(pane_not_found_reply(pane_id));
            };
            match handle.resize(size).await {
                Ok(()) => DispatchOutcome::Reply(DaemonMessage::Ack),
                Err(err) => DispatchOutcome::Reply(error_reply("resize_failed", &err)),
            }
        }
        ClientMessage::ScrollPane { pane_id, to } => {
            let Some(handle) = state.get_pane(pane_id) else {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            };
            match handle.scroll(client_id, to) {
                Ok(()) => optional_reply(req_id, DaemonMessage::Ack),
                Err(err) => optional_reply(req_id, error_reply("scroll_failed", &err)),
            }
        }
        ClientMessage::AcceptClipboardWrites => {
            outbound.accept_clipboard_writes();
            optional_reply(req_id, DaemonMessage::Ack)
        }
        ClientMessage::ClearPane { pane_id } => {
            let Some(handle) = state.get_pane(pane_id) else {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            };
            match handle.clear().await {
                Ok(()) => optional_reply(req_id, DaemonMessage::Ack),
                Err(err) => optional_reply(req_id, error_reply("clear_failed", &err)),
            }
        }
        ClientMessage::ReadForegroundProgram { pane_id } => {
            // Only who sees the pane asks.
            let handle = state.get_pane(pane_id);
            let Some(handle) = handle.filter(|_| panes.attached.contains(&pane_id)) else {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            };
            match handle.program_in_front().await {
                Ok(name) => {
                    optional_reply(req_id, DaemonMessage::ForegroundProgram { pane_id, name })
                }
                Err(err) => optional_reply(req_id, error_reply("read_program_failed", &err)),
            }
        }
        ClientMessage::ReadPaneText { pane_id } => {
            // Only who sees the pane reads it.
            let handle = state.get_pane(pane_id);
            let Some(handle) = handle.filter(|_| panes.attached.contains(&pane_id)) else {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            };
            match handle.text().await {
                Ok((text, truncated)) => optional_reply(
                    req_id,
                    DaemonMessage::PaneText {
                        pane_id,
                        text,
                        truncated,
                    },
                ),
                Err(err) => optional_reply(req_id, error_reply("read_text_failed", &err)),
            }
        }
        ClientMessage::FindInPane {
            pane_id,
            query,
            case_sensitive,
            step,
        } => {
            if query.len() > MAX_FIND_QUERY_BYTES {
                return optional_reply(
                    req_id,
                    DaemonMessage::Error {
                        code: "invalid_query".to_owned(),
                        message: "search query is too long".to_owned(),
                    },
                );
            }
            // Only who sees the pane searches it.
            let handle = state.get_pane(pane_id);
            let Some(handle) = handle.filter(|_| panes.attached.contains(&pane_id)) else {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            };
            let Ok(slot) = Arc::clone(&panes.find_slots).try_acquire_owned() else {
                return optional_reply(
                    req_id,
                    DaemonMessage::Error {
                        code: "too_many_pending_finds".to_owned(),
                        message: "too many searches in flight".to_owned(),
                    },
                );
            };
            match handle.find(client_id, query, case_sensitive, step).await {
                Ok(answer) => {
                    // The search takes its time, and this connection's other requests do not wait.
                    let outbound = outbound.clone();
                    tokio::spawn(async move {
                        let _slot = slot;
                        let reply = match answer.await.unwrap_or(Ok(FindOutcome::Stopped)) {
                            Ok(outcome) => DaemonMessage::FindResult { pane_id, outcome },
                            Err(err) => error_reply("find_failed", &err),
                        };
                        if req_id != 0 {
                            let _ = outbound.send_reply(req_id, reply).await;
                        }
                    });
                    DispatchOutcome::Handled
                }
                Err(err) => optional_reply(req_id, error_reply("find_failed", &err)),
            }
        }
        ClientMessage::MouseInput { pane_id, input } => {
            // Only who sees the pane has a pointer on it.
            if !panes.attached.contains(&pane_id) {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            }
            let Some(handle) = state.get_pane(pane_id) else {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            };
            match handle.mouse(client_id, input).await {
                Ok(()) => optional_reply(req_id, DaemonMessage::Ack),
                Err(err) => optional_reply(req_id, error_reply("mouse_failed", &err)),
            }
        }
        ClientMessage::ClosePane { pane_id, force } => {
            panes.attached.remove(&pane_id);
            let Some(handle) = state.begin_close_pane(pane_id) else {
                return DispatchOutcome::Reply(pane_not_found_reply(pane_id));
            };
            // The process is told to stop before any hook of its asks is answered.
            let close_res = handle.close(force).await;
            // Gone before its asks are ended, so one recorded later sees that it is.
            state.finish_close_pane(pane_id);
            state
                .control_plane
                .supersede_for_pane(pane_id, "pane closed")
                .await;
            match close_res {
                Ok(exit_code) => {
                    DispatchOutcome::Reply(DaemonMessage::PaneClosed { pane_id, exit_code })
                }
                Err(err) => DispatchOutcome::Reply(error_reply("close_failed", &err)),
            }
        }
        ClientMessage::InputBytes { pane_id, bytes } => {
            let Some(handle) = state.get_pane(pane_id) else {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            };
            if !bytes.is_empty() {
                state
                    .control_plane
                    .supersede_answered_in_pane(pane_id)
                    .await;
            }
            match handle.send_input(bytes) {
                Ok(()) => optional_reply(req_id, DaemonMessage::Ack),
                Err(err) => optional_reply(req_id, error_reply("input_failed", &err)),
            }
        }
        ClientMessage::KeyEvent { pane_id, event } => {
            if event.key.len() > MAX_KEY_EVENT_LEN {
                return optional_reply(
                    req_id,
                    error_reply(
                        "invalid_key_event",
                        &DaemonError::InvalidRequest("key event name exceeds maximum length"),
                    ),
                );
            }
            let Some(handle) = state.get_pane(pane_id) else {
                return optional_reply(req_id, pane_not_found_reply(pane_id));
            };
            let bytes = encode_basic_key_event(&event);
            if bytes.is_empty() {
                return optional_reply(req_id, DaemonMessage::Ack);
            }
            state
                .control_plane
                .supersede_answered_in_pane(pane_id)
                .await;
            match handle.send_input(bytes) {
                Ok(()) => optional_reply(req_id, DaemonMessage::Ack),
                Err(err) => optional_reply(req_id, error_reply("input_failed", &err)),
            }
        }
        ClientMessage::FrameAck { pane_id, seq } => {
            if let Some(handle) = state.get_pane(pane_id) {
                handle.frame_ack(client_id, seq).await;
            }
            optional_reply(req_id, DaemonMessage::Ack)
        }
        ClientMessage::SetPaneTitle { pane_id, title } => {
            let Some(handle) = state.get_pane(pane_id) else {
                return DispatchOutcome::Reply(pane_not_found_reply(pane_id));
            };
            match handle.set_title(title).await {
                Ok(()) => DispatchOutcome::Reply(DaemonMessage::Ack),
                Err(err) => DispatchOutcome::Reply(error_reply("set_title_failed", &err)),
            }
        }
        ClientMessage::EmitHookEvent(mut notice) => {
            if !state.has_pane(notice.pane_id) {
                notice.pane_id = PaneId(0);
            }
            match state
                .control_plane
                .emit_hook_event(notice, hook_detail)
                .await
            {
                Ok(()) => DispatchOutcome::Reply(DaemonMessage::Ack),
                Err(err @ DaemonError::InvalidRequest(_)) => {
                    DispatchOutcome::Reply(error_reply("invalid_request", &err))
                }
                Err(err) => DispatchOutcome::Reply(error_reply("hook_failed", &err)),
            }
        }
        ClientMessage::ResolveApproval {
            approval_id,
            expected_payload_sha256,
            decision,
        } => {
            let resolver = other_resolver(state, panes);
            let answer = (approval_id, expected_payload_sha256, decision, None);
            resolve_reply(state, resolver, answer).await
        }
        ClientMessage::ResolveApprovalWithReason {
            approval_id,
            expected_payload_sha256,
            decision,
            reason,
        } => {
            let resolver = other_resolver(state, panes);
            let answer = (approval_id, expected_payload_sha256, decision, reason);
            resolve_reply(state, resolver, answer).await
        }
        ClientMessage::ResolveApprovalAsPerson {
            approval_id,
            expected_payload_sha256,
            decision,
            reason,
        } => {
            let resolver = Resolver::App(caller(state, panes));
            let answer = (approval_id, expected_payload_sha256, decision, reason);
            resolve_reply(state, resolver, answer).await
        }
        ClientMessage::ApprovalPolicy(ApprovalPolicyRequest::SetLevel(level)) => {
            DispatchOutcome::Reply(if caller(state, panes) == Caller::Outside {
                state.control_plane.set_approval_level(level);
                DaemonMessage::ApprovalLevelSet(level)
            } else {
                DaemonMessage::Error {
                    code: "approval_level_refused".to_owned(),
                    message: "the approval level is changed only by the app".to_owned(),
                }
            })
        }
        ClientMessage::ApprovalPolicy(ApprovalPolicyRequest::FromPane(pane)) => {
            panes.declared_pane = Some(pane);
            DispatchOutcome::Reply(DaemonMessage::Ack)
        }
        ClientMessage::ApprovalPolicy(ApprovalPolicyRequest::ListDecisions { limit }) => {
            match state.control_plane.list_decisions(limit).await {
                Ok(decisions) => {
                    DispatchOutcome::Reply(DaemonMessage::ApprovalDecisions(decisions))
                }
                Err(err) => DispatchOutcome::Reply(error_reply("hooks_failed", &err)),
            }
        }
        ClientMessage::SubmitApproval(_)
        | ClientMessage::ForgetMthopSessions { .. }
        | ClientMessage::ResumeMthopSession { .. }
        | ClientMessage::ResumeMthopSessionOn { .. }
        | ClientMessage::ReadMthopQuota { .. }
        | ClientMessage::ReadMthopDismissSupport
        | ClientMessage::DismissMthopQuestions { .. } => DispatchOutcome::Handled,
        ClientMessage::ListMthopResumable => {
            let sessions = state.mthop_resumer.resumable().await;
            DispatchOutcome::Reply(DaemonMessage::MthopResumableSessions { sessions })
        }
        ClientMessage::ListMthopSessionAccounts => {
            let mut sessions = state.mthop_resumer.accounts().await;
            sessions.retain(|session| state.mthop_quota.can_name(&session.account));
            DispatchOutcome::Reply(DaemonMessage::MthopSessionAccounts { sessions })
        }
        ClientMessage::GetExactCommand {
            approval_id,
            expected_payload_sha256,
        } => match state
            .control_plane
            .exact_command(approval_id, expected_payload_sha256)
        {
            Ok(command) => DispatchOutcome::Reply(DaemonMessage::ExactCommand {
                approval_id,
                payload_sha256: expected_payload_sha256,
                command,
            }),
            Err(fail) => DispatchOutcome::Reply(fail.into_error_message()),
        },
        ClientMessage::ListPendingAsks => {
            let panes = active_pane_cwds(state).await;
            let asks = state.control_plane.list_pending_asks(panes).await;
            DispatchOutcome::Reply(DaemonMessage::PendingAsksList { asks })
        }
        ClientMessage::ListPacks => {
            let panes = active_pane_cwds(state).await;
            let packs = state.control_plane.list_packs(panes);
            DispatchOutcome::Reply(DaemonMessage::PacksList { packs })
        }
        ClientMessage::MthopBusState => {
            let bus = state.control_plane.mthop_bus_state().await;
            DispatchOutcome::Reply(DaemonMessage::MthopBusState { state: bus })
        }
        ClientMessage::ListMthopPeerLocations => {
            // Panes are read after the bus, so a pane opened in between is already listed.
            let (peers, sessions) = state.control_plane.list_mthop_sessions().await;
            let panes = || state.list_pane_pids();
            match state.peer_locator.locate(peers, sessions, panes).await {
                Some(peers) => DispatchOutcome::Reply(DaemonMessage::MthopPeerLocations { peers }),
                None => DispatchOutcome::Reply(DaemonMessage::Error {
                    code: "peers_failed".to_owned(),
                    message: "could not locate the mthop sessions".to_owned(),
                }),
            }
        }
        ClientMessage::ListMthopPeers => {
            let peers = state.control_plane.list_mthop_peers().await;
            DispatchOutcome::Reply(DaemonMessage::MthopPeersList { peers })
        }
        ClientMessage::ListTimeline { pane_id, limit } => {
            match state.control_plane.list_timeline(pane_id, limit).await {
                Ok(events) => DispatchOutcome::Reply(DaemonMessage::TimelineList { events }),
                Err(err) => DispatchOutcome::Reply(error_reply("timeline_failed", &err)),
            }
        }
        ClientMessage::ListHookHistory(query) => {
            match state
                .control_plane
                .hook_history(query, state.instance_id)
                .await
            {
                Ok(history) => DispatchOutcome::Reply(DaemonMessage::HookHistoryList(history)),
                Err(err) => DispatchOutcome::Reply(error_reply("hooks_failed", &err)),
            }
        }
        ClientMessage::ListHookEvents { limit } => {
            match state.control_plane.list_hook_events(limit).await {
                Ok(events) => DispatchOutcome::Reply(DaemonMessage::HookEventsList { events }),
                Err(err) => DispatchOutcome::Reply(error_reply("hooks_failed", &err)),
            }
        }
        ClientMessage::SetDaemonSettings(settings) => {
            state.settings.set(settings);
            DispatchOutcome::Reply(DaemonMessage::Ack)
        }
        ClientMessage::GetDaemonSettings => {
            DispatchOutcome::Reply(DaemonMessage::DaemonSettings(state.settings.get()))
        }
        ClientMessage::Shutdown | ClientMessage::AppPresence(_) => DispatchOutcome::Handled,
    }
}

async fn resolve_reply(
    state: &Arc<DaemonState>,
    resolver: Resolver,
    answer: (ApprovalId, [u8; 32], ApprovalDecision, Option<String>),
) -> DispatchOutcome {
    let (approval_id, digest, decision, reason) = answer;
    let resolved = state
        .control_plane
        .resolve_approval(approval_id, digest, decision, reason, resolver)
        .await;
    DispatchOutcome::Reply(match resolved {
        Ok(resolved) => DaemonMessage::ApprovalResolved {
            approval_id,
            applied: resolved.applied,
            reason: resolved.reason,
        },
        Err(fail) => fail.into_error_message(),
    })
}

async fn active_pane_cwds(state: &Arc<DaemonState>) -> Vec<(PaneId, PathBuf)> {
    state
        .list_panes()
        .await
        .into_iter()
        .filter_map(|pane| Some((pane.pane_id, PathBuf::from(pane.cwd?))))
        .collect()
}

fn optional_reply(req_id: u64, msg: DaemonMessage) -> DispatchOutcome {
    if req_id != 0 {
        DispatchOutcome::Reply(msg)
    } else {
        DispatchOutcome::Handled
    }
}

fn pane_not_found_reply(pane_id: PaneId) -> DaemonMessage {
    DaemonMessage::Error {
        code: "pane_not_found".to_owned(),
        message: format!("pane {pane_id} not found"),
    }
}

fn error_reply(code: &str, err: &DaemonError) -> DaemonMessage {
    DaemonMessage::Error {
        code: code.to_owned(),
        message: sanitize_ipc_error_message(err),
    }
}

/// Minimal fallback encoder for structured [`KeyEvent`] messages (GUI clients use local 0-RTT
/// `termoth_vt::KeyEncoder` synced from `KeyModeState` and send `InputBytes`).
fn encode_basic_key_event(event: &KeyEvent) -> Vec<u8> {
    if !event.pressed {
        return Vec::new();
    }
    if event.modifiers.ctrl && event.key.len() == 1 {
        let byte = event.key.as_bytes()[0].to_ascii_lowercase();
        if byte.is_ascii_lowercase() {
            return vec![byte - b'a' + 1];
        }
    }
    match event.key.as_str() {
        "Enter" => b"\r".to_vec(),
        "Tab" => b"\t".to_vec(),
        "Backspace" => vec![0x7f],
        "Escape" => vec![0x1b],
        "ArrowUp" => b"\x1b[A".to_vec(),
        "ArrowDown" => b"\x1b[B".to_vec(),
        "ArrowRight" => b"\x1b[C".to_vec(),
        "ArrowLeft" => b"\x1b[D".to_vec(),
        text => text.as_bytes().to_vec(),
    }
}
