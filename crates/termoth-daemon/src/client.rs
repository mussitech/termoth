use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use termoth_protocol::{
    AGENT_REPORTS_MIN_MINOR, APP_PRESENCE_MIN_MINOR, APPROVAL_POLICY_MIN_MINOR, AgentReport,
    AppPresence, ApprovalDecision, ApprovalDecisionRecord, ApprovalId, ApprovalLevel,
    ApprovalPolicyRequest, CLEAR_PANE_MIN_MINOR, CLIPBOARD_WRITE_MIN_MINOR, ClientMessage,
    DAEMON_INFO_MIN_MINOR, DAEMON_SETTINGS_MIN_MINOR, DaemonMessage, DaemonSettings,
    EXACT_COMMAND_MIN_MINOR, Envelope, ExactCommand, FIND_MIN_MINOR, FOREGROUND_PROGRAM_MIN_MINOR,
    FindOutcome, FindStep, HOOK_HISTORY_MIN_MINOR, HookEventNotice, HookEventSummary, HookHistory,
    HookHistoryQuery, LIST_PACKS_MIN_MINOR, MOUSE_MIN_MINOR, MTHOP_BUS_STATE_MIN_MINOR,
    MTHOP_DISMISS_MIN_MINOR, MTHOP_FORGET_MIN_MINOR, MTHOP_PEER_LOCATIONS_MIN_MINOR,
    MTHOP_QUOTA_MIN_MINOR, MTHOP_RESUME_MIN_MINOR, MTHOP_SESSION_ACCOUNTS_MIN_MINOR, MouseInput,
    MthopBusState, MthopDismissReply, MthopDismissRequest, MthopDismissSupport, MthopForgetRequest,
    MthopForgetResult, MthopPeerLocated, MthopPeerSummary, MthopQuota, MthopResumable,
    MthopResumeOutcome, MthopResumeRequest, MthopSessionAccount, PANE_TAGS_MIN_MINOR,
    PANE_TEXT_MIN_MINOR, PANE_WAITS_MIN_MINOR, PackSummary, PaneId, PanePidInfo, PaneSummary,
    PaneWait, PendingAskSummary, SCROLL_MIN_MINOR, ScrollTo, SpawnPaneRequest,
    SubmitApprovalRequest, TerminalSize, TimelineEventSummary, encode_frame,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::transport::{
    IpcEndpoint, SharedStream, connect_stream, default_ipc_endpoint, read_framed,
};
use crate::{
    ApprovalResolutionAck, ApprovalSubmissionOutcome, AttachedPane, DaemonError, DaemonEvent,
    decode_key_mode, decode_pane_snapshot, decode_render_delta,
};

const CLIENT_EVENT_QUEUE_CAPACITY: usize = 256;
const CLIENT_OUTBOUND_QUEUE_CAPACITY: usize = 64;

#[derive(Default)]
struct PendingState {
    closed: bool,
    waiters: HashMap<u64, oneshot::Sender<DaemonMessage>>,
}

type PendingMap = Arc<StdMutex<PendingState>>;

/// Independent stream of asynchronous server-pushed [`DaemonEvent`]s detached from [`DaemonClient`].
///
/// Obtained via [`DaemonClient::take_events`] so callers can drain events concurrently with
/// `&DaemonClient` / `Arc<DaemonClient>` RPC calls without borrow conflicts.
pub struct DaemonEventStream {
    rx: mpsc::Receiver<DaemonEvent>,
    lagged_events: Arc<AtomicU64>,
}

impl fmt::Debug for DaemonEventStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonEventStream")
            .field("lagged_events", &self.lagged_count())
            .finish_non_exhaustive()
    }
}

impl DaemonEventStream {
    /// Receives the next asynchronous daemon-pushed event, or `None` once disconnected.
    pub async fn recv(&mut self) -> Option<DaemonEvent> {
        self.rx.recv().await
    }

    /// Attempts to receive the next queued event without blocking.
    pub fn try_recv(&mut self) -> Result<DaemonEvent, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }

    /// Returns the total number of server-pushed events dropped because the bounded client event
    /// queue filled up while RPC traffic remained active.
    #[must_use]
    pub fn lagged_count(&self) -> u64 {
        self.lagged_events.load(Ordering::Relaxed)
    }
}

struct PendingGuard<'a> {
    pending: &'a StdMutex<PendingState>,
    req_id: u64,
    armed: bool,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.waiters.remove(&self.req_id);
        }
    }
}

/// Strongly-typed asynchronous IPC client for communicating with `termothd`.
///
/// Demultiplexes correlated request/response RPCs (`ping`, `list_panes`, `spawn_pane`,
/// `attach_pane`, etc.) alongside asynchronous server-pushed events (`RenderDelta`,
/// `KeyModeChanged`, `PaneStatusUpdate`, `PaneClosed`) over a single local socket connection.
///
/// Outbound frames are pre-encoded and serialized through a dedicated writer task so cancelling
/// or timing out any RPC future can never produce a partially written IPC frame.
///
/// Call [`Self::take_events`] to detach a [`DaemonEventStream`] so event consumption and RPCs can
/// execute concurrently without borrow conflicts.
pub struct DaemonClient {
    writer_tx: mpsc::Sender<Vec<u8>>,
    pending: PendingMap,
    next_req_id: AtomicU64,
    /// Learned once: a connection is to one daemon.
    daemon_minor: OnceLock<u16>,
    events: Option<DaemonEventStream>,
    lagged_events: Arc<AtomicU64>,
    level: ApprovalLevelInForce,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
}

impl fmt::Debug for DaemonClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonClient")
            .field("next_req_id", &self.next_req_id.load(Ordering::Relaxed))
            .field("lagged_events", &self.lagged_event_count())
            .field("events_detached", &self.events.is_none())
            .finish_non_exhaustive()
    }
}

/// The approval level the daemon of one connection last said it is on: `None` before it says,
/// from a daemon too old to say, and once the connection is over.
#[derive(Debug, Clone, Default)]
pub struct ApprovalLevelInForce(Arc<StdMutex<Option<ApprovalLevel>>>);

impl ApprovalLevelInForce {
    #[must_use]
    pub fn get(&self) -> Option<ApprovalLevel> {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set(&self, level: Option<ApprovalLevel>) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = level;
    }
}

/// Longest version string accepted from a daemon.
const MAX_VERSION_BYTES: usize = 64;

/// What the connected daemon reports about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonIdentity {
    /// `None` when not reported or not a plain version string.
    pub version: Option<String>,
    /// `None` for a daemon too old to report one.
    pub instance_id: Option<u64>,
}

fn is_plain_version(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_VERSION_BYTES
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.writer_task.abort();
        self.level.set(None);
    }
}

impl DaemonClient {
    /// Connects to `termothd` at the specified [`IpcEndpoint`].
    pub async fn connect(endpoint: &IpcEndpoint) -> Result<Self, DaemonError> {
        let stream = connect_stream(endpoint).await?;
        let mut reader = SharedStream::new(stream);
        let mut writer = reader.clone();

        let pending: PendingMap = Arc::new(StdMutex::new(PendingState::default()));
        let lagged_events = Arc::new(AtomicU64::new(0));
        let (events_tx, events_rx) = mpsc::channel::<DaemonEvent>(CLIENT_EVENT_QUEUE_CAPACITY);
        let (writer_tx, mut writer_rx) = mpsc::channel::<Vec<u8>>(CLIENT_OUTBOUND_QUEUE_CAPACITY);
        let (disconnect_tx, mut disconnect_rx) = oneshot::channel::<()>();

        let writer_pending = Arc::clone(&pending);
        let writer_task = tokio::spawn(async move {
            loop {
                let frame = tokio::select! {
                    biased;
                    _ = &mut disconnect_rx => break,
                    maybe_frame = writer_rx.recv() => match maybe_frame {
                        Some(frame) => frame,
                        None => break,
                    },
                };
                if writer.write_all(&frame).await.is_err() {
                    break;
                }
                if writer_rx.is_empty() && writer.flush().await.is_err() {
                    break;
                }
            }
            let _ = writer.shutdown().await;
            let mut state = writer_pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.closed = true;
            state.waiters.clear();
        });

        let reader_pending = Arc::clone(&pending);
        let reader_lagged = Arc::clone(&lagged_events);
        let level = ApprovalLevelInForce::default();
        let reader_level = level.clone();
        let reader_task = tokio::spawn(async move {
            while let Ok(Some((_lane, env))) = read_framed::<_, DaemonMessage>(&mut reader).await {
                if env.req_id != 0 {
                    let waiter = {
                        let mut state = reader_pending
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.waiters.remove(&env.req_id)
                    };
                    if let Some(tx) = waiter {
                        let _ = tx.send(env.payload);
                    } else {
                        tracing::debug!(
                            req_id = env.req_id,
                            "dropping late RPC response with no active waiter"
                        );
                    }
                    continue;
                }
                // Kept here too, so that a full event queue cannot lose it.
                if let DaemonMessage::ApprovalLevelChanged(level) = env.payload {
                    reader_level.set(Some(level));
                }
                if let Some(event) = daemon_message_to_event(env.payload) {
                    // Never block `reader_task` on `events_tx.send().await`; doing so would starve
                    // correlated RPC replies whenever the event queue fills up.
                    match events_tx.try_send(event) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            let dropped = reader_lagged.fetch_add(1, Ordering::Relaxed) + 1;
                            if dropped == 1 || dropped.is_power_of_two() {
                                tracing::warn!(
                                    dropped_events = dropped,
                                    "client event queue full; dropping pushed daemon event to keep RPCs unblocked"
                                );
                            }
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            // Caller dropped the event receiver; keep reading so RPCs still work.
                        }
                    }
                }
            }

            reader_level.set(None);
            // Fail all in-flight RPC callers immediately on disconnect and stop the writer task.
            {
                let mut state = reader_pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.closed = true;
                state.waiters.clear();
            }
            let _ = disconnect_tx.send(());
        });

        let event_stream = DaemonEventStream {
            rx: events_rx,
            lagged_events: Arc::clone(&lagged_events),
        };

        Ok(Self {
            writer_tx,
            pending,
            next_req_id: AtomicU64::new(1),
            daemon_minor: OnceLock::new(),
            events: Some(event_stream),
            lagged_events,
            level,
            reader_task,
            writer_task,
        })
    }

    /// Connects to `termothd` at the platform's default owner-only IPC endpoint.
    pub async fn connect_default() -> Result<Self, DaemonError> {
        let endpoint = default_ipc_endpoint()?;
        Self::connect(&endpoint).await
    }

    /// Detaches the asynchronous [`DaemonEventStream`] so callers can drain server-pushed events
    /// concurrently with `&self` / `Arc<DaemonClient>` RPC calls.
    ///
    /// Returns `None` if the event stream was already taken.
    pub fn take_events(&mut self) -> Option<DaemonEventStream> {
        self.events.take()
    }

    /// The level this connection's daemon says it is on, kept up to date.
    #[must_use]
    pub fn approval_level_in_force(&self) -> ApprovalLevelInForce {
        self.level.clone()
    }

    /// Returns the total number of server-pushed events dropped due to a full client event queue.
    #[must_use]
    pub fn lagged_event_count(&self) -> u64 {
        self.lagged_events.load(Ordering::Relaxed)
    }

    fn alloc_req_id(&self) -> u64 {
        loop {
            let id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return id;
            }
        }
    }

    async fn request(&self, msg: ClientMessage) -> Result<DaemonMessage, DaemonError> {
        let req_id = self.alloc_req_id();
        let lane = msg.default_lane();
        let frame = encode_frame(lane, &Envelope::new(req_id, msg))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut state = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closed {
                return Err(DaemonError::Disconnected);
            }
            state.waiters.insert(req_id, tx);
        }
        // Guarantees `req_id` is removed synchronously even if this future is cancelled/timed out.
        let mut guard = PendingGuard {
            pending: &self.pending,
            req_id,
            armed: true,
        };

        self.writer_tx
            .send(frame)
            .await
            .map_err(|_| DaemonError::Disconnected)?;

        let reply = rx.await.map_err(|_| DaemonError::Disconnected)?;
        guard.armed = false;
        if let DaemonMessage::Error { code, message } = reply {
            return Err(DaemonError::Remote { code, message });
        }
        Ok(reply)
    }

    async fn send_fire_and_forget(&self, msg: ClientMessage) -> Result<(), DaemonError> {
        let closed = {
            let state = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.closed
        };
        if closed {
            return Err(DaemonError::Disconnected);
        }
        let lane = msg.default_lane();
        let frame = encode_frame(lane, &Envelope::new(0, msg))?;
        self.writer_tx
            .send(frame)
            .await
            .map_err(|_| DaemonError::Disconnected)
    }

    /// Probes daemon liveness and returns `(protocol_major, protocol_minor)`.
    pub async fn ping(&self) -> Result<(u16, u16), DaemonError> {
        match self.request(ClientMessage::Ping).await? {
            DaemonMessage::Pong {
                proto_major,
                proto_minor,
            } => {
                self.daemon_minor.get_or_init(|| proto_minor);
                Ok((proto_major, proto_minor))
            }
            other => Err(unexpected_reply("Pong", &other)),
        }
    }

    /// Returns who the daemon says it is. A daemon too old to answer yields an empty identity.
    pub async fn daemon_info(&self) -> Result<DaemonIdentity, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < DAEMON_INFO_MIN_MINOR {
            return Ok(DaemonIdentity::default());
        }
        match self.request(ClientMessage::DaemonInfo).await? {
            DaemonMessage::DaemonInfo {
                version,
                instance_id,
            } => Ok(DaemonIdentity {
                version: Some(version).filter(|raw| is_plain_version(raw)),
                instance_id: Some(instance_id),
            }),
            other => Err(unexpected_reply("DaemonInfo", &other)),
        }
    }

    /// Returns summaries of all currently live panes managed by `termothd`.
    pub async fn list_panes(&self) -> Result<Vec<PaneSummary>, DaemonError> {
        match self.request(ClientMessage::ListPanes).await? {
            DaemonMessage::PaneList { panes } => Ok(panes),
            other => Err(unexpected_reply("PaneList", &other)),
        }
    }

    /// Returns `(daemon_pid, panes)` mapping all currently live panes to their spawned shell PIDs.
    pub async fn list_pane_pids(&self) -> Result<(u32, Vec<PanePidInfo>), DaemonError> {
        match self.request(ClientMessage::ListPanePids).await? {
            DaemonMessage::PanePids { daemon_pid, panes } => Ok((daemon_pid, panes)),
            other => Err(unexpected_reply("PanePids", &other)),
        }
    }

    /// Spawns a new persistent PTY/VT pane and returns its [`PaneId`].
    pub async fn spawn_pane(
        &self,
        request: SpawnPaneRequest,
        title: Option<String>,
    ) -> Result<PaneId, DaemonError> {
        let msg = match title {
            Some(title) => ClientMessage::SpawnPaneWithTitle {
                request,
                title: Some(title),
            },
            None => ClientMessage::SpawnPane(request),
        };
        match self.request(msg).await? {
            DaemonMessage::PaneSpawned { pane_id } => Ok(pane_id),
            other => Err(unexpected_reply("PaneSpawned", &other)),
        }
    }

    /// Spawns a pane that [`Self::list_pane_tags`] tells by `tag` from now on. A daemon too old
    /// for that opens it all the same, without the tag.
    pub async fn spawn_pane_tagged(
        &self,
        request: SpawnPaneRequest,
        tag: u64,
    ) -> Result<PaneId, DaemonError> {
        if self.daemon_minor().await? < PANE_TAGS_MIN_MINOR {
            return self.spawn_pane(request, None).await;
        }
        let msg = ClientMessage::SpawnPaneTagged { request, tag };
        match self.request(msg).await? {
            DaemonMessage::PaneSpawned { pane_id } => Ok(pane_id),
            other => Err(unexpected_reply("PaneSpawned", &other)),
        }
    }

    /// The live panes opened by [`Self::spawn_pane_tagged`]; none from a daemon too old for tags.
    pub async fn list_pane_tags(&self) -> Result<Vec<(PaneId, u64)>, DaemonError> {
        if self.daemon_minor().await? < PANE_TAGS_MIN_MINOR {
            return Ok(Vec::new());
        }
        match self.request(ClientMessage::ListPaneTags).await? {
            DaemonMessage::PaneTags { tags } => Ok(tags),
            other => Err(unexpected_reply("PaneTags", &other)),
        }
    }

    /// Subscribes to `pane_id` and receives an immediate full viewport snapshot, current
    /// [`termoth_vt::KeyModeState`], and [`PaneSummary`].
    pub async fn attach_pane(
        &self,
        pane_id: PaneId,
        size: TerminalSize,
    ) -> Result<AttachedPane, DaemonError> {
        match self
            .request(ClientMessage::AttachPane { pane_id, size })
            .await?
        {
            DaemonMessage::PaneAttached {
                pane_id,
                snapshot,
                seq,
            } => {
                let decoded = decode_pane_snapshot(&snapshot)?;
                Ok(AttachedPane {
                    pane_id,
                    seq,
                    frame: decoded.frame,
                    key_mode: decoded.key_mode,
                    summary: decoded.summary,
                })
            }
            other => Err(unexpected_reply("PaneAttached", &other)),
        }
    }

    /// Unsubscribes this client from `pane_id` without closing the underlying PTY process.
    pub async fn detach_pane(&self, pane_id: PaneId) -> Result<(), DaemonError> {
        match self.request(ClientMessage::DetachPane { pane_id }).await? {
            DaemonMessage::PaneDetached { .. } => Ok(()),
            other => Err(unexpected_reply("PaneDetached", &other)),
        }
    }

    /// Sends raw UTF-8/VT input bytes to `pane_id` and waits for daemon acknowledgment.
    pub async fn send_input(&self, pane_id: PaneId, bytes: Vec<u8>) -> Result<(), DaemonError> {
        match self
            .request(ClientMessage::InputBytes { pane_id, bytes })
            .await?
        {
            DaemonMessage::Ack => Ok(()),
            other => Err(unexpected_reply("Ack", &other)),
        }
    }

    /// Sends raw input bytes on Lane 0 without waiting for a round-trip reply (for 120Hz UI).
    pub async fn send_input_async(
        &self,
        pane_id: PaneId,
        bytes: Vec<u8>,
    ) -> Result<(), DaemonError> {
        self.send_fire_and_forget(ClientMessage::InputBytes { pane_id, bytes })
            .await
    }

    /// Resizes `pane_id` (both VT screen and PTY kernel dimensions).
    pub async fn resize_pane(
        &self,
        pane_id: PaneId,
        size: TerminalSize,
    ) -> Result<(), DaemonError> {
        match self
            .request(ClientMessage::ResizePane { pane_id, size })
            .await?
        {
            DaemonMessage::Ack => Ok(()),
            other => Err(unexpected_reply("Ack", &other)),
        }
    }

    /// Known already to a client that asked who the daemon is when it connected.
    async fn daemon_minor(&self) -> Result<u16, DaemonError> {
        if let Some(minor) = self.daemon_minor.get() {
            return Ok(*minor);
        }
        let (_, minor) = self.ping().await?;
        Ok(minor)
    }

    /// Whether the daemon is known to take [`Self::mthop_quota`] and
    /// [`Self::resume_mthop_session_on`].
    #[must_use]
    pub fn takes_quota(&self) -> bool {
        self.daemon_minor
            .get()
            .is_some_and(|minor| *minor >= MTHOP_QUOTA_MIN_MINOR)
    }

    /// Sets how much the daemon approves on its own, which it takes only from the app. `false`
    /// from a daemon too old to have levels.
    pub async fn set_approval_level(&self, level: ApprovalLevel) -> Result<bool, DaemonError> {
        if self.daemon_minor().await? < APPROVAL_POLICY_MIN_MINOR {
            return Ok(false);
        }
        let request = ApprovalPolicyRequest::SetLevel(level);
        match self.request(ClientMessage::ApprovalPolicy(request)).await? {
            DaemonMessage::ApprovalLevelSet(set) if set == level => Ok(true),
            other => Err(unexpected_reply("ApprovalLevelSet", &other)),
        }
    }

    /// Says which pane this process's environment names, before it answers an approval, so the
    /// daemon does not let a pane answer its own. Nothing is sent to a daemon without levels.
    pub async fn declare_pane(&self, pane: PaneId) -> Result<(), DaemonError> {
        if self.daemon_minor().await? < APPROVAL_POLICY_MIN_MINOR {
            return Ok(());
        }
        let request = ApprovalPolicyRequest::FromPane(pane);
        match self.request(ClientMessage::ApprovalPolicy(request)).await? {
            DaemonMessage::Ack => Ok(()),
            other => Err(unexpected_reply("Ack", &other)),
        }
    }

    /// Who decided the newest approvals, by hook event. Empty from a daemon too old to say.
    pub async fn approval_decisions(
        &self,
        limit: u32,
    ) -> Result<Vec<ApprovalDecisionRecord>, DaemonError> {
        if self.daemon_minor().await? < APPROVAL_POLICY_MIN_MINOR {
            return Ok(Vec::new());
        }
        let request = ApprovalPolicyRequest::ListDecisions { limit };
        match self.request(ClientMessage::ApprovalPolicy(request)).await? {
            DaemonMessage::ApprovalDecisions(decisions) => Ok(decisions),
            other => Err(unexpected_reply("ApprovalDecisions", &other)),
        }
    }

    /// Sets the values given; the daemon keeps the absent ones. `false` from a daemon too old to
    /// take them.
    pub async fn set_daemon_settings(&self, settings: DaemonSettings) -> Result<bool, DaemonError> {
        if self.daemon_minor().await? < DAEMON_SETTINGS_MIN_MINOR {
            return Ok(false);
        }
        match self
            .request(ClientMessage::SetDaemonSettings(settings))
            .await?
        {
            DaemonMessage::Ack => Ok(true),
            other => Err(unexpected_reply("Ack", &other)),
        }
    }

    /// What was set on the daemon. `None` from a daemon too old to keep settings.
    pub async fn daemon_settings(&self) -> Result<Option<DaemonSettings>, DaemonError> {
        if self.daemon_minor().await? < DAEMON_SETTINGS_MIN_MINOR {
            return Ok(None);
        }
        match self.request(ClientMessage::GetDaemonSettings).await? {
            DaemonMessage::DaemonSettings(settings) => Ok(Some(settings)),
            other => Err(unexpected_reply("DaemonSettings", &other)),
        }
    }

    /// Says something about this app. `None` from a daemon too old to count apps; else the
    /// other apps connected now and whether it shuts down.
    pub async fn app_presence(&self, ask: AppPresence) -> Result<Option<(u32, bool)>, DaemonError> {
        if self.daemon_minor().await? < APP_PRESENCE_MIN_MINOR {
            return Ok(None);
        }
        match self.request(ClientMessage::AppPresence(ask)).await? {
            DaemonMessage::AppPresence {
                others,
                shutting_down,
            } => Ok(Some((others, shutting_down))),
            other => Err(unexpected_reply("AppPresence", &other)),
        }
    }

    /// What each pane's program says it is doing, and since when each pane that waits has.
    /// `None` from a daemon too old to say either, no waits from one too old to say those.
    pub async fn agent_states(
        &self,
    ) -> Result<Option<(Vec<AgentReport>, Vec<PaneWait>)>, DaemonError> {
        let minor = self.daemon_minor().await?;
        if minor < AGENT_REPORTS_MIN_MINOR {
            return Ok(None);
        }
        if minor < PANE_WAITS_MIN_MINOR {
            return match self.request(ClientMessage::ReadAgentReports).await? {
                DaemonMessage::AgentReports { reports } => Ok(Some((reports, Vec::new()))),
                other => Err(unexpected_reply("AgentReports", &other)),
            };
        }
        match self.request(ClientMessage::ReadAgentStates).await? {
            DaemonMessage::AgentStates { reports, waits } => Ok(Some((reports, waits))),
            other => Err(unexpected_reply("AgentStates", &other)),
        }
    }

    /// Whether the daemon is known to take [`Self::mouse_input`].
    #[must_use]
    pub fn takes_mouse(&self) -> bool {
        self.daemon_minor
            .get()
            .is_some_and(|minor| *minor >= MOUSE_MIN_MINOR)
    }

    /// Asks for [`DaemonEvent::ClipboardWrite`] on this connection. A daemon too old for it is
    /// left alone.
    pub async fn accept_clipboard_writes(&self) -> Result<(), DaemonError> {
        if self.daemon_minor().await? < CLIPBOARD_WRITE_MIN_MINOR {
            return Ok(());
        }
        self.send_fire_and_forget(ClientMessage::AcceptClipboardWrites)
            .await
    }

    /// Whether the daemon is known to take [`Self::clear_pane`].
    #[must_use]
    pub fn takes_clear(&self) -> bool {
        self.daemon_minor
            .get()
            .is_some_and(|minor| *minor >= CLEAR_PANE_MIN_MINOR)
    }

    /// Clears a pane's history and screen without waiting for a reply. `false` from a daemon too
    /// old to do it.
    pub async fn clear_pane(&self, pane_id: PaneId) -> Result<bool, DaemonError> {
        if self.daemon_minor().await? < CLEAR_PANE_MIN_MINOR {
            return Ok(false);
        }
        self.send_fire_and_forget(ClientMessage::ClearPane { pane_id })
            .await?;
        Ok(true)
    }

    /// An attached pane's history and screen as text, and whether the oldest was left out.
    /// `None` from a daemon too old to read it.
    pub async fn pane_text(&self, pane_id: PaneId) -> Result<Option<(String, bool)>, DaemonError> {
        if self.daemon_minor().await? < PANE_TEXT_MIN_MINOR {
            return Ok(None);
        }
        match self
            .request(ClientMessage::ReadPaneText { pane_id })
            .await?
        {
            DaemonMessage::PaneText {
                text, truncated, ..
            } => Ok(Some((text, truncated))),
            other => Err(unexpected_reply("PaneText", &other)),
        }
    }

    /// The program that reads what is typed into `pane_id` now. `None` when it is not certain,
    /// and from a daemon too old to say.
    pub async fn foreground_program(&self, pane_id: PaneId) -> Result<Option<String>, DaemonError> {
        if self.daemon_minor().await? < FOREGROUND_PROGRAM_MIN_MINOR {
            return Ok(None);
        }
        match self
            .request(ClientMessage::ReadForegroundProgram { pane_id })
            .await?
        {
            DaemonMessage::ForegroundProgram { name, .. } => Ok(name),
            other => Err(unexpected_reply("ForegroundProgram", &other)),
        }
    }

    /// Tells an attached pane what the person did with the mouse, without waiting for a reply.
    /// `false` from a daemon too old to take it.
    pub async fn mouse_input(
        &self,
        pane_id: PaneId,
        input: MouseInput,
    ) -> Result<bool, DaemonError> {
        if self.daemon_minor().await? < MOUSE_MIN_MINOR {
            return Ok(false);
        }
        self.send_fire_and_forget(ClientMessage::MouseInput { pane_id, input })
            .await?;
        Ok(true)
    }

    /// Moves the viewport of `pane_id` without waiting for a reply; the frames that follow carry
    /// the position in [`RenderFrameDelta::scroll`]. `false` from a daemon too old to scroll.
    pub async fn scroll_pane(&self, pane_id: PaneId, to: ScrollTo) -> Result<bool, DaemonError> {
        if self.daemon_minor().await? < SCROLL_MIN_MINOR {
            return Ok(false);
        }
        self.send_fire_and_forget(ClientMessage::ScrollPane { pane_id, to })
            .await?;
        Ok(true)
    }

    /// Whether the daemon is known to take [`Self::find_in_pane`].
    #[must_use]
    pub fn takes_find(&self) -> bool {
        self.daemon_minor
            .get()
            .is_some_and(|minor| *minor >= FIND_MIN_MINOR)
    }

    /// Searches the history of an attached pane and scrolls to the selected match; an empty query
    /// closes the search. Resolves once the history is read. `None` from a daemon too old to
    /// search.
    pub async fn find_in_pane(
        &self,
        pane_id: PaneId,
        query: String,
        case_sensitive: bool,
        step: FindStep,
    ) -> Result<Option<FindOutcome>, DaemonError> {
        if self.daemon_minor().await? < FIND_MIN_MINOR {
            return Ok(None);
        }
        let msg = ClientMessage::FindInPane {
            pane_id,
            query,
            case_sensitive,
            step,
        };
        match self.request(msg).await? {
            DaemonMessage::FindResult { outcome, .. } => Ok(Some(outcome)),
            other => Err(unexpected_reply("FindResult", &other)),
        }
    }

    /// Acknowledges presentation of frame `seq` for `pane_id`, releasing credit for the next
    /// coalesced `RenderDelta`.
    pub async fn frame_ack(&self, pane_id: PaneId, seq: u64) -> Result<(), DaemonError> {
        self.send_fire_and_forget(ClientMessage::FrameAck { pane_id, seq })
            .await
    }

    /// Closes `pane_id` through the Drain-on-Close FSM and returns its exit code if exited normally.
    pub async fn close_pane(
        &self,
        pane_id: PaneId,
        force: bool,
    ) -> Result<Option<i32>, DaemonError> {
        match self
            .request(ClientMessage::ClosePane { pane_id, force })
            .await?
        {
            DaemonMessage::PaneClosed { exit_code, .. } => Ok(exit_code),
            other => Err(unexpected_reply("PaneClosed", &other)),
        }
    }

    /// Requests graceful daemon shutdown (closing all live panes and cleaning up the socket).
    pub async fn shutdown(&self) -> Result<(), DaemonError> {
        match self.request(ClientMessage::Shutdown).await? {
            DaemonMessage::ShutdownAck => Ok(()),
            other => Err(unexpected_reply("ShutdownAck", &other)),
        }
    }

    /// Submits a redacted CAS approval request to `termothd` and awaits its terminal outcome.
    pub async fn submit_approval(
        &self,
        request: SubmitApprovalRequest,
    ) -> Result<ApprovalSubmissionOutcome, DaemonError> {
        match self.request(ClientMessage::SubmitApproval(request)).await? {
            DaemonMessage::ApprovalSubmissionOutcome {
                approval_id,
                outcome,
                reason,
            } => Ok(ApprovalSubmissionOutcome {
                approval_id,
                outcome,
                reason,
            }),
            other => Err(unexpected_reply("ApprovalSubmissionOutcome", &other)),
        }
    }

    /// Resolves a pending CAS approval request using its exact 32-byte `expected_payload_sha256`.
    /// The daemon takes it as a command line's or an agent's answer, and may refuse an approval.
    pub async fn resolve_approval(
        &self,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
        reason: Option<String>,
    ) -> Result<ApprovalResolutionAck, DaemonError> {
        let msg = match reason {
            Some(reason) => ClientMessage::ResolveApprovalWithReason {
                approval_id,
                expected_payload_sha256,
                decision,
                reason: Some(reason),
            },
            None => ClientMessage::ResolveApproval {
                approval_id,
                expected_payload_sha256,
                decision,
            },
        };
        self.resolved(msg).await
    }

    /// The person's own answer, which only the app gives.
    pub async fn resolve_approval_as_person(
        &self,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
        reason: Option<String>,
    ) -> Result<ApprovalResolutionAck, DaemonError> {
        // A daemon from before the levels takes any answer.
        if self.daemon_minor().await? < APPROVAL_POLICY_MIN_MINOR {
            return self
                .resolve_approval(approval_id, expected_payload_sha256, decision, reason)
                .await;
        }
        self.resolved(ClientMessage::ResolveApprovalAsPerson {
            approval_id,
            expected_payload_sha256,
            decision,
            reason,
        })
        .await
    }

    async fn resolved(&self, msg: ClientMessage) -> Result<ApprovalResolutionAck, DaemonError> {
        match self.request(msg).await? {
            DaemonMessage::ApprovalResolved {
                approval_id,
                applied,
                reason,
            } => {
                if !applied {
                    return Err(DaemonError::Remote {
                        code: "approval_not_applied".to_owned(),
                        message: reason
                            .unwrap_or_else(|| "approval resolution was not applied".to_owned()),
                    });
                }
                Ok(ApprovalResolutionAck {
                    approval_id,
                    applied,
                    reason,
                })
            }
            other => Err(unexpected_reply("ApprovalResolved", &other)),
        }
    }

    /// The exact command of one open approval, for the screen only. `None` when it is not
    /// available, also from a daemon too old to answer. An approval that is no longer open, or a
    /// different digest, is an error.
    pub async fn exact_command(
        &self,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
    ) -> Result<Option<ExactCommand>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < EXACT_COMMAND_MIN_MINOR {
            return Ok(None);
        }
        let msg = ClientMessage::GetExactCommand {
            approval_id,
            expected_payload_sha256,
        };
        match self.request(msg).await? {
            DaemonMessage::ExactCommand {
                approval_id: answered,
                payload_sha256,
                command,
            } if answered == approval_id && payload_sha256 == expected_payload_sha256 => {
                Ok(command)
            }
            other => Err(unexpected_reply("ExactCommand", &other)),
        }
    }

    /// Emits a redacted external or shell hook event into the daemon's hook store and timeline.
    pub async fn emit_hook_event(&self, notice: HookEventNotice) -> Result<(), DaemonError> {
        match self.request(ClientMessage::EmitHookEvent(notice)).await? {
            DaemonMessage::Ack => Ok(()),
            other => Err(unexpected_reply("Ack", &other)),
        }
    }

    /// Queries all pending user-attention asks merged across P0..P3 in strict priority order.
    pub async fn list_pending_asks(&self) -> Result<Vec<PendingAskSummary>, DaemonError> {
        match self.request(ClientMessage::ListPendingAsks).await? {
            DaemonMessage::PendingAsksList { asks } => Ok(asks),
            other => Err(unexpected_reply("PendingAsksList", &other)),
        }
    }

    /// Lists workflow pack files with status and caps. A daemon too old to answer yields none.
    pub async fn list_packs(&self) -> Result<Vec<PackSummary>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < LIST_PACKS_MIN_MINOR {
            return Ok(Vec::new());
        }
        match self.request(ClientMessage::ListPacks).await? {
            DaemonMessage::PacksList { packs } => Ok(packs),
            other => Err(unexpected_reply("PacksList", &other)),
        }
    }

    /// Queries why the peer list may be empty. `None` from a daemon too old to answer.
    pub async fn mthop_bus_state(&self) -> Result<Option<MthopBusState>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_BUS_STATE_MIN_MINOR {
            return Ok(None);
        }
        match self.request(ClientMessage::MthopBusState).await? {
            DaemonMessage::MthopBusState { state } => Ok(Some(state)),
            other => Err(unexpected_reply("MthopBusState", &other)),
        }
    }

    /// Queries the `mthop` peers with the pane each one runs in. `None` from a daemon too old to
    /// answer.
    pub async fn list_mthop_peer_locations(
        &self,
    ) -> Result<Option<Vec<MthopPeerLocated>>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_PEER_LOCATIONS_MIN_MINOR {
            return Ok(None);
        }
        match self.request(ClientMessage::ListMthopPeerLocations).await? {
            DaemonMessage::MthopPeerLocations { peers } => Ok(Some(peers)),
            other => Err(unexpected_reply("MthopPeerLocations", &other)),
        }
    }

    /// Has `mthop` forget closed sessions; one result per session. `None` from a daemon too old to
    /// answer. The reply can take the better part of a minute.
    pub async fn forget_mthop_sessions(
        &self,
        sessions: Vec<MthopForgetRequest>,
    ) -> Result<Option<Vec<MthopForgetResult>>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_FORGET_MIN_MINOR {
            return Ok(None);
        }
        let msg = ClientMessage::ForgetMthopSessions { sessions };
        match self.request(msg).await? {
            DaemonMessage::MthopSessionsForgotten { results } => Ok(Some(results)),
            other => Err(unexpected_reply("MthopSessionsForgotten", &other)),
        }
    }

    /// Whether open questions can be closed. `None` from a daemon too old to say.
    pub async fn mthop_dismiss_support(&self) -> Result<Option<MthopDismissSupport>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_DISMISS_MIN_MINOR {
            return Ok(None);
        }
        match self.request(ClientMessage::ReadMthopDismissSupport).await? {
            DaemonMessage::MthopDismissSupport { support } => Ok(Some(support)),
            other => Err(unexpected_reply("MthopDismissSupport", &other)),
        }
    }

    /// Has `mthop` close open questions. `None` from a daemon too old to. The reply can take up to
    /// about 127 seconds.
    pub async fn dismiss_mthop_questions(
        &self,
        questions: Vec<MthopDismissRequest>,
    ) -> Result<Option<MthopDismissReply>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_DISMISS_MIN_MINOR {
            return Ok(None);
        }
        let msg = ClientMessage::DismissMthopQuestions { questions };
        match self.request(msg).await? {
            DaemonMessage::MthopQuestionsDismissed { reply } => Ok(Some(reply)),
            other => Err(unexpected_reply("MthopQuestionsDismissed", &other)),
        }
    }

    /// Which closed `mthop` sessions can be resumed. `None` from a daemon too old to say.
    pub async fn list_mthop_resumable(&self) -> Result<Option<Vec<MthopResumable>>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_RESUME_MIN_MINOR {
            return Ok(None);
        }
        match self.request(ClientMessage::ListMthopResumable).await? {
            DaemonMessage::MthopResumableSessions { sessions } => Ok(Some(sessions)),
            other => Err(unexpected_reply("MthopResumableSessions", &other)),
        }
    }

    /// The account each closed `mthop` session is on. `None` from a daemon too old to say.
    pub async fn list_mthop_session_accounts(
        &self,
    ) -> Result<Option<Vec<MthopSessionAccount>>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_SESSION_ACCOUNTS_MIN_MINOR {
            return Ok(None);
        }
        match self
            .request(ClientMessage::ListMthopSessionAccounts)
            .await?
        {
            DaemonMessage::MthopSessionAccounts { sessions } => Ok(Some(sessions)),
            other => Err(unexpected_reply("MthopSessionAccounts", &other)),
        }
    }

    /// Has the daemon open a pane that resumes a closed session. `None` from a daemon too old to.
    pub async fn resume_mthop_session(
        &self,
        session: MthopResumeRequest,
        size: TerminalSize,
    ) -> Result<Option<MthopResumeOutcome>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_RESUME_MIN_MINOR {
            return Ok(None);
        }
        let msg = ClientMessage::ResumeMthopSession { session, size };
        match self.request(msg).await? {
            DaemonMessage::MthopSessionResumed { outcome } => Ok(Some(outcome)),
            other => Err(unexpected_reply("MthopSessionResumed", &other)),
        }
    }

    /// What is left of each account's plan. `None` from a daemon too old to say. The reply can
    /// take the better part of a minute.
    pub async fn mthop_quota(&self, refresh: bool) -> Result<Option<MthopQuota>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_QUOTA_MIN_MINOR {
            return Ok(None);
        }
        match self
            .request(ClientMessage::ReadMthopQuota { refresh })
            .await?
        {
            DaemonMessage::MthopQuota { quota } => Ok(Some(quota)),
            other => Err(unexpected_reply("MthopQuota", &other)),
        }
    }

    /// [`Self::resume_mthop_session`] on an account [`Self::mthop_quota`] reported. `None` from a
    /// daemon too old to.
    pub async fn resume_mthop_session_on(
        &self,
        session: MthopResumeRequest,
        size: TerminalSize,
        account: String,
    ) -> Result<Option<MthopResumeOutcome>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < MTHOP_QUOTA_MIN_MINOR {
            return Ok(None);
        }
        let msg = ClientMessage::ResumeMthopSessionOn {
            session,
            size,
            account,
        };
        match self.request(msg).await? {
            DaemonMessage::MthopSessionResumed { outcome } => Ok(Some(outcome)),
            other => Err(unexpected_reply("MthopSessionResumed", &other)),
        }
    }

    /// Queries discovered read-only `mthop` v5 peers and unread/reply counters.
    pub async fn list_mthop_peers(&self) -> Result<Vec<MthopPeerSummary>, DaemonError> {
        match self.request(ClientMessage::ListMthopPeers).await? {
            DaemonMessage::MthopPeersList { peers } => Ok(peers),
            other => Err(unexpected_reply("MthopPeersList", &other)),
        }
    }

    /// Queries recent redacted timeline events (optionally filtered to a single `pane_id`).
    pub async fn list_timeline(
        &self,
        pane_id: Option<PaneId>,
        limit: u32,
    ) -> Result<Vec<TimelineEventSummary>, DaemonError> {
        match self
            .request(ClientMessage::ListTimeline { pane_id, limit })
            .await?
        {
            DaemonMessage::TimelineList { events } => Ok(events),
            other => Err(unexpected_reply("TimelineList", &other)),
        }
    }

    /// Queries recent redacted hook execution events directly from SQLite `hook_events` (newest first).
    pub async fn list_hook_events(
        &self,
        limit: Option<u32>,
    ) -> Result<Vec<HookEventSummary>, DaemonError> {
        match self
            .request(ClientMessage::ListHookEvents { limit })
            .await?
        {
            DaemonMessage::HookEventsList { events } => Ok(events),
            other => Err(unexpected_reply("HookEventsList", &other)),
        }
    }

    /// Queries hook events with their tool, risk and detail kind. `None` from a daemon too old
    /// to answer, where [`Self::list_hook_events`] is what is left.
    pub async fn list_hook_history(
        &self,
        query: HookHistoryQuery,
    ) -> Result<Option<HookHistory>, DaemonError> {
        let (_, proto_minor) = self.ping().await?;
        if proto_minor < HOOK_HISTORY_MIN_MINOR {
            return Ok(None);
        }
        match self.request(ClientMessage::ListHookHistory(query)).await? {
            DaemonMessage::HookHistoryList(history) => Ok(Some(history)),
            other => Err(unexpected_reply("HookHistoryList", &other)),
        }
    }

    /// Receives the next asynchronous daemon-pushed event, or `None` once disconnected or after
    /// [`Self::take_events`] has been called.
    pub async fn recv_event(&mut self) -> Option<DaemonEvent> {
        match self.events.as_mut() {
            Some(stream) => stream.recv().await,
            None => None,
        }
    }
}

fn daemon_message_to_event(msg: DaemonMessage) -> Option<DaemonEvent> {
    match msg {
        DaemonMessage::RenderDelta(payload) => match decode_render_delta(&payload.encoded_cells) {
            Ok(delta) => Some(DaemonEvent::RenderDelta {
                pane_id: payload.pane_id,
                seq: payload.seq,
                delta,
            }),
            Err(err) => Some(DaemonEvent::Error {
                code: "decode_render_delta".to_owned(),
                message: err.to_string(),
            }),
        },
        DaemonMessage::KeyModeChanged {
            pane_id,
            encoded_key_mode,
        } => match decode_key_mode(&encoded_key_mode) {
            Ok(key_mode) => Some(DaemonEvent::KeyModeChanged { pane_id, key_mode }),
            Err(err) => Some(DaemonEvent::Error {
                code: "decode_key_mode".to_owned(),
                message: err.to_string(),
            }),
        },
        DaemonMessage::PaneStatusUpdate(update) => Some(DaemonEvent::PaneStatusUpdate(update)),
        DaemonMessage::PaneClosed { pane_id, exit_code } => {
            Some(DaemonEvent::PaneClosed { pane_id, exit_code })
        }
        DaemonMessage::ApprovalRequest(req) => Some(DaemonEvent::ApprovalRequest(req)),
        DaemonMessage::ApprovalResolved {
            approval_id,
            applied,
            reason,
        } => Some(DaemonEvent::ApprovalResolved {
            approval_id,
            applied,
            reason,
        }),
        DaemonMessage::HookEventNotice(notice) => Some(DaemonEvent::HookEventNotice(notice)),
        DaemonMessage::ClipboardWrite { pane_id, text } => {
            Some(DaemonEvent::ClipboardWrite { pane_id, text })
        }
        DaemonMessage::Error { code, message } => Some(DaemonEvent::Error { code, message }),
        DaemonMessage::PaneSpawned { .. }
        | DaemonMessage::PaneAttached { .. }
        | DaemonMessage::PaneDetached { .. }
        | DaemonMessage::Pong { .. }
        | DaemonMessage::PaneList { .. }
        | DaemonMessage::PanePids { .. }
        | DaemonMessage::Ack
        | DaemonMessage::ShutdownAck
        | DaemonMessage::ApprovalSubmissionOutcome { .. }
        | DaemonMessage::PendingAsksList { .. }
        | DaemonMessage::MthopPeersList { .. }
        | DaemonMessage::TimelineList { .. }
        | DaemonMessage::HookEventsList { .. }
        | DaemonMessage::HookHistoryList(_)
        | DaemonMessage::DaemonInfo { .. }
        | DaemonMessage::PacksList { .. }
        | DaemonMessage::MthopBusState { .. }
        | DaemonMessage::ExactCommand { .. }
        | DaemonMessage::MthopPeerLocations { .. }
        | DaemonMessage::MthopSessionsForgotten { .. }
        | DaemonMessage::MthopResumableSessions { .. }
        | DaemonMessage::MthopSessionResumed { .. }
        | DaemonMessage::MthopQuota { .. }
        | DaemonMessage::MthopDismissSupport { .. }
        | DaemonMessage::MthopQuestionsDismissed { .. }
        | DaemonMessage::PaneTags { .. }
        | DaemonMessage::AgentReports { .. }
        | DaemonMessage::AgentStates { .. }
        | DaemonMessage::AppPresence { .. }
        | DaemonMessage::MthopSessionAccounts { .. }
        | DaemonMessage::FindResult { .. }
        | DaemonMessage::PaneText { .. }
        | DaemonMessage::ForegroundProgram { .. }
        | DaemonMessage::DaemonSettings(_)
        | DaemonMessage::ApprovalLevelSet(_)
        | DaemonMessage::ApprovalDecisions(_) => None,
        DaemonMessage::ApprovalLevelChanged(level) => {
            Some(DaemonEvent::ApprovalLevelChanged(level))
        }
    }
}

fn unexpected_reply(expected: &'static str, msg: &DaemonMessage) -> DaemonError {
    let actual = match msg {
        DaemonMessage::PaneSpawned { .. } => "PaneSpawned",
        DaemonMessage::PaneAttached { .. } => "PaneAttached",
        DaemonMessage::PaneDetached { .. } => "PaneDetached",
        DaemonMessage::PaneClosed { .. } => "PaneClosed",
        DaemonMessage::RenderDelta(_) => "RenderDelta",
        DaemonMessage::PaneStatusUpdate(_) => "PaneStatusUpdate",
        DaemonMessage::ApprovalRequest(_) => "ApprovalRequest",
        DaemonMessage::ApprovalResolved { .. } => "ApprovalResolved",
        DaemonMessage::HookEventNotice(_) => "HookEventNotice",
        DaemonMessage::ClipboardWrite { .. } => "ClipboardWrite",
        DaemonMessage::PaneText { .. } => "PaneText",
        DaemonMessage::ForegroundProgram { .. } => "ForegroundProgram",
        DaemonMessage::Error { .. } => "Error",
        DaemonMessage::Pong { .. } => "Pong",
        DaemonMessage::PaneList { .. } => "PaneList",
        DaemonMessage::PanePids { .. } => "PanePids",
        DaemonMessage::Ack => "Ack",
        DaemonMessage::KeyModeChanged { .. } => "KeyModeChanged",
        DaemonMessage::ShutdownAck => "ShutdownAck",
        DaemonMessage::AppPresence { .. } => "AppPresence",
        DaemonMessage::ApprovalSubmissionOutcome { .. } => "ApprovalSubmissionOutcome",
        DaemonMessage::PendingAsksList { .. } => "PendingAsksList",
        DaemonMessage::MthopPeersList { .. } => "MthopPeersList",
        DaemonMessage::MthopDismissSupport { .. } => "MthopDismissSupport",
        DaemonMessage::MthopQuestionsDismissed { .. } => "MthopQuestionsDismissed",
        DaemonMessage::TimelineList { .. } => "TimelineList",
        DaemonMessage::HookEventsList { .. } => "HookEventsList",
        DaemonMessage::HookHistoryList(_) => "HookHistoryList",
        DaemonMessage::DaemonInfo { .. } => "DaemonInfo",
        DaemonMessage::PacksList { .. } => "PacksList",
        DaemonMessage::MthopBusState { .. } => "MthopBusState",
        DaemonMessage::ExactCommand { .. } => "ExactCommand",
        DaemonMessage::MthopPeerLocations { .. } => "MthopPeerLocations",
        DaemonMessage::MthopSessionsForgotten { .. } => "MthopSessionsForgotten",
        DaemonMessage::MthopResumableSessions { .. } => "MthopResumableSessions",
        DaemonMessage::MthopSessionResumed { .. } => "MthopSessionResumed",
        DaemonMessage::MthopQuota { .. } => "MthopQuota",
        DaemonMessage::PaneTags { .. } => "PaneTags",
        DaemonMessage::AgentReports { .. } => "AgentReports",
        DaemonMessage::AgentStates { .. } => "AgentStates",
        DaemonMessage::MthopSessionAccounts { .. } => "MthopSessionAccounts",
        DaemonMessage::FindResult { .. } => "FindResult",
        DaemonMessage::DaemonSettings(_) => "DaemonSettings",
        DaemonMessage::ApprovalLevelSet(_) => "ApprovalLevelSet",
        DaemonMessage::ApprovalLevelChanged(_) => "ApprovalLevelChanged",
        DaemonMessage::ApprovalDecisions(_) => "ApprovalDecisions",
    };
    DaemonError::UnexpectedReply { expected, actual }
}
