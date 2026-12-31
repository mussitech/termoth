use std::fmt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use gpui::Global;
use termoth_daemon::{
    AttachedPane, DaemonClient, DaemonConfig, DaemonError, DaemonEvent, DaemonServer,
};
use termoth_protocol::{
    ApprovalId, ApprovalRequest, HookEventNotice, PaneId, PaneStatusUpdate, PaneSummary,
    SpawnPaneRequest, TerminalSize,
};
use termoth_ui::SplitAxis;
use termoth_ui::layout::ProjectId;
use termoth_vt::{KeyModeState, RenderFrameDelta};
use thiserror::Error;
use tokio::runtime::{Builder as TokioRuntimeBuilder, Handle as TokioHandle, Runtime};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

const UI_EVENT_QUEUE_CAPACITY: usize = 256;
const FAST_CMD_QUEUE_CAPACITY: usize = 512;
const SIBLING_CONNECT_ATTEMPTS: usize = 20;
const SIBLING_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(50);
const EMBEDDED_CONNECT_ATTEMPTS: usize = 10;
const EMBEDDED_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(20);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Errors encountered while initializing the dedicated Tokio background runtime.
#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("failed to initialize Tokio runtime: {0}")]
    Init(#[from] std::io::Error),
}

/// GPUI global owning the dedicated multi-threaded Tokio runtime for `termoth-daemon` IPC.
///
/// GPUI 0.3.0 runs on its own platform foreground/background executors without a Tokio reactor;
/// all async daemon tasks are explicitly spawned onto [`Self::handle`].
pub struct TokioRuntimeGlobal {
    runtime: Option<Runtime>,
    handle: TokioHandle,
}

impl fmt::Debug for TokioRuntimeGlobal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokioRuntimeGlobal")
            .field("active", &self.runtime.is_some())
            .finish()
    }
}

impl Global for TokioRuntimeGlobal {}

impl TokioRuntimeGlobal {
    /// Creates a new multi-threaded Tokio runtime with I/O and timer drivers enabled.
    pub fn new() -> Result<Self, RuntimeError> {
        let runtime = TokioRuntimeBuilder::new_multi_thread()
            .thread_name("termoth-tokio")
            .enable_all()
            .build()?;
        let handle = runtime.handle().clone();
        Ok(Self {
            runtime: Some(runtime),
            handle,
        })
    }

    /// Returns a clonable handle to spawn async `termoth-daemon` work from GPUI callbacks.
    #[must_use]
    pub fn handle(&self) -> TokioHandle {
        self.handle.clone()
    }
}

impl Drop for TokioRuntimeGlobal {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
        }
    }
}

/// Semantic placement intent accompanying an asynchronous `spawn_pane` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnPurpose {
    /// Initial shell pane created on startup when the daemon has no live panes.
    Initial,
    /// New tab inside an existing workspace project.
    NewTab { project_id: ProjectId },
    /// Binary split adjacent to an existing target pane.
    Split {
        target_pane: PaneId,
        axis: SplitAxis,
    },
    /// New workspace project group rooted at `root_path`.
    NewWorkspace { name: String, root_path: PathBuf },
    /// Fresh replacement shell for an existing pane.
    Restart { replacing_pane: PaneId },
}

/// Events bridged from Tokio `termoth-daemon` tasks back onto the GPUI foreground thread.
pub enum DaemonUiEvent {
    /// Connected to `termothd` (external or in-process) with the current live pane list.
    Connected {
        existing_panes: Vec<PaneSummary>,
        embedded: bool,
    },
    /// Initial or manual connection attempt failed.
    ConnectionFailed { message: String },
    /// Active IPC connection closed.
    Disconnected,
    /// Response to an explicit `list_panes` refresh.
    PaneList { panes: Vec<PaneSummary> },
    /// A newly spawned pane is ready to be placed in the workspace and attached.
    PaneSpawned {
        pane_id: PaneId,
        purpose: SpawnPurpose,
        initial_size: TerminalSize,
    },
    /// Pane attachment succeeded with an authoritative full viewport snapshot.
    PaneAttached(Box<AttachedPane>),
    /// Incremental VSync-paced viewport delta from `termothd`.
    RenderDelta {
        pane_id: PaneId,
        seq: u64,
        delta: Box<RenderFrameDelta>,
    },
    /// Updated keyboard mode flags synced into the local 0-RTT [`termoth_vt::KeyEncoder`].
    KeyModeChanged {
        pane_id: PaneId,
        key_mode: KeyModeState,
    },
    /// Pane status, title, working directory, or exit code update.
    PaneStatusUpdate(PaneStatusUpdate),
    /// Pane process exited or was closed.
    PaneClosed {
        pane_id: PaneId,
        exit_code: Option<i32>,
    },
    /// Pending approval request emitted by `termothd`.
    ApprovalRequest(ApprovalRequest),
    /// Approval resolution outcome emitted by `termothd`.
    ApprovalResolved {
        approval_id: ApprovalId,
        applied: bool,
        reason: Option<String>,
    },
    /// External or shell-integration hook event notice.
    HookEventNotice(HookEventNotice),
    /// Non-fatal daemon RPC or decode error.
    Error {
        context: &'static str,
        message: String,
    },
}

impl fmt::Debug for DaemonUiEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connected {
                existing_panes,
                embedded,
            } => f
                .debug_struct("Connected")
                .field("existing_panes", &existing_panes.len())
                .field("embedded", embedded)
                .finish(),
            Self::ConnectionFailed { message } => f
                .debug_struct("ConnectionFailed")
                .field("message", message)
                .finish(),
            Self::Disconnected => f.write_str("Disconnected"),
            Self::PaneList { panes } => f
                .debug_struct("PaneList")
                .field("count", &panes.len())
                .finish(),
            Self::PaneSpawned {
                pane_id,
                purpose,
                initial_size,
            } => f
                .debug_struct("PaneSpawned")
                .field("pane_id", pane_id)
                .field("purpose", purpose)
                .field("initial_size", initial_size)
                .finish(),
            Self::PaneAttached(attached) => f
                .debug_struct("PaneAttached")
                .field("pane_id", &attached.pane_id)
                .field("seq", &attached.seq)
                .finish(),
            Self::RenderDelta { pane_id, seq, .. } => f
                .debug_struct("RenderDelta")
                .field("pane_id", pane_id)
                .field("seq", seq)
                .finish(),
            Self::KeyModeChanged { pane_id, key_mode } => f
                .debug_struct("KeyModeChanged")
                .field("pane_id", pane_id)
                .field("key_mode", key_mode)
                .finish(),
            Self::PaneStatusUpdate(update) => {
                f.debug_tuple("PaneStatusUpdate").field(update).finish()
            }
            Self::PaneClosed { pane_id, exit_code } => f
                .debug_struct("PaneClosed")
                .field("pane_id", pane_id)
                .field("exit_code", exit_code)
                .finish(),
            Self::ApprovalRequest(req) => f.debug_tuple("ApprovalRequest").field(req).finish(),
            Self::ApprovalResolved {
                approval_id,
                applied,
                reason,
            } => f
                .debug_struct("ApprovalResolved")
                .field("approval_id", approval_id)
                .field("applied", applied)
                .field("reason", reason)
                .finish(),
            Self::HookEventNotice(notice) => {
                f.debug_tuple("HookEventNotice").field(notice).finish()
            }
            Self::Error { context, message } => f
                .debug_struct("Error")
                .field("context", context)
                .field("message", message)
                .finish(),
        }
    }
}

enum FastLaneCommand {
    Input { pane_id: PaneId, bytes: Vec<u8> },
    FrameAck { pane_id: PaneId, seq: u64 },
}

struct ConnectionState {
    client: Option<Arc<DaemonClient>>,
    fast_tx: Option<mpsc::Sender<FastLaneCommand>>,
    embedded_shutdown: Option<oneshot::Sender<()>>,
    pump_task: Option<JoinHandle<()>>,
    fast_task: Option<JoinHandle<()>>,
}

impl Default for ConnectionState {
    fn default() -> Self {
        Self {
            client: None,
            fast_tx: None,
            embedded_shutdown: None,
            pump_task: None,
            fast_task: None,
        }
    }
}

/// Non-blocking bridge between the GPUI UI thread and `termoth-daemon` running on Tokio.
///
/// Connects to an already-running `termothd`, spawns a sibling `termothd` binary when available,
/// or starts an in-process [`DaemonServer`] fallback on [`TokioRuntimeGlobal`] so the desktop
/// shell always boots into a live PTY/VT session.
pub struct DaemonBridge {
    rt: TokioHandle,
    event_tx: async_channel::Sender<DaemonUiEvent>,
    state: Arc<StdMutex<ConnectionState>>,
}

impl fmt::Debug for DaemonBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let connected = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .client
            .is_some();
        f.debug_struct("DaemonBridge")
            .field("connected", &connected)
            .finish_non_exhaustive()
    }
}

impl DaemonBridge {
    /// Starts the background daemon connection/bootstrap flow and returns the bounded receiver
    /// to pump on GPUI's foreground executor.
    #[must_use]
    pub fn start(rt: TokioHandle) -> (Self, async_channel::Receiver<DaemonUiEvent>) {
        let (event_tx, event_rx) = async_channel::bounded(UI_EVENT_QUEUE_CAPACITY);
        let bridge = Self {
            rt,
            event_tx,
            state: Arc::new(StdMutex::new(ConnectionState::default())),
        };
        bridge.connect();
        (bridge, event_rx)
    }

    /// Initiates a fresh daemon connection attempt (or reconnects after a disconnect).
    pub fn reconnect(&self) {
        self.connect();
    }

    fn connect(&self) {
        let rt = self.rt.clone();
        let event_tx = self.event_tx.clone();
        let state = Arc::clone(&self.state);

        let task = self.rt.spawn(async move {
            let (mut client, embedded_shutdown) = match connect_or_start_daemon(&rt).await {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to connect to or start termothd");
                    let _ = event_tx
                        .send(DaemonUiEvent::ConnectionFailed {
                            message: err.to_string(),
                        })
                        .await;
                    return;
                }
            };

            let embedded = embedded_shutdown.is_some();
            let event_stream = client.take_events();
            let client = Arc::new(client);

            let (fast_tx, mut fast_rx) = mpsc::channel::<FastLaneCommand>(FAST_CMD_QUEUE_CAPACITY);
            let fast_client = Arc::clone(&client);
            let fast_task = rt.spawn(async move {
                while let Some(cmd) = fast_rx.recv().await {
                    match cmd {
                        FastLaneCommand::Input { pane_id, bytes } => {
                            // Never log raw input bytes (security invariant).
                            if let Err(err) = fast_client.send_input_async(pane_id, bytes).await {
                                tracing::debug!(
                                    %pane_id,
                                    error = %err,
                                    "failed to forward fast-lane input bytes"
                                );
                            }
                        }
                        FastLaneCommand::FrameAck { pane_id, seq } => {
                            if let Err(err) = fast_client.frame_ack(pane_id, seq).await {
                                tracing::debug!(
                                    %pane_id,
                                    seq,
                                    error = %err,
                                    "failed to forward frame ack"
                                );
                            }
                        }
                    }
                }
            });

            {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(prev_fast) = guard.fast_task.take() {
                    prev_fast.abort();
                }
                guard.client = Some(Arc::clone(&client));
                guard.fast_tx = Some(fast_tx);
                guard.fast_task = Some(fast_task);
                if embedded_shutdown.is_some() {
                    guard.embedded_shutdown = embedded_shutdown;
                }
            }

            let existing_panes = match client.list_panes().await {
                Ok(panes) => panes,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to list panes after connecting");
                    Vec::new()
                }
            };

            if event_tx
                .send(DaemonUiEvent::Connected {
                    existing_panes,
                    embedded,
                })
                .await
                .is_err()
            {
                return;
            }

            if let Some(mut stream) = event_stream {
                while let Some(ev) = stream.recv().await {
                    if event_tx.send(map_daemon_event(ev)).await.is_err() {
                        break;
                    }
                }
            }

            {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.client = None;
                guard.fast_tx = None;
                if let Some(fast_task) = guard.fast_task.take() {
                    fast_task.abort();
                }
            }
            let _ = event_tx.send(DaemonUiEvent::Disconnected).await;
        });

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = guard.pump_task.replace(task) {
            prev.abort();
        }
    }

    fn current_client(&self) -> Option<Arc<DaemonClient>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .client
            .clone()
    }

    /// Queries the daemon for all currently live panes.
    pub fn list_panes(&self) {
        let Some(client) = self.current_client() else {
            return;
        };
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            match client.list_panes().await {
                Ok(panes) => {
                    let _ = event_tx.send(DaemonUiEvent::PaneList { panes }).await;
                }
                Err(err) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::Error {
                            context: "list_panes",
                            message: err.to_string(),
                        })
                        .await;
                }
            }
        });
    }

    /// Spawns a new persistent PTY/VT pane on `termothd` without blocking the UI thread.
    pub fn spawn_pane(
        &self,
        request: SpawnPaneRequest,
        title: Option<String>,
        purpose: SpawnPurpose,
    ) {
        let Some(client) = self.current_client() else {
            return;
        };
        let initial_size = request.size;
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            match client.spawn_pane(request, title).await {
                Ok(pane_id) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::PaneSpawned {
                            pane_id,
                            purpose,
                            initial_size,
                        })
                        .await;
                }
                Err(err) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::Error {
                            context: "spawn_pane",
                            message: err.to_string(),
                        })
                        .await;
                }
            }
        });
    }

    /// Attaches the UI to `pane_id` at `size`, receiving an authoritative viewport snapshot.
    pub fn attach_pane(&self, pane_id: PaneId, size: TerminalSize) {
        let Some(client) = self.current_client() else {
            return;
        };
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            match client.attach_pane(pane_id, size).await {
                Ok(attached) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::PaneAttached(Box::new(attached)))
                        .await;
                }
                Err(err) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::Error {
                            context: "attach_pane",
                            message: err.to_string(),
                        })
                        .await;
                }
            }
        });
    }

    /// Detaches UI subscriptions from `pane_id` without closing its underlying shell process.
    pub fn detach_pane(&self, pane_id: PaneId) {
        let Some(client) = self.current_client() else {
            return;
        };
        self.rt.spawn(async move {
            if let Err(err) = client.detach_pane(pane_id).await {
                tracing::debug!(%pane_id, error = %err, "detach_pane failed");
            }
        });
    }

    /// Enqueues 0-RTT encoded terminal input bytes onto the ordered fast lane (never logs bytes).
    pub fn send_input_async(&self, pane_id: PaneId, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let fast_tx = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fast_tx
            .clone();
        if let Some(tx) = fast_tx
            && tx
                .try_send(FastLaneCommand::Input { pane_id, bytes })
                .is_err()
        {
            tracing::debug!(%pane_id, "dropping terminal input because fast-lane queue is full");
        }
    }

    /// Updates both VT screen and PTY kernel dimensions for `pane_id`.
    pub fn resize_pane(&self, pane_id: PaneId, size: TerminalSize) {
        let Some(client) = self.current_client() else {
            return;
        };
        self.rt.spawn(async move {
            if let Err(err) = client.resize_pane(pane_id, size).await {
                tracing::debug!(%pane_id, cols = size.cols, rows = size.rows, error = %err, "resize_pane failed");
            }
        });
    }

    /// Acknowledges presentation of frame `seq` so `termothd` can release the next VSync delta.
    pub fn frame_ack(&self, pane_id: PaneId, seq: u64) {
        let fast_tx = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fast_tx
            .clone();
        if let Some(tx) = fast_tx {
            let _ = tx.try_send(FastLaneCommand::FrameAck { pane_id, seq });
        }
    }

    /// Closes `pane_id` through the daemon's Drain-on-Close lifecycle.
    pub fn close_pane(&self, pane_id: PaneId, force: bool) {
        let Some(client) = self.current_client() else {
            return;
        };
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            match client.close_pane(pane_id, force).await {
                Ok(exit_code) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::PaneClosed { pane_id, exit_code })
                        .await;
                }
                Err(err) => {
                    tracing::debug!(%pane_id, error = %err, "close_pane returned error");
                }
            }
        });
    }
}

impl Drop for DaemonBridge {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pump) = guard.pump_task.take() {
            pump.abort();
        }
        if let Some(fast) = guard.fast_task.take() {
            fast.abort();
        }
        guard.fast_tx = None;
        guard.client = None;
        if let Some(shutdown_tx) = guard.embedded_shutdown.take() {
            let _ = shutdown_tx.send(());
        }
    }
}

fn map_daemon_event(event: DaemonEvent) -> DaemonUiEvent {
    match event {
        DaemonEvent::RenderDelta {
            pane_id,
            seq,
            delta,
        } => DaemonUiEvent::RenderDelta {
            pane_id,
            seq,
            delta: Box::new(delta),
        },
        DaemonEvent::KeyModeChanged { pane_id, key_mode } => {
            DaemonUiEvent::KeyModeChanged { pane_id, key_mode }
        }
        DaemonEvent::PaneStatusUpdate(update) => DaemonUiEvent::PaneStatusUpdate(update),
        DaemonEvent::PaneClosed { pane_id, exit_code } => {
            DaemonUiEvent::PaneClosed { pane_id, exit_code }
        }
        DaemonEvent::ApprovalRequest(req) => DaemonUiEvent::ApprovalRequest(req),
        DaemonEvent::ApprovalResolved {
            approval_id,
            applied,
            reason,
        } => DaemonUiEvent::ApprovalResolved {
            approval_id,
            applied,
            reason,
        },
        DaemonEvent::HookEventNotice(notice) => DaemonUiEvent::HookEventNotice(notice),
        DaemonEvent::Error { code, message } => DaemonUiEvent::Error {
            context: "daemon_event",
            message: format!("{code}: {message}"),
        },
    }
}

fn is_fatal_security_error(err: &DaemonError) -> bool {
    matches!(
        err,
        DaemonError::UnsafeSocketPath { .. }
            | DaemonError::InsecurePermissions { .. }
            | DaemonError::InvalidEndpoint { .. }
    )
}

fn sibling_daemon_binary() -> Option<PathBuf> {
    let current_exe = std::env::current_exe().ok()?;
    let parent = current_exe.parent()?;
    let binary_name = if cfg!(windows) {
        "termothd.exe"
    } else {
        "termothd"
    };
    let candidate = parent.join(binary_name);
    candidate.is_file().then_some(candidate)
}

async fn connect_or_start_daemon(
    rt: &TokioHandle,
) -> Result<(DaemonClient, Option<oneshot::Sender<()>>), DaemonError> {
    match DaemonClient::connect_default().await {
        Ok(client) => return Ok((client, None)),
        Err(err) if is_fatal_security_error(&err) => return Err(err),
        Err(err) => {
            tracing::debug!(
                error = %err,
                "default termothd endpoint not reachable; attempting auto-start"
            );
        }
    }

    if let Some(daemon_bin) = sibling_daemon_binary() {
        tracing::info!(binary = %daemon_bin.display(), "spawning sibling termothd daemon");
        match Command::new(&daemon_bin)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_child) => {
                for _ in 0..SIBLING_CONNECT_ATTEMPTS {
                    tokio::time::sleep(SIBLING_CONNECT_RETRY_DELAY).await;
                    match DaemonClient::connect_default().await {
                        Ok(client) => return Ok((client, None)),
                        Err(err) if is_fatal_security_error(&err) => return Err(err),
                        Err(_) => {}
                    }
                }
                tracing::warn!(
                    "sibling termothd did not become connectable in time; falling back to embedded daemon"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to spawn sibling termothd; falling back to embedded daemon"
                );
            }
        }
    }

    let config = DaemonConfig::with_defaults()?;
    match DaemonServer::bind(config).await {
        Ok(server) => {
            tracing::info!(
                endpoint = %server.endpoint(),
                "running in-process embedded termothd server"
            );
            let (shutdown_tx, shutdown_rx) = oneshot::channel();
            rt.spawn(async move {
                if let Err(err) = server.serve_until(shutdown_rx).await {
                    tracing::warn!(error = %err, "embedded termothd stopped with error");
                }
            });

            let mut last_err: Option<DaemonError> = None;
            for attempt in 0..EMBEDDED_CONNECT_ATTEMPTS {
                if attempt > 0 {
                    tokio::time::sleep(EMBEDDED_CONNECT_RETRY_DELAY).await;
                }
                match DaemonClient::connect_default().await {
                    Ok(client) => return Ok((client, Some(shutdown_tx))),
                    Err(err) if is_fatal_security_error(&err) => {
                        let _ = shutdown_tx.send(());
                        return Err(err);
                    }
                    Err(err) => last_err = Some(err),
                }
            }
            let _ = shutdown_tx.send(());
            Err(last_err.unwrap_or(DaemonError::Disconnected))
        }
        Err(DaemonError::AlreadyRunning(_)) => {
            let client = DaemonClient::connect_default().await?;
            Ok((client, None))
        }
        Err(err) => Err(err),
    }
}
