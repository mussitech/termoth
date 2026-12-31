use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use termoth_protocol::{
    ClientMessage, DaemonMessage, Envelope, PaneId, PaneSummary, SpawnPaneRequest, TerminalSize,
};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::transport::{
    IpcEndpoint, SharedStream, connect_stream, default_ipc_endpoint, read_framed, write_framed,
};
use crate::{
    AttachedPane, DaemonError, DaemonEvent, decode_key_mode, decode_pane_snapshot,
    decode_render_delta,
};

const CLIENT_EVENT_QUEUE_CAPACITY: usize = 256;

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<DaemonMessage>>>>;

/// Strongly-typed asynchronous IPC client for communicating with `termothd`.
///
/// Demultiplexes correlated request/response RPCs (`ping`, `list_panes`, `spawn_pane`,
/// `attach_pane`, etc.) alongside asynchronous server-pushed events (`RenderDelta`,
/// `KeyModeChanged`, `PaneStatusUpdate`, `PaneClosed`) over a single local socket connection.
pub struct DaemonClient {
    writer: Mutex<SharedStream>,
    pending: PendingMap,
    next_req_id: AtomicU64,
    events_rx: mpsc::Receiver<DaemonEvent>,
    reader_task: JoinHandle<()>,
}

impl fmt::Debug for DaemonClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonClient")
            .field("next_req_id", &self.next_req_id.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

impl DaemonClient {
    /// Connects to `termothd` at the specified [`IpcEndpoint`].
    pub async fn connect(endpoint: &IpcEndpoint) -> Result<Self, DaemonError> {
        let stream = connect_stream(endpoint).await?;
        let mut reader = SharedStream::new(stream);
        let writer = reader.clone();

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, events_rx) = mpsc::channel::<DaemonEvent>(CLIENT_EVENT_QUEUE_CAPACITY);

        let reader_pending = Arc::clone(&pending);
        let reader_task = tokio::spawn(async move {
            loop {
                match read_framed::<_, DaemonMessage>(&mut reader).await {
                    Ok(Some((_lane, env))) => {
                        if env.req_id != 0 {
                            let waiter = { reader_pending.lock().await.remove(&env.req_id) };
                            if let Some(tx) = waiter {
                                let _ = tx.send(env.payload);
                                continue;
                            }
                        }
                        if let Some(event) = daemon_message_to_event(env.payload)
                            && events_tx.send(event).await.is_err()
                        {
                            break;
                        }
                    }
                    Ok(None) | Err(_) => break,
                }
            }

            // Fail all in-flight RPC callers immediately on disconnect.
            let mut map = reader_pending.lock().await;
            map.clear();
        });

        Ok(Self {
            writer: Mutex::new(writer),
            pending,
            next_req_id: AtomicU64::new(1),
            events_rx,
            reader_task,
        })
    }

    /// Connects to `termothd` at the platform's default owner-only IPC endpoint.
    pub async fn connect_default() -> Result<Self, DaemonError> {
        let endpoint = default_ipc_endpoint()?;
        Self::connect(&endpoint).await
    }

    async fn request(&self, msg: ClientMessage) -> Result<DaemonMessage, DaemonError> {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let lane = msg.default_lane();
        let envelope = Envelope::new(req_id, msg);

        let (tx, rx) = oneshot::channel();
        {
            self.pending.lock().await.insert(req_id, tx);
        }

        let write_res = {
            let mut writer = self.writer.lock().await;
            write_framed(&mut *writer, lane, &envelope).await
        };
        if let Err(err) = write_res {
            self.pending.lock().await.remove(&req_id);
            return Err(err);
        }

        let reply = rx.await.map_err(|_| DaemonError::Disconnected)?;
        if let DaemonMessage::Error { code, message } = reply {
            return Err(DaemonError::Remote { code, message });
        }
        Ok(reply)
    }

    async fn send_fire_and_forget(&self, msg: ClientMessage) -> Result<(), DaemonError> {
        let lane = msg.default_lane();
        let envelope = Envelope::new(0, msg);
        let mut writer = self.writer.lock().await;
        write_framed(&mut *writer, lane, &envelope).await
    }

    /// Probes daemon liveness and returns `(protocol_major, protocol_minor)`.
    pub async fn ping(&self) -> Result<(u16, u16), DaemonError> {
        match self.request(ClientMessage::Ping).await? {
            DaemonMessage::Pong {
                proto_major,
                proto_minor,
            } => Ok((proto_major, proto_minor)),
            other => Err(unexpected_reply("Pong", &other)),
        }
    }

    /// Returns summaries of all currently live panes managed by `termothd`.
    pub async fn list_panes(&self) -> Result<Vec<PaneSummary>, DaemonError> {
        match self.request(ClientMessage::ListPanes).await? {
            DaemonMessage::PaneList { panes } => Ok(panes),
            other => Err(unexpected_reply("PaneList", &other)),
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

    /// Receives the next asynchronous daemon-pushed event, or `None` once disconnected.
    pub async fn recv_event(&mut self) -> Option<DaemonEvent> {
        self.events_rx.recv().await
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
        DaemonMessage::Error { code, message } => Some(DaemonEvent::Error { code, message }),
        DaemonMessage::PaneSpawned { .. }
        | DaemonMessage::PaneAttached { .. }
        | DaemonMessage::PaneDetached { .. }
        | DaemonMessage::Pong { .. }
        | DaemonMessage::PaneList { .. }
        | DaemonMessage::Ack
        | DaemonMessage::ShutdownAck => None,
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
        DaemonMessage::Error { .. } => "Error",
        DaemonMessage::Pong { .. } => "Pong",
        DaemonMessage::PaneList { .. } => "PaneList",
        DaemonMessage::Ack => "Ack",
        DaemonMessage::KeyModeChanged { .. } => "KeyModeChanged",
        DaemonMessage::ShutdownAck => "ShutdownAck",
    };
    DaemonError::UnexpectedReply { expected, actual }
}
