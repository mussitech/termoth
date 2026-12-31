use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use interprocess::local_socket::tokio::prelude::*;
use termoth_protocol::{
    ClientMessage, DaemonMessage, KeyEvent, PROTOCOL_MAJOR, PROTOCOL_MINOR, PaneId,
    SpawnPaneRequest,
};
use termoth_redact::Redactor;
use tokio::sync::{Notify, RwLock, mpsc, oneshot};

use crate::pane_actor::{ClientId, PaneHandle, PaneSpawnParams};
use crate::store_worker::StoreHandle;
use crate::transport::{BoundListener, ClientOutbound, IpcEndpoint, SharedStream, read_framed};
use crate::{DaemonConfig, DaemonError};

struct DaemonState {
    config: DaemonConfig,
    store: StoreHandle,
    redactor: Arc<Redactor>,
    panes: RwLock<BTreeMap<PaneId, PaneHandle>>,
    next_pane_id: AtomicU64,
    next_client_id: AtomicU64,
    exited_tx: mpsc::UnboundedSender<PaneId>,
    shutdown_requested: AtomicBool,
    shutdown_notify: Notify,
}

impl DaemonState {
    fn request_shutdown(&self) {
        if !self.shutdown_requested.swap(true, Ordering::AcqRel) {
            self.shutdown_notify.notify_waiters();
        }
    }

    async fn spawn_pane(
        &self,
        request: SpawnPaneRequest,
        initial_title: Option<String>,
    ) -> Result<PaneId, DaemonError> {
        let pane_id = PaneId(self.next_pane_id.fetch_add(1, Ordering::Relaxed));
        let handle = PaneHandle::spawn(PaneSpawnParams {
            pane_id,
            request,
            initial_title,
            pane_config: self.config.pane_config,
            pty_grace_period_ms: self.config.pty_grace_period_ms,
            idle_compress_after: self.config.idle_compress_after,
            dec2026_max_hold: self.config.dec2026_max_hold,
            store: self.store.clone(),
            redactor: Arc::clone(&self.redactor),
            exited_tx: self.exited_tx.clone(),
        })?;

        self.panes.write().await.insert(pane_id, handle);
        Ok(pane_id)
    }

    async fn get_pane(&self, pane_id: PaneId) -> Option<PaneHandle> {
        self.panes.read().await.get(&pane_id).cloned()
    }

    async fn remove_pane(&self, pane_id: PaneId) -> Option<PaneHandle> {
        self.panes.write().await.remove(&pane_id)
    }

    async fn list_panes(&self) -> Vec<termoth_protocol::PaneSummary> {
        let handles: Vec<PaneHandle> = self.panes.read().await.values().cloned().collect();
        let mut summaries = Vec::with_capacity(handles.len());
        for handle in handles {
            if let Ok(summary) = handle.summary().await {
                summaries.push(summary);
            }
        }
        summaries
    }
}

/// Persistent headless terminal daemon server (`termothd`).
///
/// Owns the local IPC listener, pane actor registry, and serialized SQLite store worker.
/// Disconnecting UI or CLI clients detaches subscriptions without terminating running panes.
pub struct DaemonServer {
    listener: BoundListener,
    state: Arc<DaemonState>,
    exited_rx: mpsc::UnboundedReceiver<PaneId>,
}

impl fmt::Debug for DaemonServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonServer")
            .field("endpoint", self.listener.endpoint())
            .finish_non_exhaustive()
    }
}

impl DaemonServer {
    /// Opens the SQLite store, hardens/binds the owner-only IPC listener, and prepares
    /// [`DaemonServer`] to accept client connections.
    pub async fn bind(config: DaemonConfig) -> Result<Self, DaemonError> {
        let redactor = Arc::new(Redactor::new()?);
        let store = StoreHandle::open(&config.store)?;
        let listener = BoundListener::bind(config.endpoint.clone()).await?;
        let (exited_tx, exited_rx) = mpsc::unbounded_channel();

        let state = Arc::new(DaemonState {
            config,
            store,
            redactor,
            panes: RwLock::new(BTreeMap::new()),
            next_pane_id: AtomicU64::new(1),
            next_client_id: AtomicU64::new(1),
            exited_tx,
            shutdown_requested: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
        });

        Ok(Self {
            listener,
            state,
            exited_rx,
        })
    }

    /// Returns the bound local IPC endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &IpcEndpoint {
        self.listener.endpoint()
    }

    /// Runs the daemon accept loop until `shutdown_rx` resolves or a client issues
    /// `ClientMessage::Shutdown`, then gracefully closes all panes via Drain-on-Close,
    /// flushes SQLite writes, and removes the Unix socket file.
    pub async fn serve_until(
        mut self,
        mut shutdown_rx: oneshot::Receiver<()>,
    ) -> Result<(), DaemonError> {
        tracing::info!(endpoint = %self.listener.endpoint(), "termothd listening");

        loop {
            if self.state.shutdown_requested.load(Ordering::Acquire) {
                break;
            }

            tokio::select! {
                biased;

                _ = &mut shutdown_rx => {
                    self.state.request_shutdown();
                    break;
                }

                () = self.state.shutdown_notify.notified() => {
                    break;
                }

                maybe_exited = self.exited_rx.recv() => {
                    if let Some(pane_id) = maybe_exited {
                        self.state.panes.write().await.remove(&pane_id);
                    }
                }

                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok(stream) => {
                            let state = Arc::clone(&self.state);
                            tokio::spawn(handle_connection(stream, state));
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "IPC accept error");
                        }
                    }
                }
            }
        }

        self.graceful_shutdown().await
    }

    async fn graceful_shutdown(mut self) -> Result<(), DaemonError> {
        // Stop accepting new clients and close every running pane through Drain-on-Close.
        let handles: Vec<PaneHandle> = {
            let mut guard = self.state.panes.write().await;
            std::mem::take(&mut *guard).into_values().collect()
        };

        let close_timeout = Duration::from_millis(self.state.config.pty_grace_period_ms)
            .saturating_add(Duration::from_secs(5));

        let mut close_tasks = Vec::with_capacity(handles.len());
        for handle in handles {
            close_tasks.push(tokio::spawn(async move {
                let _ = tokio::time::timeout(close_timeout, handle.close(false)).await;
            }));
        }
        for task in close_tasks {
            let _ = task.await;
        }

        let _ = tokio::time::timeout(Duration::from_secs(5), self.state.store.flush()).await;
        self.listener.cleanup_socket();
        drop(self.listener);
        tracing::info!("termothd shutdown complete");
        Ok(())
    }
}

async fn handle_connection(stream: LocalSocketStream, state: Arc<DaemonState>) {
    let client_id: ClientId = state.next_client_id.fetch_add(1, Ordering::Relaxed);
    let mut reader = SharedStream::new(stream);
    let writer = reader.clone();
    let (outbound, outbound_rx) = ClientOutbound::channel();
    let writer_task = tokio::spawn(outbound_rx.run_writer(writer));
    let mut attached_panes: HashSet<PaneId> = HashSet::new();
    let mut shutdown_requested_by_client = false;

    loop {
        match read_framed::<_, ClientMessage>(&mut reader).await {
            Ok(Some((_lane, env))) => {
                let req_id = env.req_id;
                match env.payload {
                    ClientMessage::Shutdown => {
                        let _ = outbound
                            .send_reply(req_id, DaemonMessage::ShutdownAck)
                            .await;
                        shutdown_requested_by_client = true;
                        break;
                    }
                    msg => {
                        if let Some(reply) = dispatch_client_message(
                            client_id,
                            req_id,
                            msg,
                            &state,
                            &outbound,
                            &mut attached_panes,
                        )
                        .await
                        {
                            match outbound.send_reply(req_id, reply).await {
                                Ok(crate::transport::OutboundStatus::Closed) | Err(_) => break,
                                Ok(_) => {}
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

    // Detach all pane subscriptions owned by this client WITHOUT closing any running panes.
    if !attached_panes.is_empty() {
        let panes = state.panes.read().await;
        for pane_id in attached_panes {
            if let Some(handle) = panes.get(&pane_id) {
                handle.detach_nonblocking(client_id);
            }
        }
    }

    drop(outbound);
    let _ = tokio::time::timeout(Duration::from_millis(500), writer_task).await;

    if shutdown_requested_by_client {
        state.request_shutdown();
    }
}

async fn dispatch_client_message(
    client_id: ClientId,
    req_id: u64,
    msg: ClientMessage,
    state: &Arc<DaemonState>,
    outbound: &ClientOutbound,
    attached_panes: &mut HashSet<PaneId>,
) -> Option<DaemonMessage> {
    match msg {
        ClientMessage::Ping => Some(DaemonMessage::Pong {
            proto_major: PROTOCOL_MAJOR,
            proto_minor: PROTOCOL_MINOR,
        }),
        ClientMessage::ListPanes => {
            let panes = state.list_panes().await;
            Some(DaemonMessage::PaneList { panes })
        }
        ClientMessage::SpawnPane(request) => match state.spawn_pane(request, None).await {
            Ok(pane_id) => Some(DaemonMessage::PaneSpawned { pane_id }),
            Err(err) => Some(error_reply("spawn_failed", &err)),
        },
        ClientMessage::SpawnPaneWithTitle { request, title } => {
            match state.spawn_pane(request, title).await {
                Ok(pane_id) => Some(DaemonMessage::PaneSpawned { pane_id }),
                Err(err) => Some(error_reply("spawn_failed", &err)),
            }
        }
        ClientMessage::AttachPane { pane_id, size } => {
            let Some(handle) = state.get_pane(pane_id).await else {
                return Some(pane_not_found_reply(pane_id));
            };
            match handle.attach(client_id, size, outbound.clone()).await {
                Ok((snapshot, seq)) => {
                    attached_panes.insert(pane_id);
                    Some(DaemonMessage::PaneAttached {
                        pane_id,
                        snapshot,
                        seq,
                    })
                }
                Err(err) => Some(error_reply("attach_failed", &err)),
            }
        }
        ClientMessage::DetachPane { pane_id } => {
            attached_panes.remove(&pane_id);
            if let Some(handle) = state.get_pane(pane_id).await {
                let _ = handle.detach(client_id).await;
            }
            Some(DaemonMessage::PaneDetached { pane_id })
        }
        ClientMessage::ResizePane { pane_id, size } => {
            let Some(handle) = state.get_pane(pane_id).await else {
                return Some(pane_not_found_reply(pane_id));
            };
            match handle.resize(size).await {
                Ok(()) => Some(DaemonMessage::Ack),
                Err(err) => Some(error_reply("resize_failed", &err)),
            }
        }
        ClientMessage::ClosePane { pane_id, force } => {
            attached_panes.remove(&pane_id);
            let Some(handle) = state.remove_pane(pane_id).await else {
                return Some(pane_not_found_reply(pane_id));
            };
            match handle.close(force).await {
                Ok(exit_code) => Some(DaemonMessage::PaneClosed { pane_id, exit_code }),
                Err(err) => Some(error_reply("close_failed", &err)),
            }
        }
        ClientMessage::InputBytes { pane_id, bytes } => {
            let Some(handle) = state.get_pane(pane_id).await else {
                return (req_id != 0).then(|| pane_not_found_reply(pane_id));
            };
            match handle.send_input(bytes).await {
                Ok(()) => (req_id != 0).then_some(DaemonMessage::Ack),
                Err(err) => (req_id != 0).then(|| error_reply("input_failed", &err)),
            }
        }
        ClientMessage::KeyEvent { pane_id, event } => {
            let Some(handle) = state.get_pane(pane_id).await else {
                return (req_id != 0).then(|| pane_not_found_reply(pane_id));
            };
            let bytes = encode_basic_key_event(&event);
            if bytes.is_empty() {
                return (req_id != 0).then_some(DaemonMessage::Ack);
            }
            match handle.send_input(bytes).await {
                Ok(()) => (req_id != 0).then_some(DaemonMessage::Ack),
                Err(err) => (req_id != 0).then(|| error_reply("input_failed", &err)),
            }
        }
        ClientMessage::FrameAck { pane_id, seq } => {
            if let Some(handle) = state.get_pane(pane_id).await {
                handle.frame_ack(client_id, seq);
            }
            (req_id != 0).then_some(DaemonMessage::Ack)
        }
        ClientMessage::SetPaneTitle { pane_id, title } => {
            let Some(handle) = state.get_pane(pane_id).await else {
                return Some(pane_not_found_reply(pane_id));
            };
            match handle.set_title(title).await {
                Ok(()) => Some(DaemonMessage::Ack),
                Err(err) => Some(error_reply("set_title_failed", &err)),
            }
        }
        ClientMessage::EmitHookEvent(notice) => {
            let Some(handle) = state.get_pane(notice.pane_id).await else {
                return Some(pane_not_found_reply(notice.pane_id));
            };
            match handle.emit_hook(notice).await {
                Ok(()) => Some(DaemonMessage::Ack),
                Err(err) => Some(error_reply("hook_failed", &err)),
            }
        }
        ClientMessage::ResolveApproval { approval_id, .. } => {
            Some(DaemonMessage::ApprovalResolved {
                approval_id,
                applied: false,
                reason: Some("no pending approval matches that id".to_owned()),
            })
        }
        ClientMessage::Shutdown => None,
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
        message: err.to_string(),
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
