use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use termoth_protocol::{
    AgentActivity, DaemonMessage, FindMatch, FindOutcome, FindStep, HookEventNotice,
    MAX_CLIPBOARD_WRITE_BYTES, MAX_FRAME_BYTES, MAX_PANE_TEXT_BYTES, MouseInput, PaneId,
    PaneStatus, PaneStatusUpdate, PaneSummary, RenderDeltaPayload, ScrollTo, SpawnPaneRequest,
    TerminalSize,
};
use termoth_pty::{PtyConfig, PtyError, PtySession, PtySize, PtyWriter};
use termoth_redact::Redactor;
use termoth_store::{
    NewNotification, NewPane, NotificationSeverity, NotificationSource,
    PaneStatus as StorePaneStatus, RowId,
};
use termoth_vt::{
    ClipboardEntry, ClipboardLocation, CompressionMode, CursorSnapshot, DirtyRow, GhosttyPane,
    GridSizePx, KeyModeState, KittyDelta, KittyImageData, KittyPlacement, PaneConfig,
    ProgramStatusState, PromptExitCode, RenderColors, RenderDirtyKind, RenderFrameDelta, RunCells,
    ScrollPosition, SemanticEventKind, VtEffect, VtEngine, VtError,
};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::control_plane::ControlPlane;
use crate::pane_input::{InputRefused, PaneInput};
use crate::pane_mouse::{MouseReporter, MouseTarget, PendingMouse};
use crate::pane_scroll::PendingScrolls;
use crate::pane_start::PaneStarts;
use crate::program_turn::ProgramTurn;
use crate::store_worker::{DEFAULT_WORKSPACE_ID, StoreHandle, now_unix_ms, now_unix_u64};
use crate::transport::{ClientOutbound, OutboundStatus};
use crate::{
    DaemonError, MAX_COLS, MAX_KITTY_PLACEMENTS, MAX_METADATA_STR_BYTES, MAX_PENDING_KITTY_BYTES,
    MAX_QUEUED_INPUT_BYTES, MAX_ROWS, MAX_SPAWN_ARGS, MAX_SPAWN_ENV, PaneSnapshotPayload,
    encode_key_mode, encode_pane_snapshot, encode_render_delta,
};

/// Unique identifier for a connected IPC client session.
pub(crate) type ClientId = u64;

/// Kept free in a frame beside its rows and images: the message header, the row numbers, the exit
/// codes and, in a snapshot, the title and folder.
const FRAME_RESERVE_BYTES: usize = 32 * 1024;
/// Upper bounds of the encoded size of an image without its pixels, and of the mark of one run.
const IMAGE_WIRE_BYTES: usize = 48;
const MARK_WIRE_BYTES: usize = 6;
const CMD_QUEUE_CAPACITY: usize = 256;
const PTY_BRIDGE_CAPACITY: usize = 32;
const MAX_PTY_BATCH_BYTES: usize = 64 * 1024;
pub(crate) const FORCE_CLOSE_GRACE_MS: u64 = 50;
/// Brief anti-flash hold after a grid resize so an interactive shell's `SIGWINCH` prompt
/// redraw lands inside the resized `Full` frame instead of flashing a blanked prompt.
const POST_RESIZE_RENDER_HOLD: Duration = Duration::from_millis(24);

/// Validates terminal grid dimensions consistently across `SpawnPane`, `ResizePane`, and `AttachPane`.
pub(crate) fn validate_terminal_size(size: TerminalSize) -> Result<(), DaemonError> {
    if size.cols == 0 || size.cols > MAX_COLS || size.rows == 0 || size.rows > MAX_ROWS {
        return Err(DaemonError::InvalidRequest(
            "terminal dimensions must be within 1..=1024 cols and 1..=512 rows",
        ));
    }
    Ok(())
}

/// Validates all bounded resource fields on a `SpawnPaneRequest` and optional initial title.
pub(crate) fn validate_spawn_request(
    request: &SpawnPaneRequest,
    initial_title: Option<&str>,
) -> Result<(), DaemonError> {
    validate_terminal_size(request.size)?;

    if request.args.len() > MAX_SPAWN_ARGS {
        return Err(DaemonError::LimitExceeded(
            "spawn request exceeds maximum argument count",
        ));
    }
    if request.env.len() > MAX_SPAWN_ENV {
        return Err(DaemonError::LimitExceeded(
            "spawn request exceeds maximum environment variable count",
        ));
    }
    if request
        .shell
        .as_ref()
        .is_some_and(|s| s.len() > MAX_METADATA_STR_BYTES)
    {
        return Err(DaemonError::LimitExceeded(
            "shell path exceeds maximum metadata length",
        ));
    }
    if request
        .cwd
        .as_ref()
        .is_some_and(|s| s.len() > MAX_METADATA_STR_BYTES)
    {
        return Err(DaemonError::LimitExceeded(
            "cwd exceeds maximum metadata length",
        ));
    }
    if initial_title.is_some_and(|t| t.len() > MAX_METADATA_STR_BYTES) {
        return Err(DaemonError::LimitExceeded(
            "pane title exceeds maximum metadata length",
        ));
    }
    if request
        .args
        .iter()
        .any(|arg| arg.len() > MAX_METADATA_STR_BYTES)
    {
        return Err(DaemonError::LimitExceeded(
            "spawn argument exceeds maximum metadata length",
        ));
    }
    if request
        .env
        .iter()
        .any(|(k, v)| k.len() > MAX_METADATA_STR_BYTES || v.len() > MAX_METADATA_STR_BYTES)
    {
        return Err(DaemonError::LimitExceeded(
            "spawn environment entry exceeds maximum metadata length",
        ));
    }
    Ok(())
}

enum PtyBridgeEvent {
    Output(Vec<u8>),
    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeOutcome {
    Unchanged,
    PixelOnly,
    GridChanged,
}

pub(crate) enum PaneCmd {
    Clear,
    /// The terminal's foreground process group, where the OS has one.
    ForegroundGroup {
        reply: oneshot::Sender<Option<u32>>,
    },
    /// The history and screen as text, for the person to copy.
    ReadText {
        reply: oneshot::Sender<Result<(String, bool), DaemonError>>,
    },
    Attach {
        req_id: u64,
        client_id: ClientId,
        size: TerminalSize,
        outbound: ClientOutbound,
        reply: oneshot::Sender<Result<(), DaemonError>>,
    },
    Detach {
        client_id: ClientId,
        reply: Option<oneshot::Sender<()>>,
    },
    Resize {
        size: TerminalSize,
        reply: oneshot::Sender<Result<(), DaemonError>>,
    },
    FrameAck {
        client_id: ClientId,
        seq: u64,
    },
    /// A press or a release. The reply comes once its bytes, if any, have their place in the queue.
    MouseButton {
        client_id: ClientId,
        input: MouseInput,
        reply: oneshot::Sender<()>,
    },
    /// A search of the history. Dropping `reply` answers [`FindOutcome::Stopped`]; an engine error
    /// is sent on it.
    Find {
        client_id: ClientId,
        query: String,
        case_sensitive: bool,
        step: FindStep,
        reply: FindReply,
    },
    SetTitle {
        title: String,
        reply: oneshot::Sender<Result<(), DaemonError>>,
    },
    GetSummary {
        reply: oneshot::Sender<PaneSummary>,
    },
    Close {
        force: bool,
        reply: oneshot::Sender<Result<Option<i32>, DaemonError>>,
    },
}

type FindReply = oneshot::Sender<Result<FindOutcome, DaemonError>>;

/// Handle stored in the daemon registry for interacting with a live [`PaneActor`].
#[derive(Clone)]
pub(crate) struct PaneHandle {
    pane_id: PaneId,
    shell_pid: Option<u32>,
    cmd_tx: mpsc::Sender<PaneCmd>,
    input: PaneInput,
    scrolls: Arc<PendingScrolls>,
    pending_mouse: Arc<PendingMouse>,
    /// Written by the actor; read without it, which a pane that is closing no longer answers.
    turn: Arc<StdMutex<ProgramTurn>>,
    closing_rx: watch::Receiver<bool>,
    done_rx: watch::Receiver<bool>,
}

impl fmt::Debug for PaneHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaneHandle")
            .field("pane_id", &self.pane_id)
            .field("shell_pid", &self.shell_pid)
            .field("closed", &self.cmd_tx.is_closed())
            .finish()
    }
}

pub(crate) struct PaneSpawnParams {
    pub(crate) pane_id: PaneId,
    pub(crate) request: SpawnPaneRequest,
    /// The requested directory, once found to exist. Looking it up may stall, so the caller does.
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) initial_title: Option<String>,
    pub(crate) pane_config: PaneConfig,
    pub(crate) pty_grace_period_ms: u64,
    pub(crate) idle_compress_after: Duration,
    pub(crate) dec2026_max_hold: Duration,
    pub(crate) max_subscribers: usize,
    pub(crate) pane_slot_permit: OwnedSemaphorePermit,
    pub(crate) store: StoreHandle,
    pub(crate) control_plane: Arc<ControlPlane>,
    pub(crate) redactor: Arc<Redactor>,
    pub(crate) exited_tx: mpsc::UnboundedSender<PaneId>,
}

impl PaneHandle {
    /// Dropped before it resolves, it leaves no pane behind: a process that still starts is closed.
    pub(crate) async fn spawn(
        params: PaneSpawnParams,
        starts: &PaneStarts,
    ) -> Result<Self, DaemonError> {
        validate_spawn_request(&params.request, params.initial_title.as_deref())?;

        let size = params.request.size;
        let grid_size = terminal_size_to_grid_px(size);

        let mut vt = GhosttyPane::with_config(grid_size, params.pane_config)?;
        vt.allow_clipboard_write();
        let initial_key_mode = vt.key_mode_state()?;
        let mouse = MouseReporter::new()?;

        let initial_title = params
            .initial_title
            .as_deref()
            .map(|t| redact_and_bound(&params.redactor, t));

        let pty_cfg = PtyConfig {
            program: params.request.shell,
            args: params.request.args,
            cwd: params.cwd,
            env: params.request.env,
            size: PtySize {
                cols: size.cols,
                rows: size.rows,
                pixel_width: size.pixel_width,
                pixel_height: size.pixel_height,
            },
            grace_period_ms: params.pty_grace_period_ms,
            ..PtyConfig::default()
        };

        // The pane reports where its process starts, also when that is not what was asked for.
        let (pty, start_dir) = starts
            .start(pty_cfg, params.pane_id, params.request.cwd.is_some())
            .await?;
        let pty = Arc::new(pty);
        let initial_cwd = start_dir
            .as_deref()
            .map(|c| redact_and_bound(&params.redactor, &c.to_string_lossy()));
        let shell_pid = pty.pid();
        let pty_writer = pty.writer();

        let now = now_unix_ms();
        params.store.upsert_pane(NewPane {
            id: RowId::Pane(params.pane_id.0),
            workspace_id: RowId::Fixed(DEFAULT_WORKSPACE_ID),
            status: StorePaneStatus::Working,
            exit_code: None,
            created_at_ms: now,
            updated_at_ms: now,
            closed_at_ms: None,
        });

        // Dedicated FIFO Lane-0 input writer with both count and byte-budget bounds so a stalled
        // child stdin can never exhaust memory or block control commands on the IPC connection.
        let (input, mut input_rx) = PaneInput::new();
        let input_writer = pty_writer.clone();
        let input_pane_id = params.pane_id;
        tokio::task::spawn_blocking(move || {
            while let Some(packet) = input_rx.blocking_recv() {
                if packet.bytes.is_empty() {
                    continue;
                }
                if let Err(err) = input_writer.write_all(&packet.bytes) {
                    tracing::debug!(
                        pane_id = %input_pane_id,
                        error = %err,
                        "PTY input writer exiting after write failure"
                    );
                    break;
                }
            }
        });

        // Dedicated blocking bridge pumping PTY output chunks into the actor's bounded channel.
        let (pty_out_tx, pty_out_rx) = mpsc::channel::<PtyBridgeEvent>(PTY_BRIDGE_CAPACITY);
        let bridge_pty = Arc::clone(&pty);
        let bridge_handle = tokio::task::spawn_blocking(move || {
            while let Some(chunk) = bridge_pty.read_chunk() {
                if !chunk.is_empty()
                    && pty_out_tx
                        .blocking_send(PtyBridgeEvent::Output(chunk))
                        .is_err()
                {
                    break;
                }
            }
            let _ = pty_out_tx.blocking_send(PtyBridgeEvent::Eof);
        });

        let (cmd_tx, cmd_rx) = mpsc::channel::<PaneCmd>(CMD_QUEUE_CAPACITY);
        let (closing_tx, closing_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(false);
        let scrolls = Arc::new(PendingScrolls::default());
        let pending_mouse = Arc::new(PendingMouse::default());
        let turn = Arc::new(StdMutex::new(ProgramTurn::default()));
        let actor = PaneActor {
            pane_id: params.pane_id,
            vt,
            pty,
            pty_writer,
            input: Some(input.clone()),
            cmd_rx,
            pty_out_rx: Some(pty_out_rx),
            bridge_handle: Some(bridge_handle),
            store: params.store,
            redactor: params.redactor,
            exited_tx: params.exited_tx,
            control_plane: params.control_plane,
            closing_tx,
            done_tx,
            subscribers: HashMap::new(),
            max_subscribers: params.max_subscribers.max(1),
            _pane_slot_permit: params.pane_slot_permit,
            size,
            title: initial_title,
            cwd: initial_cwd,
            status: PaneStatus::Working,
            turn: Arc::clone(&turn),
            last_exit_code: None,
            created_at_ms: now,
            frame_seq: 0,
            has_vt_dirty: false,
            force_full_next_render: false,
            last_key_mode: initial_key_mode,
            last_frame_meta: FrameMeta::empty(size.cols, size.rows),
            sync_hold_deadline: None,
            post_resize_hold_deadline: None,
            dec2026_max_hold: params.dec2026_max_hold,
            idle_compress_after: params.idle_compress_after,
            pty_grace_period_ms: params.pty_grace_period_ms,
            last_activity: Instant::now(),
            compressed_since_activity: false,
            scrolls: Arc::clone(&scrolls),
            pending_mouse: Arc::clone(&pending_mouse),
            mouse,
            bottom_after_alt: false,
            find: None,
            clipboard: ClipboardPace::default(),
        };

        tokio::spawn(actor.run());

        Ok(Self {
            pane_id: params.pane_id,
            shell_pid,
            cmd_tx,
            input,
            scrolls,
            pending_mouse,
            turn,
            closing_rx,
            done_rx,
        })
    }

    /// Whether the pane's process ended and nothing more will come of it.
    pub(crate) fn has_ended(&self) -> bool {
        *self.done_rx.borrow()
    }

    /// Returns the OS process identifier of the spawned shell child captured at spawn time.
    #[must_use]
    pub fn shell_pid(&self) -> Option<u32> {
        self.shell_pid
    }

    /// Registers `client_id` as a subscriber and enqueues the initial `PaneAttached` snapshot
    /// directly onto `outbound` before any subsequent `RenderDelta` can be emitted.
    pub(crate) async fn attach(
        &self,
        req_id: u64,
        client_id: ClientId,
        size: TerminalSize,
        outbound: ClientOutbound,
    ) -> Result<(), DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(PaneCmd::Attach {
                req_id,
                client_id,
                size,
                outbound,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?;
        reply_rx
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?
    }

    pub(crate) async fn detach(&self, client_id: ClientId) -> Result<(), DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(PaneCmd::Detach {
                client_id,
                reply: Some(reply_tx),
            })
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?;
        reply_rx
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))
    }

    pub(crate) fn detach_nonblocking(&self, client_id: ClientId) {
        let _ = self.cmd_tx.try_send(PaneCmd::Detach {
            client_id,
            reply: None,
        });
    }

    /// Enqueues raw input bytes onto the pane's byte-budgeted non-blocking input queue so a
    /// stalled child process can never block `ClosePane`/`DetachPane` on the caller's connection.
    pub(crate) fn send_input(&self, bytes: Vec<u8>) -> Result<(), DaemonError> {
        if self.cmd_tx.is_closed() {
            return Err(DaemonError::PaneNotFound(self.pane_id));
        }
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() > MAX_QUEUED_INPUT_BYTES {
            return Err(DaemonError::LimitExceeded(
                "input payload exceeds per-pane queued input byte limit",
            ));
        }
        match self.input.try_send(bytes, None) {
            Ok(()) => {
                self.scrolls.return_to_bottom();
                Ok(())
            }
            Err(InputRefused::Full) => Err(DaemonError::InputBackpressure(self.pane_id)),
            Err(InputRefused::Closed) => Err(DaemonError::PaneNotFound(self.pane_id)),
        }
    }

    pub(crate) async fn resize(&self, size: TerminalSize) -> Result<(), DaemonError> {
        validate_terminal_size(size)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(PaneCmd::Resize {
                size,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?;
        reply_rx
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?
    }

    /// Waits for room in the queue: no frame follows one that was never acknowledged, so a lost
    /// acknowledgement would freeze this client's screen until it attaches again.
    pub(crate) async fn frame_ack(&self, client_id: ClientId, seq: u64) {
        let mut closing = self.closing_rx.clone();
        // As in `mouse`: a closing actor takes nothing for seconds.
        tokio::select! {
            biased;
            _ = closing.wait_for(|closing| *closing) => {}
            _ = self.cmd_tx.send(PaneCmd::FrameAck { client_id, seq }) => {}
        }
    }

    /// Never waits: a scroll joins those `client_id` still has on the way.
    pub(crate) fn scroll(&self, client_id: ClientId, to: ScrollTo) -> Result<(), DaemonError> {
        if self.cmd_tx.is_closed() {
            return Err(DaemonError::PaneNotFound(self.pane_id));
        }
        self.scrolls.push(client_id, to);
        Ok(())
    }

    /// Forgets the history and the screen above the cursor.
    pub(crate) async fn clear(&self) -> Result<(), DaemonError> {
        self.cmd_tx
            .send(PaneCmd::Clear)
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))
    }

    /// The name of the program that reads what is typed, read now.
    pub(crate) async fn program_in_front(&self) -> Result<Option<String>, DaemonError> {
        let gone = || DaemonError::PaneNotFound(self.pane_id);
        let (reply, answer) = oneshot::channel();
        self.cmd_tx
            .send(PaneCmd::ForegroundGroup { reply })
            .await
            .map_err(|_| gone())?;
        let group = answer.await.map_err(|_| gone())?;
        let Some(first) = self.shell_pid else {
            return Ok(None);
        };
        // The list of processes is read off the server's thread.
        tokio::task::spawn_blocking(move || crate::front_program::read(first, group))
            .await
            .map_err(|_| gone())
    }

    /// The history and screen as text, and whether the oldest of it was left out.
    pub(crate) async fn text(&self) -> Result<(String, bool), DaemonError> {
        let gone = || DaemonError::PaneNotFound(self.pane_id);
        let (reply, answer) = oneshot::channel();
        self.cmd_tx
            .send(PaneCmd::ReadText { reply })
            .await
            .map_err(|_| gone())?;
        answer.await.map_err(|_| gone())?
    }

    /// Asks for a search of the history. The receiver fails once it will not be answered.
    pub(crate) async fn find(
        &self,
        client_id: ClientId,
        query: String,
        case_sensitive: bool,
        step: FindStep,
    ) -> Result<oneshot::Receiver<Result<FindOutcome, DaemonError>>, DaemonError> {
        let (reply, answer) = oneshot::channel();
        self.cmd_tx
            .send(PaneCmd::Find {
                client_id,
                query,
                case_sensitive,
                step,
                reply,
            })
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?;
        Ok(answer)
    }

    /// Takes what `client_id` did with the mouse. Motion and the wheel only join those still on the
    /// way; a button resolves once it has its place before the keys typed after it, or at once if
    /// the pane closes.
    pub(crate) async fn mouse(
        &self,
        client_id: ClientId,
        input: MouseInput,
    ) -> Result<(), DaemonError> {
        let gone = || DaemonError::PaneNotFound(self.pane_id);
        match input {
            MouseInput::Move { .. } | MouseInput::Wheel { .. } => {
                if self.cmd_tx.is_closed() {
                    return Err(gone());
                }
                self.pending_mouse.push(client_id, input);
                Ok(())
            }
            MouseInput::Press { .. } | MouseInput::Release { .. } => {
                let (reply, delivered) = oneshot::channel();
                let mut closing = self.closing_rx.clone();
                let handled = async {
                    self.cmd_tx
                        .send(PaneCmd::MouseButton {
                            client_id,
                            input,
                            reply,
                        })
                        .await
                        .map_err(|_| gone())?;
                    delivered.await.map_err(|_| gone())
                };
                // A program can take seconds to end, and the client's other panes wait behind this.
                tokio::select! {
                    biased;
                    _ = closing.wait_for(|closing| *closing) => Err(gone()),
                    handled = handled => handled,
                }
            }
        }
    }

    pub(crate) async fn set_title(&self, title: String) -> Result<(), DaemonError> {
        if title.len() > MAX_METADATA_STR_BYTES {
            return Err(DaemonError::LimitExceeded(
                "pane title exceeds maximum metadata length",
            ));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(PaneCmd::SetTitle {
                title,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?;
        reply_rx
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?
    }

    pub(crate) async fn summary(&self) -> Result<PaneSummary, DaemonError> {
        let gone = || DaemonError::PaneNotFound(self.pane_id);
        let (reply_tx, reply_rx) = oneshot::channel();
        let mut closing = self.closing_rx.clone();
        let answered = async {
            self.cmd_tx
                .send(PaneCmd::GetSummary { reply: reply_tx })
                .await
                .map_err(|_| gone())?;
            reply_rx.await.map_err(|_| gone())
        };
        // As in `mouse`: a closing actor answers nothing for seconds.
        tokio::select! {
            biased;
            _ = closing.wait_for(|closing| *closing) => Err(gone()),
            answered = answered => answered,
        }
    }

    /// What the program says of its turn, `None` from a pane that is gone or whose program has
    /// not said, and when the pane's wait for the person began, if it waits.
    pub(crate) fn turn_state(&self) -> (Option<AgentActivity>, Option<u64>) {
        let turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        (turn.activity(std::time::Instant::now()), turn.wait_since())
    }

    pub(crate) async fn close(&self, force: bool) -> Result<Option<i32>, DaemonError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(PaneCmd::Close {
                force,
                reply: reply_tx,
            })
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?;
        reply_rx
            .await
            .map_err(|_| DaemonError::PaneNotFound(self.pane_id))?
    }

    pub(crate) async fn wait_exited(&self) {
        let mut rx = self.done_rx.clone();
        let _ = rx.wait_for(|&done| done).await;
    }

    /// Requests pane teardown and awaits full `PaneActor` completion (including `close_and_reap`
    /// and SQLite status enqueue) even if another caller already initiated close.
    pub(crate) async fn close_and_wait(&self, force: bool) {
        tokio::select! {
            biased;
            () = self.wait_exited() => return,
            _ = self.close(force) => {}
        }
        self.wait_exited().await;
    }
}

#[derive(Debug, Clone)]
struct FrameMeta {
    cols: u16,
    rows: u16,
    synchronized_output: bool,
    active_screen_alt: bool,
    cursor: CursorSnapshot,
    colors: RenderColors,
    scroll: Option<ScrollPosition>,
    exit_codes: Vec<PromptExitCode>,
}

impl FrameMeta {
    fn empty(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            synchronized_output: false,
            active_screen_alt: false,
            cursor: CursorSnapshot::default(),
            colors: RenderColors::default(),
            scroll: None,
            exit_codes: Vec::new(),
        }
    }

    fn update_from(&mut self, delta: &RenderFrameDelta) {
        self.cols = delta.cols;
        self.rows = delta.rows;
        self.synchronized_output = delta.synchronized_output;
        self.active_screen_alt = delta.active_screen_alt;
        self.cursor = delta.cursor;
        self.colors = delta.colors;
        self.scroll = delta.scroll;
        self.exit_codes.clone_from(&delta.exit_codes);
    }
}

/// Bounded coalescing state for pending Kitty graphics payloads.
///
/// Prunes unreferenced images, enforces [`MAX_KITTY_PLACEMENTS`] on placements and strictly caps
/// retained RGBA bytes at [`MAX_PENDING_KITTY_BYTES`] (12 MiB) so queued frames cannot OOM the
/// daemon. A frame takes only what its rows leave room for; the rest stays owed to the client.
#[derive(Debug, Default)]
struct PendingKittyState {
    storage_generation: u64,
    placements_generation: u64,
    placements: Vec<KittyPlacement>,
    /// Placed images the client has not got, the longest owed first.
    owed: Vec<OwedImage>,
}

#[derive(Debug)]
struct OwedImage {
    image_id: u32,
    /// Size of its pixels.
    bytes: usize,
    /// `None` where it is not held: it is read again from the terminal once there is room.
    image: Option<KittyImageData>,
}

impl PendingKittyState {
    fn merge(&mut self, incoming: &KittyDelta) {
        self.storage_generation = incoming.storage_generation;
        self.placements_generation = incoming.placements_generation;
        let capped_len = incoming.placements.len().min(MAX_KITTY_PLACEMENTS);
        self.placements = incoming.placements[..capped_len].to_vec();

        let referenced_ids: HashSet<u32> = self.placements.iter().map(|p| p.image_id).collect();
        self.owed
            .retain(|owed| referenced_ids.contains(&owed.image_id));

        for img in &incoming.images {
            if !referenced_ids.contains(&img.image_id) {
                continue;
            }
            let bytes = img.rgba_pixels.len();
            let next = OwedImage {
                image_id: img.image_id,
                bytes,
                image: (bytes <= MAX_PENDING_KITTY_BYTES).then(|| img.clone()),
            };
            // One that changes while owed keeps its turn.
            match self.owed.iter_mut().find(|o| o.image_id == img.image_id) {
                Some(owed) => *owed = next,
                None => self.owed.push(next),
            }
        }

        let mut space = MAX_PENDING_KITTY_BYTES;
        for owed in &mut self.owed {
            let held = owed.image.as_ref().map_or(0, |img| img.rgba_pixels.len());
            match space.checked_sub(held) {
                Some(left) => space = left,
                None => owed.image = None,
            }
        }
    }

    /// The images of a frame with `room` bytes left beside its rows: every placement whose image
    /// the client has or gets now. `None` where not even the placements fit, so that the client
    /// keeps what it shows.
    fn next_delta(&mut self, room: usize, vt: &GhosttyPane) -> Option<KittyDelta> {
        let placements_bytes: usize = self.placements.iter().map(wire_size).sum();
        let mut room = room.checked_sub(placements_bytes)?;
        let mut space = MAX_PENDING_KITTY_BYTES;
        let mut images = Vec::new();
        let mut unsent = HashSet::new();
        let mut gone = HashSet::new();
        // Oldest first, so that one that changes all the time cannot starve the others.
        self.owed.retain_mut(|owed| {
            let limit = space.min(room.saturating_sub(IMAGE_WIRE_BYTES));
            let held = owed.image.take();
            // The recorded size spares reading an image that cannot go.
            if owed.bytes <= limit {
                let Some(img) = held.or_else(|| vt.kitty_image(owed.image_id).ok().flatten())
                else {
                    gone.insert(owed.image_id);
                    return false;
                };
                owed.bytes = img.rgba_pixels.len();
                if owed.bytes <= limit {
                    space -= owed.bytes;
                    room -= owed.bytes + IMAGE_WIRE_BYTES;
                    images.push(img.clone());
                    owed.image = Some(img);
                    return true;
                }
            }
            unsent.insert(owed.image_id);
            true
        });
        self.placements.retain(|p| !gone.contains(&p.image_id));
        let placements = self
            .placements
            .iter()
            .filter(|p| !unsent.contains(&p.image_id))
            .cloned()
            .collect();
        Some(KittyDelta {
            storage_generation: self.storage_generation,
            placements_generation: self.placements_generation,
            changed: true,
            images,
            placements,
        })
    }

    /// Forgets the images `frame` took to the client.
    fn sent(&mut self, frame: &KittyDelta) {
        let sent: HashSet<u32> = frame.images.iter().map(|img| img.image_id).collect();
        self.owed.retain(|owed| !sent.contains(&owed.image_id));
    }

    /// Whether a later frame can take an image still owed.
    fn has_sendable(&self) -> bool {
        self.owed
            .iter()
            .any(|owed| owed.bytes <= MAX_PENDING_KITTY_BYTES)
    }
}

/// Bytes `value` takes on the wire.
fn wire_size<T: serde::Serialize>(value: &T) -> usize {
    postcard::experimental::serialized_size(value).unwrap_or(MAX_FRAME_BYTES)
}

/// What the images of `frame`, which has none yet, may take of the IPC frame.
fn kitty_room(frame: &RenderFrameDelta) -> usize {
    let marks = frame
        .dirty_rows
        .iter()
        .flat_map(|row| &row.runs)
        .filter(|run| run.cells != RunCells::Narrow)
        .count();
    MAX_FRAME_BYTES
        .saturating_sub(FRAME_RESERVE_BYTES)
        .saturating_sub(wire_size(frame))
        .saturating_sub(marks.saturating_mul(MARK_WIRE_BYTES))
}

struct SubscriberState {
    outbound: ClientOutbound,
    in_flight_seq: Option<u64>,
    dirty: bool,
    pending_full: bool,
    pending_rows: BTreeMap<i32, DirtyRow>,
    pending_kitty: Option<PendingKittyState>,
    /// The last frame was refused: the next one goes without images.
    text_only: bool,
    last_acked_seq: u64,
    /// The selected match this client was last told of: only who searches has one.
    sent_find: Option<FindMatch>,
}

impl SubscriberState {
    fn new(outbound: ClientOutbound, initial_seq: u64) -> Self {
        Self {
            outbound,
            in_flight_seq: None,
            dirty: false,
            pending_full: false,
            pending_rows: BTreeMap::new(),
            pending_kitty: None,
            text_only: false,
            last_acked_seq: initial_seq,
            sent_find: None,
        }
    }

    fn clear_rows(&mut self) {
        self.dirty = false;
        self.pending_full = false;
        self.pending_rows.clear();
    }

    /// Records the `mark` a frame that went carried, clears what it took with it, and keeps what
    /// is still owed of the images.
    ///
    /// shortcut: after a frame without images that replaced a refused one, they wait for the next
    /// change of the screen; sending them at once could be refused again, without end.
    fn frame_sent(&mut self, kitty: &KittyDelta, mark: Option<FindMatch>) {
        self.sent_find = mark;
        self.clear_rows();
        let text_only = std::mem::take(&mut self.text_only);
        let Some(pending) = &mut self.pending_kitty else {
            return;
        };
        pending.sent(kitty);
        if kitty.changed && pending.owed.is_empty() {
            self.pending_kitty = None;
        } else {
            // A frame with no room even for the placements leaves them to the next one.
            self.dirty = !text_only && (!kitty.changed || pending.has_sendable());
        }
    }

    /// Drops the rows of a frame that could not be sent; its images stay owed. `true` where a
    /// whole frame without images is to take its place, which `retry` allows. With no retry the
    /// `mark` is given up too, so that it alone asks for no further frame.
    fn frame_refused(&mut self, retry: bool, mark: Option<FindMatch>) -> bool {
        if !retry {
            self.sent_find = mark;
        }
        self.clear_rows();
        self.text_only = retry;
        retry
    }

    fn merge_delta(&mut self, delta: &RenderFrameDelta) {
        self.dirty = true;
        if delta.dirty == RenderDirtyKind::Full {
            self.pending_full = true;
            // Discard stale rows from previous grid dimensions before inserting the new full set.
            self.pending_rows.clear();
        }
        for row in &delta.dirty_rows {
            self.pending_rows.insert(row.viewport_y, row.clone());
        }
        if delta.kitty.changed {
            self.pending_kitty
                .get_or_insert_with(PendingKittyState::default)
                .merge(&delta.kitty);
        }
    }
}

struct PaneActor {
    pane_id: PaneId,
    vt: GhosttyPane,
    pty: Arc<PtySession>,
    pty_writer: PtyWriter,
    input: Option<PaneInput>,
    cmd_rx: mpsc::Receiver<PaneCmd>,
    pty_out_rx: Option<mpsc::Receiver<PtyBridgeEvent>>,
    bridge_handle: Option<tokio::task::JoinHandle<()>>,
    store: StoreHandle,
    redactor: Arc<Redactor>,
    exited_tx: mpsc::UnboundedSender<PaneId>,
    control_plane: Arc<ControlPlane>,
    closing_tx: watch::Sender<bool>,
    done_tx: watch::Sender<bool>,
    subscribers: HashMap<ClientId, SubscriberState>,
    max_subscribers: usize,
    _pane_slot_permit: OwnedSemaphorePermit,
    size: TerminalSize,
    title: Option<String>,
    cwd: Option<String>,
    status: PaneStatus,
    /// Shared with the [`PaneHandle`].
    turn: Arc<StdMutex<ProgramTurn>>,
    last_exit_code: Option<i32>,
    created_at_ms: i64,
    frame_seq: u64,
    has_vt_dirty: bool,
    force_full_next_render: bool,
    last_key_mode: KeyModeState,
    last_frame_meta: FrameMeta,
    sync_hold_deadline: Option<Instant>,
    post_resize_hold_deadline: Option<Instant>,
    dec2026_max_hold: Duration,
    idle_compress_after: Duration,
    pty_grace_period_ms: u64,
    last_activity: Instant,
    compressed_since_activity: bool,
    /// Shared with the [`PaneHandle`].
    scrolls: Arc<PendingScrolls>,
    /// Shared with the [`PaneHandle`].
    pending_mouse: Arc<PendingMouse>,
    mouse: MouseReporter,
    /// The primary screen must return to the bottom once the alternate one closes.
    bottom_after_alt: bool,
    /// The one search of the pane: its client, and the request still to answer. The engine holds
    /// that client's search and its mark, and no copy is kept: [`Self::end_find`] drops both.
    find: Option<FindJob>,
    clipboard: ClipboardPace,
}

/// Between two clipboard writes of one pane.
const CLIPBOARD_WRITE_INTERVAL: Duration = Duration::from_millis(250);

/// The program's clipboard writes: only the latest waits, and they leave a few a second.
#[derive(Default)]
struct ClipboardPace {
    /// With the time it may leave, set once: output that never pauses must not push it back.
    waiting: Option<(Instant, ClipboardText)>,
    sent_at: Option<Instant>,
}

impl ClipboardPace {
    fn push(&mut self, text: ClipboardText) {
        let due = self.waiting.as_ref().map_or_else(
            || {
                self.sent_at
                    .map_or_else(Instant::now, |at| at + CLIPBOARD_WRITE_INTERVAL)
            },
            |(due, _)| *due,
        );
        self.waiting = Some((due, text));
    }

    fn due(&self) -> Option<Instant> {
        self.waiting.as_ref().map(|(due, _)| *due)
    }
}

struct FindJob {
    client_id: ClientId,
    waiting: Option<(FindStep, FindReply)>,
}

/// An actor can be dropped without being closed: its runtime is shut down, or it panicked. The
/// output bridge shares the PTY and blocks on it, and dropping a runtime waits for that thread, so
/// the PTY is closed here. After a normal close this does nothing.
impl Drop for PaneActor {
    fn drop(&mut self) {
        let grace = Duration::from_millis(FORCE_CLOSE_GRACE_MS);
        if let Err(err) = self.pty.close_with_grace(grace) {
            tracing::warn!(pane_id = %self.pane_id, error = %err, "failed to close a dropped pane");
        }
    }
}

/// The program is about to get what may answer the agent's own prompt, as a typed key can, so the
/// approvals that wait now no longer stand. One that it causes comes after this.
fn supersede_approvals(control_plane: &Arc<ControlPlane>, pane_id: PaneId) {
    control_plane.supersede_answered_in_pane_now(pane_id);
}

impl PaneActor {
    async fn run(mut self) {
        let mut pending_cmd: Option<PaneCmd> = None;
        // After a pointer, output and timers go first, so that a flood of them holds neither.
        let mut pointer_last = false;
        let scrolls = Arc::clone(&self.scrolls);
        let mouse = Arc::clone(&self.pending_mouse);
        loop {
            if let Some(cmd) = pending_cmd.take() {
                match cmd {
                    PaneCmd::Close { force, reply } => {
                        let res = self.close_and_reap(force).await;
                        let _ = reply.send(res);
                        break;
                    }
                    other => {
                        pending_cmd = self.handle_command(other);
                        continue;
                    }
                }
            }

            let dec2026_deadline = self.sync_hold_deadline;
            let post_resize_deadline = self.post_resize_hold_deadline;
            let idle_deadline = if !self.compressed_since_activity {
                Some(self.last_activity + self.idle_compress_after)
            } else {
                None
            };

            let pointer_first = !std::mem::take(&mut pointer_last);
            let finding = self.find.as_ref().is_some_and(|job| job.waiting.is_some());

            let clipboard_deadline = self.clipboard.due();

            tokio::select! {
                biased;

                maybe_cmd = self.cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(PaneCmd::Close { force, reply }) => {
                            let res = self.close_and_reap(force).await;
                            let _ = reply.send(res);
                            break;
                        }
                        Some(cmd) => {
                            pending_cmd = self.handle_command(cmd);
                        }
                        None => {
                            let _ = self.close_and_reap(false).await;
                            break;
                        }
                    }
                }

                // Before the output, which must not hold it back.
                () = sleep_until_optional(clipboard_deadline), if clipboard_deadline.is_some() => {
                    self.send_clipboard_write();
                }

                work = pointer_work(&scrolls, &mouse), if pointer_first => {
                    self.handle_pointer(work);
                    pointer_last = true;
                }

                maybe_pty = recv_pty_event(&mut self.pty_out_rx) => {
                    match maybe_pty {
                        Some(PtyBridgeEvent::Output(first_chunk)) => {
                            let hit_eof = self.consume_pty_batch(first_chunk);
                            if hit_eof {
                                self.handle_natural_eof().await;
                                break;
                            }
                            // Output that does not stop must not hold the search.
                            self.find_slice();
                        }
                        Some(PtyBridgeEvent::Eof) | None => {
                            self.handle_natural_eof().await;
                            break;
                        }
                    }
                }

                () = sleep_until_optional(dec2026_deadline), if dec2026_deadline.is_some() => {
                    // DEC 2026 safety cap expired: flush coalesced delta anyway so a misbehaving
                    // application cannot freeze rendering indefinitely.
                    self.sync_hold_deadline = None;
                    self.flush_render_deltas();
                }

                () = sleep_until_optional(post_resize_deadline), if post_resize_deadline.is_some() => {
                    // Post-resize anti-flash hold expired: flush the resized Full frame even if
                    // the foreground process does not redraw on SIGWINCH.
                    self.post_resize_hold_deadline = None;
                    if self.sync_hold_deadline.is_none() {
                        self.flush_render_deltas();
                    }
                }

                () = sleep_until_optional(idle_deadline), if idle_deadline.is_some() => {
                    self.compress_scrollback();
                    self.compressed_since_activity = true;
                }

                work = pointer_work(&scrolls, &mouse), if !pointer_first => {
                    self.handle_pointer(work);
                    pointer_last = true;
                }

                // Last, and one slice at a time: everything else goes first.
                () = tokio::task::yield_now(), if finding => self.find_slice(),
            }
        }

        // In this order: who registers the pane and sees it not done is told of the exit later.
        let _ = self.done_tx.send(true);
        let _ = self.exited_tx.send(self.pane_id);
    }

    fn consume_pty_batch(&mut self, first_chunk: Vec<u8>) -> bool {
        let mut combined = first_chunk;
        let mut hit_eof = false;

        if let Some(rx) = &mut self.pty_out_rx {
            while combined.len() < MAX_PTY_BATCH_BYTES {
                match rx.try_recv() {
                    Ok(PtyBridgeEvent::Output(next)) => combined.extend_from_slice(&next),
                    Ok(PtyBridgeEvent::Eof) => {
                        hit_eof = true;
                        break;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        hit_eof = true;
                        break;
                    }
                }
            }
        }

        self.last_activity = Instant::now();
        self.compressed_since_activity = false;

        match self.vt.feed(&combined) {
            Ok(report) => {
                self.has_vt_dirty = true;
                self.settle_bottom_after_alt();
                self.handle_vt_effects(&report.effects);

                if let Ok(key_mode) = self.vt.key_mode_state()
                    && key_mode != self.last_key_mode
                {
                    self.last_key_mode = key_mode;
                    if !self.subscribers.is_empty()
                        && let Ok(encoded_key_mode) = encode_key_mode(&key_mode)
                    {
                        self.broadcast_control_or_event(DaemonMessage::KeyModeChanged {
                            pane_id: self.pane_id,
                            encoded_key_mode,
                        });
                    }
                }

                // PTY output arrived (including any shell SIGWINCH redraw): release any
                // post-resize hold immediately so the redraw coalesces into the pending Full frame.
                self.post_resize_hold_deadline = None;

                if !self.subscribers.is_empty() {
                    if report.synchronized_output {
                        let deadline = *self
                            .sync_hold_deadline
                            .get_or_insert_with(|| Instant::now() + self.dec2026_max_hold);
                        if Instant::now() >= deadline {
                            self.sync_hold_deadline = None;
                            self.flush_render_deltas();
                        }
                    } else {
                        self.sync_hold_deadline = None;
                        self.flush_render_deltas();
                    }
                } else {
                    // Detached pane: zero IPC, zero render-state extraction.
                    self.sync_hold_deadline = None;
                }
            }
            Err(err) => {
                tracing::warn!(pane_id = %self.pane_id, error = %err, "VT feed error");
            }
        }

        hit_eof
    }

    fn handle_vt_effects(&mut self, effects: &[VtEffect]) {
        if effects.is_empty() {
            return;
        }

        let now_ms = now_unix_u64();
        // Asked once and with no lock held: `agent_states` waits for this one.
        let foreground_group = self.pty.foreground_group();
        self.turn
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .observe(effects, std::time::Instant::now(), now_ms, foreground_group);
        let before = (
            self.title.clone(),
            self.cwd.clone(),
            self.status,
            self.last_exit_code,
        );
        let mut state = PaneEffectState {
            title: &mut self.title,
            cwd: &mut self.cwd,
            status: &mut self.status,
            last_exit_code: &mut self.last_exit_code,
        };
        let mut outcome = process_vt_effects_to_store(
            self.pane_id,
            effects,
            &self.redactor,
            &self.store,
            &mut state,
        );
        let waits = {
            let mut turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
            turn.pane_status(
                self.status == PaneStatus::NeedsYou,
                now_ms,
                foreground_group,
            );
            turn.wait_since().is_some()
        };
        // A report sets the status by itself alone, while another in the pane may still wait. A
        // shell mark that came later still stands.
        let reported_last = effects.iter().rev().find_map(|effect| match effect {
            VtEffect::ProgramStatus { .. } => Some(true),
            VtEffect::SemanticPrompt { .. } => Some(false),
            _ => None,
        });
        if waits
            && reported_last == Some(true)
            && !matches!(
                self.status,
                PaneStatus::NeedsYou | PaneStatus::Exited { .. }
            )
        {
            self.status = PaneStatus::NeedsYou;
        }
        // Against the pane as it was: a status that left and came back is no change.
        outcome.metadata_changed = before.0 != self.title
            || before.1 != self.cwd
            || before.2 != self.status
            || before.3 != self.last_exit_code;

        for reply_bytes in outcome.write_pty_replies {
            if let Some(input) = &self.input
                && !reply_bytes.is_empty()
            {
                let _ = input.try_send(reply_bytes, None);
            }
        }

        if let Some(text) = outcome.clipboard_write.take() {
            self.clipboard.push(text);
        }

        for notice in outcome.hook_notices {
            self.broadcast_control_or_event(DaemonMessage::HookEventNotice(notice));
        }

        if outcome.metadata_changed {
            self.persist_pane_metadata();
            self.broadcast_control_or_event(DaemonMessage::PaneStatusUpdate(self.status_update()));
        }
    }

    fn handle_command(&mut self, cmd: PaneCmd) -> Option<PaneCmd> {
        match cmd {
            PaneCmd::Find {
                client_id,
                query,
                case_sensitive,
                step,
                reply,
            } => {
                self.handle_find(client_id, &query, case_sensitive, step, reply);
                None
            }
            PaneCmd::Attach {
                req_id,
                client_id,
                size,
                outbound,
                reply,
            } => {
                let res = self.handle_attach(req_id, client_id, size, outbound);
                let _ = reply.send(res);
                None
            }
            PaneCmd::Detach { client_id, reply } => {
                self.remove_subscriber(client_id);
                if self.subscribers.is_empty() {
                    self.sync_hold_deadline = None;
                    self.post_resize_hold_deadline = None;
                    self.compress_scrollback();
                    self.compressed_since_activity = true;
                }
                if let Some(tx) = reply {
                    let _ = tx.send(());
                }
                None
            }
            PaneCmd::Clear => {
                self.handle_clear();
                None
            }
            PaneCmd::ForegroundGroup { reply } => {
                let _ = reply.send(self.pty.foreground_group());
                None
            }
            PaneCmd::ReadText { reply } => {
                let text = self.vt.all_text(MAX_PANE_TEXT_BYTES);
                let _ = reply.send(text.map_err(DaemonError::from));
                None
            }
            PaneCmd::Resize { size, reply } => {
                let batch = coalesce_queued_resizes(&mut self.cmd_rx, size, reply);
                let res = self.handle_resize(batch.latest_size);
                reply_coalesced_resizes(batch.superseded_replies, batch.latest_reply, res);
                batch.deferred_cmd
            }
            PaneCmd::FrameAck { client_id, seq } => {
                let mark = self.find_mark_of(client_id);
                let should_flush = if let Some(sub) = self.subscribers.get_mut(&client_id) {
                    if let Some(in_flight) = sub.in_flight_seq {
                        if seq == in_flight {
                            sub.last_acked_seq = sub.last_acked_seq.max(seq);
                            sub.in_flight_seq = None;
                            self.sync_hold_deadline.is_none()
                                && self.post_resize_hold_deadline.is_none()
                                && (sub.dirty
                                    || sub.sent_find != mark
                                    || self.has_vt_dirty
                                    || self.force_full_next_render)
                        } else {
                            // Ignore stale, duplicate, or out-of-order FrameAck.
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if should_flush {
                    self.flush_render_deltas();
                }
                None
            }
            PaneCmd::MouseButton {
                client_id,
                input,
                reply,
            } => {
                self.handle_mouse_button(client_id, input);
                let _ = reply.send(());
                None
            }
            PaneCmd::SetTitle { title, reply } => {
                let redacted = redact_and_bound(&self.redactor, &title);
                self.title = Some(redacted);
                self.persist_pane_metadata();
                self.broadcast_control_or_event(DaemonMessage::PaneStatusUpdate(
                    self.status_update(),
                ));
                let _ = reply.send(Ok(()));
                None
            }
            PaneCmd::GetSummary { reply } => {
                let _ = reply.send(self.summary());
                None
            }
            PaneCmd::Close { .. } => None,
        }
    }

    fn handle_attach(
        &mut self,
        req_id: u64,
        client_id: ClientId,
        requested_size: TerminalSize,
        outbound: ClientOutbound,
    ) -> Result<(), DaemonError> {
        if !self.subscribers.contains_key(&client_id)
            && self.subscribers.len() >= self.max_subscribers
        {
            return Err(DaemonError::LimitExceeded(
                "maximum subscribers per pane reached",
            ));
        }

        let has_requested_size = requested_size.cols != 0 || requested_size.rows != 0;
        if has_requested_size {
            validate_terminal_size(requested_size)?;
        }

        self.last_activity = Instant::now();
        self.compressed_since_activity = false;

        let mut resized_existing = false;
        if has_requested_size
            && (requested_size.cols != self.size.cols || requested_size.rows != self.size.rows)
        {
            let _ = self.apply_resize(requested_size)?;
            resized_existing = !self.subscribers.is_empty();
        }

        // Preserve any un-extracted dirty rows for already-attached subscribers before
        // `render_full_delta` resets `render_state` dirty flags.
        let mut extracted_existing = false;
        if !self.subscribers.is_empty() && (self.has_vt_dirty || self.force_full_next_render) {
            self.extract_dirty_into_subscribers();
            extracted_existing = true;
        }

        let searches = self
            .find
            .as_ref()
            .is_some_and(|job| job.client_id == client_id);
        let attach_res = (|| {
            let mut full_frame = self.vt.render_full_delta()?;
            // Before the images are given their room, which the mark takes part of.
            full_frame.find = full_frame.find.filter(|_| searches);
            let mut pending = PendingKittyState::default();
            pending.merge(&std::mem::take(&mut full_frame.kitty));
            full_frame.kitty = pending
                .next_delta(kitty_room(&full_frame), &self.vt)
                .unwrap_or_default();
            let mut next_meta = self.last_frame_meta.clone();
            next_meta.update_from(&full_frame);

            let key_mode = self.vt.key_mode_state()?;
            let seq = self.frame_seq.saturating_add(1);
            let payload = PaneSnapshotPayload {
                frame: full_frame,
                key_mode,
                summary: self.summary(),
            };
            let encoded = encode_pane_snapshot(&payload)?;

            // Enqueue `PaneAttached` directly onto the subscriber's FIFO render channel BEFORE
            // registering the subscriber so no subsequent `RenderDelta(seq + 1)` can ever overtake
            // the initial `PaneAttached(seq)` snapshot.
            let attached_msg = DaemonMessage::PaneAttached {
                pane_id: self.pane_id,
                snapshot: encoded,
                seq,
            };
            match outbound.try_send_message(req_id, attached_msg)? {
                OutboundStatus::Sent => Ok((seq, next_meta, key_mode, pending, payload.frame)),
                OutboundStatus::Full => Err(DaemonError::ClientBackpressure),
                OutboundStatus::Closed => Err(DaemonError::Disconnected),
            }
        })();

        let (seq, next_meta, key_mode, pending, sent_frame) = match attach_res {
            Ok(ok) => ok,
            Err(err) => {
                // If this failed attach already resized or extracted dirty rows for existing
                // subscribers and neither hold timer is active to flush them later, flush them now
                // so existing clients are never stranded.
                if (resized_existing || extracted_existing)
                    && self.post_resize_hold_deadline.is_none()
                    && self.sync_hold_deadline.is_none()
                {
                    self.flush_render_deltas();
                }
                return Err(err);
            }
        };

        self.has_vt_dirty = false;
        self.force_full_next_render = false;
        self.last_frame_meta = next_meta;
        self.last_key_mode = key_mode;
        self.frame_seq = seq;

        let had_post_resize_hold = self.post_resize_hold_deadline.take().is_some();
        let mut subscriber = SubscriberState::new(outbound, seq);
        subscriber.pending_kitty = Some(pending);
        subscriber.frame_sent(&sent_frame.kitty, sent_frame.find);
        let owes_images = subscriber.dirty;
        self.subscribers.insert(client_id, subscriber);

        if (resized_existing || had_post_resize_hold || extracted_existing || owes_images)
            && self.sync_hold_deadline.is_none()
        {
            self.flush_render_deltas();
        }

        Ok(())
    }

    fn handle_pointer(&mut self, work: PointerWork) {
        match work {
            PointerWork::Scrolls => self.handle_scrolls(),
            PointerWork::Mouse => self.handle_gestures(),
        }
    }

    /// Writes the motion and the wheel that wait, all in the one packet allowed on its way.
    fn handle_gestures(&mut self) {
        let Some(input) = &self.input else {
            return;
        };
        let target = MouseTarget {
            pane: &self.vt,
            size: terminal_size_to_grid_px(self.size),
            input,
            answering: &|| supersede_approvals(&self.control_plane, self.pane_id),
        };
        let mut bytes = Vec::new();
        for (client_id, gesture) in self.pending_mouse.take() {
            if self.subscribers.contains_key(&client_id) {
                bytes.extend(self.mouse.gesture(&target, client_id, gesture));
            }
        }
        if !bytes.is_empty() {
            let turn = self.pending_mouse.begin_turn();
            target.send_gesture(bytes, Some(turn));
        }
    }

    fn handle_mouse_button(&mut self, client_id: ClientId, input: MouseInput) {
        let waiting = self.pending_mouse.take_from(client_id);
        let Some(input_queue) = &self.input else {
            return;
        };
        if !self.subscribers.contains_key(&client_id) {
            return;
        }
        let target = MouseTarget {
            pane: &self.vt,
            size: terminal_size_to_grid_px(self.size),
            input: input_queue,
            answering: &|| supersede_approvals(&self.control_plane, self.pane_id),
        };
        let before = self.mouse.gesture(&target, client_id, waiting);
        target.send_gesture(before, None);
        match input {
            MouseInput::Press { button, at, mods } => {
                self.mouse.press(&target, client_id, button, at, mods);
            }
            MouseInput::Release { button, at, mods } => {
                self.mouse.release(&target, client_id, button, at, mods);
            }
            MouseInput::Move { .. } | MouseInput::Wheel { .. } => {}
        }
    }

    /// A client that leaves lets go of the buttons it held.
    fn remove_subscriber(&mut self, client_id: ClientId) {
        if self
            .find
            .as_ref()
            .is_some_and(|job| job.client_id == client_id)
        {
            self.end_find();
        }
        self.subscribers.remove(&client_id);
        self.pending_mouse.take_from(client_id);
        if let Some(input) = &self.input {
            let target = MouseTarget {
                pane: &self.vt,
                size: terminal_size_to_grid_px(self.size),
                input,
                answering: &|| supersede_approvals(&self.control_plane, self.pane_id),
            };
            self.mouse.release_all(&target, client_id);
        }
    }

    /// Moves the viewport and renders only if some client can take a frame now. Otherwise the
    /// next `FrameAck` renders wherever the viewport is by then, so a fast wheel queues nothing.
    fn handle_scrolls(&mut self) {
        let work = self.scrolls.take();
        if self.vt.alt_screen_active().unwrap_or(false) {
            // This screen has no history, and the primary one's place is out of reach.
            self.bottom_after_alt |= work.to_bottom;
            self.scrolls.set_scrolled(!work.to_bottom);
            return;
        }
        let before = self.vt.scroll_position();
        if work.to_bottom {
            self.scroll_vt(ScrollTo::Bottom);
        }
        for request in work.requests.into_values() {
            if let Some(from) = request.from {
                self.scroll_vt(from);
            }
            if request.rows() != 0 {
                self.scroll_vt(ScrollTo::Rows(request.rows()));
            }
        }
        self.viewport_may_have_moved(before.ok());
    }

    fn viewport_may_have_moved(&mut self, before: Option<ScrollPosition>) {
        let now = self.vt.scroll_position();
        self.scrolls.set_scrolled(
            now.as_ref()
                .map_or(true, |position| position.offset_from_bottom > 0),
        );
        if before.is_some_and(|before| now.is_ok_and(|now| now == before)) {
            return;
        }
        self.has_vt_dirty = true;
        self.last_activity = Instant::now();
        self.compressed_since_activity = false;
        self.flush_if_ready();
    }

    /// Renders now unless output is held back or no client can take a frame.
    fn flush_if_ready(&mut self) {
        if self.sync_hold_deadline.is_none()
            && self.post_resize_hold_deadline.is_none()
            && self
                .subscribers
                .values()
                .any(|sub| sub.in_flight_seq.is_none())
        {
            self.flush_render_deltas();
        }
    }

    fn handle_clear(&mut self) {
        match self.vt.clear_screen_and_history() {
            Ok(true) => {
                self.end_find();
                self.viewport_may_have_moved(None);
            }
            Ok(false) => {}
            Err(err) => tracing::warn!(pane_id = %self.pane_id, error = %err, "VT clear error"),
        }
    }

    /// Takes the place of the search before, whose request is answered as stopped.
    fn handle_find(
        &mut self,
        client_id: ClientId,
        query: &str,
        case_sensitive: bool,
        step: FindStep,
        reply: FindReply,
    ) {
        // Only who opened the search closes it.
        let others = |job: &FindJob| job.client_id != client_id;
        if query.is_empty() && self.find.as_ref().is_some_and(others) {
            return;
        }
        // Nothing of another window's search, its query or selection, goes on in the new one.
        if self.find.as_ref().is_some_and(others) {
            self.end_find();
        }
        self.find = self.vt.find_start(query, case_sensitive).then(|| FindJob {
            client_id,
            waiting: Some((step, reply)),
        });
        // A window that searched until now loses the mark without waiting for the answer.
        self.flush_if_ready();
    }

    fn end_find(&mut self) {
        self.find = None;
        self.vt.find_close();
    }

    /// The selected match and the one client that is to see it, read from the engine each time.
    fn find_mark(&self) -> Option<(ClientId, FindMatch)> {
        let job = self.find.as_ref()?;
        match self.vt.find_mark() {
            Ok(mark) => Some((job.client_id, mark?)),
            Err(err) => {
                tracing::warn!(pane_id = %self.pane_id, error = %err, "VT search mark error");
                None
            }
        }
    }

    fn find_mark_of(&self, client_id: ClientId) -> Option<FindMatch> {
        self.find_mark()
            .filter(|(searcher, _)| *searcher == client_id)
            .map(|(_, mark)| mark)
    }

    fn find_slice(&mut self) {
        let Some(job) = &mut self.find else {
            return;
        };
        if job.waiting.is_none() {
            return;
        }
        let ready = self.vt.find_step();
        // The history read may have been unpacked, and is packed again once the pane is idle.
        self.last_activity = Instant::now();
        self.compressed_since_activity = false;
        if matches!(ready, Ok(false)) {
            return;
        }
        let Some((step, reply)) = job.waiting.take() else {
            return;
        };
        let searcher = job.client_id;
        let before = self.vt.scroll_position().ok();
        match ready.and_then(|_| self.vt.find_select(step)) {
            Ok(outcome) => {
                let _ = reply.send(Ok(outcome));
                // The other screen has no history, and the primary one's place is kept.
                if !self.vt.alt_screen_active().unwrap_or(true) {
                    self.viewport_may_have_moved(before);
                }
                // The selected match may be another one on the same view, and an answered search
                // always reaches its client, whatever it was told before.
                if let Some(sub) = self.subscribers.get_mut(&searcher) {
                    sub.dirty = true;
                }
                self.has_vt_dirty = true;
                self.flush_if_ready();
            }
            Err(err) => {
                tracing::warn!(pane_id = %self.pane_id, error = %err, "VT search error");
                let _ = reply.send(Err(err.into()));
            }
        }
    }

    fn scroll_vt(&mut self, to: ScrollTo) {
        let moved = match to {
            ScrollTo::Rows(delta) => self.vt.scroll_viewport(delta),
            ScrollTo::Top => self.vt.scroll_to_top(),
            ScrollTo::Bottom => self.vt.scroll_to_bottom(),
            ScrollTo::Row(row) => self.vt.scroll_to_row(row),
        };
        if let Err(err) = moved {
            tracing::warn!(pane_id = %self.pane_id, error = %err, "VT scroll error");
        }
    }

    /// Input typed on the alternate screen still returns the primary one to the bottom.
    fn settle_bottom_after_alt(&mut self) {
        if self.bottom_after_alt && !self.vt.alt_screen_active().unwrap_or(true) {
            self.bottom_after_alt = false;
            self.scroll_vt(ScrollTo::Bottom);
        }
    }

    fn handle_resize(&mut self, size: TerminalSize) -> Result<(), DaemonError> {
        match self.apply_resize(size)? {
            ResizeOutcome::Unchanged => {}
            ResizeOutcome::GridChanged => {
                if !self.subscribers.is_empty() {
                    let _ = self
                        .post_resize_hold_deadline
                        .get_or_insert_with(|| Instant::now() + POST_RESIZE_RENDER_HOLD);
                } else {
                    self.post_resize_hold_deadline = None;
                }
            }
            ResizeOutcome::PixelOnly => {
                if !self.subscribers.is_empty() && self.post_resize_hold_deadline.is_none() {
                    self.flush_render_deltas();
                }
            }
        }
        Ok(())
    }

    fn apply_resize(&mut self, size: TerminalSize) -> Result<ResizeOutcome, DaemonError> {
        validate_terminal_size(size)?;
        if size == self.size {
            return Ok(ResizeOutcome::Unchanged);
        }
        let grid_changed = size.cols != self.size.cols || size.rows != self.size.rows;
        let prev_grid = terminal_size_to_grid_px(self.size);
        let grid = terminal_size_to_grid_px(size);
        let pty_size = PtySize {
            cols: size.cols,
            rows: size.rows,
            pixel_width: size.pixel_width,
            pixel_height: size.pixel_height,
        };
        if grid_changed {
            pty_size.validate()?;
        }
        let effects = self.vt.resize(grid)?;
        if grid_changed && let Err(err) = self.pty_writer.resize(pty_size) {
            let _ = self.vt.resize(prev_grid);
            return Err(err.into());
        }
        self.size = size;
        // `ghostty_terminal_resize` clears DEC 2026 synchronized output mode.
        self.sync_hold_deadline = None;
        self.has_vt_dirty = true;
        if grid_changed {
            self.force_full_next_render = true;
        }
        self.handle_vt_effects(&effects);
        self.last_activity = Instant::now();
        self.compressed_since_activity = false;
        if grid_changed {
            Ok(ResizeOutcome::GridChanged)
        } else {
            Ok(ResizeOutcome::PixelOnly)
        }
    }

    fn extract_dirty_into_subscribers(&mut self) {
        if !self.has_vt_dirty && !self.force_full_next_render {
            return;
        }
        let delta_res = if self.force_full_next_render {
            self.vt.render_full_delta()
        } else {
            self.vt.render_delta()
        };
        match delta_res {
            Ok(delta) => {
                self.has_vt_dirty = false;
                self.force_full_next_render = false;
                // Output under a scrolled viewport changes no visible row, only the position, and
                // the end of a command only its code. The selected match is compared for each
                // client when it is sent.
                let annotated = delta.scroll != self.last_frame_meta.scroll
                    || delta.exit_codes != self.last_frame_meta.exit_codes;
                self.last_frame_meta.update_from(&delta);
                if delta.dirty != RenderDirtyKind::Clean || delta.kitty.changed || annotated {
                    for sub in self.subscribers.values_mut() {
                        sub.merge_delta(&delta);
                    }
                }
            }
            Err(err) => {
                tracing::warn!(pane_id = %self.pane_id, error = %err, "VT render_delta error");
            }
        }
    }

    fn flush_render_deltas(&mut self) {
        self.flush_render_deltas_inner(false, true);
    }

    fn flush_render_deltas_inner(&mut self, force_flush: bool, retry_refused: bool) {
        if self.subscribers.is_empty() {
            return;
        }

        self.extract_dirty_into_subscribers();

        let chosen = self.find_mark();
        let mut closed_clients = Vec::new();
        let mut resync = false;
        for (&client_id, sub) in &mut self.subscribers {
            let mark = chosen
                .filter(|(searcher, _)| *searcher == client_id)
                .map(|(_, mark)| mark);
            if (!force_flush && sub.in_flight_seq.is_some())
                || (!sub.dirty && sub.sent_find == mark)
            {
                continue;
            }

            let dirty_rows_vec: Vec<DirtyRow> = sub.pending_rows.values().cloned().collect();
            let dirty_kind = if sub.pending_full {
                RenderDirtyKind::Full
            } else if !dirty_rows_vec.is_empty() {
                RenderDirtyKind::Partial
            } else {
                RenderDirtyKind::Clean
            };

            let mut frame_delta = RenderFrameDelta {
                cols: self.last_frame_meta.cols,
                rows: self.last_frame_meta.rows,
                dirty: dirty_kind,
                synchronized_output: self.last_frame_meta.synchronized_output,
                active_screen_alt: self.last_frame_meta.active_screen_alt,
                cursor: self.last_frame_meta.cursor,
                colors: self.last_frame_meta.colors,
                dirty_rows: dirty_rows_vec,
                kitty: KittyDelta::default(),
                scroll: self.last_frame_meta.scroll,
                exit_codes: self.last_frame_meta.exit_codes.clone(),
                find: mark,
            };
            if !sub.text_only && sub.pending_kitty.is_some() {
                let room = kitty_room(&frame_delta);
                if let Some(pending) = &mut sub.pending_kitty {
                    frame_delta.kitty = pending.next_delta(room, &self.vt).unwrap_or_default();
                }
            }

            let Ok(encoded_cells) = encode_render_delta(&frame_delta) else {
                tracing::warn!(pane_id = %self.pane_id, client_id, "failed to encode RenderFrameDelta; clearing pending delta");
                resync |= sub.frame_refused(retry_refused, mark);
                if matches!(
                    sub.outbound.try_send_message(
                        0,
                        DaemonMessage::Error {
                            code: "render_encode_failed".to_owned(),
                            message: "failed to encode render delta; resync required".to_owned(),
                        }
                    ),
                    Ok(OutboundStatus::Closed)
                ) {
                    closed_clients.push(client_id);
                }
                continue;
            };

            let row_indices: Vec<u16> = frame_delta
                .dirty_rows
                .iter()
                .filter_map(|r| u16::try_from(r.viewport_y).ok())
                .collect();

            self.frame_seq = self.frame_seq.saturating_add(1);
            let seq = self.frame_seq;
            let payload = RenderDeltaPayload {
                pane_id: self.pane_id,
                seq,
                dirty_rows: row_indices,
                encoded_cells,
                cursor_col: frame_delta.cursor.pos.map_or(0, |p| p.col),
                cursor_row: frame_delta.cursor.pos.map_or(0, |p| p.row),
                cursor_visible: frame_delta.cursor.visible,
            };

            match sub
                .outbound
                .try_send_message(0, DaemonMessage::RenderDelta(payload))
            {
                Ok(OutboundStatus::Sent) => {
                    sub.in_flight_seq = Some(seq);
                    sub.frame_sent(&frame_delta.kitty, mark);
                }
                Ok(OutboundStatus::Full) => {
                    // Stalled client: leave pending rows intact and never block the pane actor.
                    tracing::debug!(
                        pane_id = %self.pane_id,
                        client_id,
                        "client outbound render channel full; coalescing delta"
                    );
                }
                Ok(OutboundStatus::Closed) => {
                    closed_clients.push(client_id);
                }
                Err(err) => {
                    // Frame exceeded MAX_FRAME_BYTES or failed framing: clear pending state to
                    // prevent an infinite retry wedge and notify the client.
                    tracing::warn!(
                        pane_id = %self.pane_id,
                        client_id,
                        error = %err,
                        "failed to frame RenderDelta for client; clearing pending delta"
                    );
                    resync |= sub.frame_refused(retry_refused, mark);
                    if matches!(
                        sub.outbound.try_send_message(
                            0,
                            DaemonMessage::Error {
                                code: "frame_too_large".to_owned(),
                                message:
                                    "render delta exceeded maximum IPC frame size; resync required"
                                        .to_owned(),
                            }
                        ),
                        Ok(OutboundStatus::Closed)
                    ) {
                        closed_clients.push(client_id);
                    }
                }
            }
        }

        if !closed_clients.is_empty() {
            for cid in closed_clients {
                self.remove_subscriber(cid);
            }
            if self.subscribers.is_empty() {
                self.sync_hold_deadline = None;
                self.post_resize_hold_deadline = None;
                self.compress_scrollback();
                self.compressed_since_activity = true;
            }
        }

        // The rows of a refused frame are gone, so the client gets every row again, once.
        if resync {
            self.force_full_next_render = true;
            self.flush_render_deltas_inner(force_flush, false);
        }
    }

    /// Sends the waiting write to the clients that asked for it. It goes behind the control
    /// messages, which it can so never push out.
    fn send_clipboard_write(&mut self) {
        let Some((_, ClipboardText(text))) = self.clipboard.waiting.take() else {
            return;
        };
        self.clipboard.sent_at = Some(Instant::now());
        let message = DaemonMessage::ClipboardWrite {
            pane_id: self.pane_id,
            text,
        };
        for sub in self.subscribers.values() {
            if sub.outbound.takes_clipboard_writes()
                && let Err(err) = sub
                    .outbound
                    .send_clipboard_write(self.pane_id, message.clone())
            {
                tracing::warn!(pane_id = %self.pane_id, error = %err, "failed to send a clipboard write");
            }
        }
    }

    fn broadcast_control_or_event(&mut self, msg: DaemonMessage) {
        if self.subscribers.is_empty() {
            return;
        }
        let mut closed_clients = Vec::new();
        for (&client_id, sub) in &self.subscribers {
            match sub.outbound.try_send_message(0, msg.clone()) {
                Ok(OutboundStatus::Closed) => closed_clients.push(client_id),
                Ok(OutboundStatus::Sent | OutboundStatus::Full) => {}
                Err(err) => {
                    tracing::warn!(
                        pane_id = %self.pane_id,
                        client_id,
                        error = %err,
                        "failed to encode broadcast event"
                    );
                }
            }
        }
        if !closed_clients.is_empty() {
            for cid in closed_clients {
                self.remove_subscriber(cid);
            }
            if self.subscribers.is_empty() {
                self.sync_hold_deadline = None;
                self.post_resize_hold_deadline = None;
                self.compress_scrollback();
                self.compressed_since_activity = true;
            }
        }
    }

    fn compress_scrollback(&mut self) {
        if let Err(err) = self.vt.compress(CompressionMode::Full) {
            tracing::debug!(
                pane_id = %self.pane_id,
                error = %err,
                "scrollback compression skipped or failed"
            );
        }
    }

    async fn handle_natural_eof(&mut self) {
        // Force-flush any final rendered output rows (even if an earlier delta is still in flight)
        // so short-lived commands never lose their final lines before `PaneClosed` is sent.
        self.sync_hold_deadline = None;
        self.post_resize_hold_deadline = None;
        self.flush_render_deltas_inner(true, true);
        // The shell ended and nobody closed the terminal: what it left running stays.
        let pty = Arc::clone(&self.pty);
        let grace = Duration::from_millis(self.pty_grace_period_ms);
        if let Ok(Err(err)) = tokio::task::spawn_blocking(move || pty.close_ended(grace)).await {
            tracing::warn!(pane_id = %self.pane_id, error = %err, "failed to close an ended pane");
        }
        let _ = self.close_and_reap(false).await;
    }

    async fn close_and_reap(&mut self, force: bool) -> Result<Option<i32>, DaemonError> {
        self.closing_tx.send_replace(true);
        // A program may end right after its write; `PaneClosed` takes it along.
        self.send_clipboard_write();
        self.mouse.forget_held();
        self.input.take();

        // Close and drop `pty_out_rx` BEFORE joining `bridge_handle` so a flooding PTY output
        // producer blocked in `blocking_send` unblocks immediately instead of stalling shutdown.
        if let Some(mut rx) = self.pty_out_rx.take() {
            rx.close();
        }

        let pty = Arc::clone(&self.pty);
        let grace = Duration::from_millis(if force {
            FORCE_CLOSE_GRACE_MS
        } else {
            self.pty_grace_period_ms
        });
        let exit_status = tokio::task::spawn_blocking(move || pty.close_with_grace(grace))
            .await
            .map_err(|_| DaemonError::InternalClosed)??;

        if let Some(handle) = self.bridge_handle.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        }

        let exit_code = exit_status.code.and_then(|c| i32::try_from(c).ok());
        self.last_exit_code = exit_code;
        self.status = PaneStatus::Exited {
            code: exit_code.unwrap_or(-1),
        };

        let now = now_unix_ms();
        self.store.update_pane_status(
            self.pane_id.to_string(),
            StorePaneStatus::Exited,
            exit_code,
            now,
            Some(now),
        );

        self.broadcast_control_or_event(DaemonMessage::PaneStatusUpdate(self.status_update()));
        self.broadcast_control_or_event(DaemonMessage::PaneClosed {
            pane_id: self.pane_id,
            exit_code,
        });

        Ok(exit_code)
    }

    fn persist_pane_metadata(&self) {
        let now = now_unix_ms();
        self.store.upsert_pane(NewPane {
            id: RowId::Pane(self.pane_id.0),
            workspace_id: RowId::Fixed(DEFAULT_WORKSPACE_ID),
            status: protocol_to_store_status(self.status),
            exit_code: self.last_exit_code,
            created_at_ms: self.created_at_ms,
            updated_at_ms: now,
            closed_at_ms: matches!(self.status, PaneStatus::Exited { .. }).then_some(now),
        });
    }

    fn summary(&self) -> PaneSummary {
        PaneSummary {
            pane_id: self.pane_id,
            status: self.status,
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            size: self.size,
        }
    }

    fn status_update(&self) -> PaneStatusUpdate {
        PaneStatusUpdate {
            pane_id: self.pane_id,
            status: self.status,
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            last_exit_code: self.last_exit_code,
        }
    }
}

/// Mutable pane metadata updated while draining [`VtEffect`]s.
#[derive(Debug)]
pub struct PaneEffectState<'a> {
    pub title: &'a mut Option<String>,
    pub cwd: &'a mut Option<String>,
    pub status: &'a mut PaneStatus,
    pub last_exit_code: &'a mut Option<i32>,
}

/// Side effects produced by [`process_vt_effects_to_store`] for the owning actor to dispatch.
#[derive(Debug, Default)]
pub struct VtEffectOutcome {
    pub write_pty_replies: Vec<Vec<u8>>,
    pub hook_notices: Vec<HookEventNotice>,
    pub metadata_changed: bool,
    /// What the program last asked to put on the clipboard. Never logged or stored.
    pub clipboard_write: Option<ClipboardText>,
}

/// Text on its way to the clipboard, whose `Debug` does not show it.
pub struct ClipboardText(String);

impl fmt::Debug for ClipboardText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClipboardText({} bytes)", self.0.len())
    }
}

/// The text of a write to the system clipboard; other destinations and types are left alone.
fn clipboard_text(location: ClipboardLocation, entries: &[ClipboardEntry]) -> Option<String> {
    let entry = entries
        .iter()
        .find(|entry| entry.mime.starts_with("text/plain"))?;
    if location != ClipboardLocation::Standard
        || entry.data.is_empty()
        || entry.data.len() > MAX_CLIPBOARD_WRITE_BYTES
    {
        return None;
    }
    String::from_utf8(entry.data.clone()).ok()
}

/// Processes drained [`VtEffect`]s from a pane, applying secret redaction to live metadata and
/// recording OSC 133 command blocks and OSC 9/777 desktop notifications in [`StoreHandle`],
/// without their text.
pub fn process_vt_effects_to_store(
    pane_id: PaneId,
    effects: &[VtEffect],
    redactor: &Redactor,
    store: &StoreHandle,
    state: &mut PaneEffectState<'_>,
) -> VtEffectOutcome {
    let mut outcome = VtEffectOutcome::default();

    for effect in effects {
        match effect {
            VtEffect::WritePty(bytes) => {
                outcome.write_pty_replies.push(bytes.clone());
            }
            VtEffect::ClipboardWrite {
                location, entries, ..
            } => {
                if let Some(text) = clipboard_text(*location, entries) {
                    outcome.clipboard_write = Some(ClipboardText(text));
                }
            }
            VtEffect::TitleChanged(raw_title) => {
                let redacted = redact_and_bound(redactor, raw_title);
                if state.title.as_deref() != Some(redacted.as_str()) {
                    *state.title = Some(redacted);
                    outcome.metadata_changed = true;
                }
            }
            VtEffect::PwdChanged(raw_pwd) => {
                if let Some(normalized) = normalize_osc7_pwd(raw_pwd) {
                    let redacted = redact_and_bound(redactor, &normalized);
                    if state.cwd.as_deref() != Some(redacted.as_str()) {
                        *state.cwd = Some(redacted);
                        outcome.metadata_changed = true;
                    }
                }
            }
            VtEffect::DesktopNotification { title, body } => {
                let source = if title.is_empty() {
                    NotificationSource::Osc9
                } else {
                    NotificationSource::Osc777
                };
                let now = now_unix_ms();
                let title_redacted = redact_and_bound(redactor, title);
                let body_redacted = redact_and_bound(redactor, body);
                store.insert_notification(NewNotification {
                    pane_id: Some(RowId::Pane(pane_id.0)),
                    source,
                    severity: NotificationSeverity::Info,
                    created_at_ms: now,
                });
                let detail = if title_redacted.is_empty() {
                    body_redacted
                } else {
                    let mut combined = format!("{title_redacted}: {body_redacted}");
                    truncate_utf8_bytes(&mut combined, MAX_METADATA_STR_BYTES);
                    combined
                };
                outcome.hook_notices.push(HookEventNotice {
                    pane_id,
                    hook_name: source.as_str().to_owned(),
                    detail,
                    timestamp_ms: u64::try_from(now).unwrap_or(0),
                });
            }
            VtEffect::SemanticPrompt {
                kind, exit_code, ..
            } => {
                let now = now_unix_ms();
                match kind {
                    SemanticEventKind::PromptStart | SemanticEventKind::InputStart => {
                        if !matches!(*state.status, PaneStatus::Idle | PaneStatus::Exited { .. }) {
                            *state.status = PaneStatus::Idle;
                            outcome.metadata_changed = true;
                        }
                    }
                    SemanticEventKind::OutputStart => {
                        store.start_command_block(pane_id.0, now);
                        if !matches!(
                            *state.status,
                            PaneStatus::Working | PaneStatus::Exited { .. }
                        ) {
                            *state.status = PaneStatus::Working;
                            outcome.metadata_changed = true;
                        }
                    }
                    SemanticEventKind::CommandEnd => {
                        store.finish_command_block(pane_id.0, *exit_code, now);
                        if *state.last_exit_code != *exit_code {
                            *state.last_exit_code = *exit_code;
                            outcome.metadata_changed = true;
                        }
                        if !matches!(*state.status, PaneStatus::Idle | PaneStatus::Exited { .. }) {
                            *state.status = PaneStatus::Idle;
                            outcome.metadata_changed = true;
                        }
                    }
                }
            }
            VtEffect::ProgramStatus {
                state: prog_state, ..
            } => {
                let mapped = match prog_state {
                    ProgramStatusState::Working => PaneStatus::Working,
                    ProgramStatusState::Blocked | ProgramStatusState::Error => PaneStatus::NeedsYou,
                    ProgramStatusState::Idle
                    | ProgramStatusState::Done
                    | ProgramStatusState::Clear => PaneStatus::Idle,
                };
                if !matches!(*state.status, PaneStatus::Exited { .. }) && *state.status != mapped {
                    *state.status = mapped;
                    outcome.metadata_changed = true;
                }
            }
            VtEffect::Bell => {
                let now = now_unix_ms();
                outcome.hook_notices.push(HookEventNotice {
                    pane_id,
                    hook_name: "bell".to_owned(),
                    detail: String::new(),
                    timestamp_ms: u64::try_from(now).unwrap_or(0),
                });
            }
            VtEffect::ProgressReport { .. }
            | VtEffect::RenderHold { .. }
            | VtEffect::ResizeWindowRequest { .. }
            | VtEffect::Reset => {}
        }
    }

    outcome
}

fn truncate_utf8_bytes(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        text.truncate(text.floor_char_boundary(max_bytes));
    }
}

fn redact_and_bound(redactor: &Redactor, raw: &str) -> String {
    let mut redacted = redactor.redact(raw).into_owned();
    truncate_utf8_bytes(&mut redacted, MAX_METADATA_STR_BYTES);
    redacted
}

fn protocol_to_store_status(status: PaneStatus) -> StorePaneStatus {
    match status {
        PaneStatus::Working => StorePaneStatus::Working,
        PaneStatus::NeedsYou => StorePaneStatus::NeedsYou,
        PaneStatus::Idle => StorePaneStatus::Idle,
        PaneStatus::Stuck => StorePaneStatus::Stuck,
        PaneStatus::Exited { .. } => StorePaneStatus::Exited,
    }
}

fn terminal_size_to_grid_px(size: TerminalSize) -> GridSizePx {
    let cols = u32::from(size.cols.max(1));
    let rows = u32::from(size.rows.max(1));
    let cell_width_px = if size.pixel_width > 0 {
        (u32::from(size.pixel_width).saturating_add(cols / 2) / cols).max(1)
    } else {
        10
    };
    let cell_height_px = if size.pixel_height > 0 {
        (u32::from(size.pixel_height).saturating_add(rows / 2) / rows).max(1)
    } else {
        20
    };
    GridSizePx::new(size.cols, size.rows, cell_width_px, cell_height_px)
}

fn is_disallowed_cwd_char(ch: char) -> bool {
    ch == '\0'
        || ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

fn has_unc_or_device_prefix(candidate: &str) -> bool {
    candidate.starts_with(r"\\")
        || candidate.starts_with("//")
        || candidate.starts_with(r"\?")
        || candidate.starts_with(r"\.")
        || candidate.starts_with(r"/\")
        || candidate.starts_with(r"\/")
}

#[cfg(windows)]
fn is_strict_local_absolute(candidate: &str) -> bool {
    use std::path::{Component, Prefix};

    let path = Path::new(candidate);
    path.is_absolute()
        && matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
        )
}

#[cfg(not(windows))]
fn is_strict_local_absolute(candidate: &str) -> bool {
    Path::new(candidate).is_absolute()
}

#[cfg(windows)]
fn strip_leading_slash_for_windows_drive(decoded: &str) -> &str {
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || matches!(bytes[3], b'/' | b'\\'))
    {
        &decoded[1..]
    } else {
        decoded
    }
}

/// Strictly validates and normalizes a local working directory string (plain path or `file://`
/// OSC 7 URI).
///
/// - For `file://<host>/<path>`: allows ONLY an empty host or ASCII case-insensitive `"localhost"`,
///   rejecting all remote hostnames.
/// - Rejects relative paths, NUL/control/Bidi/unsafe format characters, `[REDACTED` placeholders,
///   and Windows UNC/SMB/device/verbatim paths (`\\...`, `//...`, `\\?\...`, `\\.\...`).
#[must_use]
pub fn normalize_local_cwd(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_METADATA_STR_BYTES {
        return None;
    }

    let candidate = if trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
    {
        let without_scheme = &trimmed[7..];
        let slash_idx = without_scheme.find('/')?;
        let host = &without_scheme[..slash_idx];
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        let decoded = percent_decode_utf8(&without_scheme[slash_idx..])?;
        #[cfg(windows)]
        let decoded = strip_leading_slash_for_windows_drive(&decoded).to_owned();
        decoded
    } else if trimmed
        .as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file:"))
    {
        return None;
    } else {
        trimmed.to_owned()
    };

    if candidate.is_empty()
        || candidate.len() > MAX_METADATA_STR_BYTES
        || candidate.chars().any(is_disallowed_cwd_char)
        || candidate.contains("[REDACTED")
        || candidate.contains("[redactor unavailable]")
        || has_unc_or_device_prefix(&candidate)
        || !is_strict_local_absolute(&candidate)
    {
        return None;
    }

    Some(candidate)
}

fn normalize_osc7_pwd(raw: &str) -> Option<String> {
    normalize_local_cwd(raw)
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            let byte = (hi << 4) | lo;
            if byte == 0 {
                return None;
            }
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

struct CoalescedResizeBatch {
    latest_size: TerminalSize,
    superseded_replies: Vec<oneshot::Sender<Result<(), DaemonError>>>,
    latest_reply: oneshot::Sender<Result<(), DaemonError>>,
    deferred_cmd: Option<PaneCmd>,
}

fn coalesce_queued_resizes(
    cmd_rx: &mut mpsc::Receiver<PaneCmd>,
    first_size: TerminalSize,
    first_reply: oneshot::Sender<Result<(), DaemonError>>,
) -> CoalescedResizeBatch {
    let mut latest_size = first_size;
    let mut superseded_replies = Vec::new();
    let mut latest_reply = first_reply;
    let mut deferred_cmd = None;

    for _ in 0..CMD_QUEUE_CAPACITY {
        let Ok(next) = cmd_rx.try_recv() else {
            break;
        };
        match next {
            PaneCmd::Resize {
                size: next_size,
                reply: next_reply,
            } => {
                superseded_replies.push(latest_reply);
                latest_size = next_size;
                latest_reply = next_reply;
            }
            other => {
                deferred_cmd = Some(other);
                break;
            }
        }
    }

    CoalescedResizeBatch {
        latest_size,
        superseded_replies,
        latest_reply,
        deferred_cmd,
    }
}

fn clone_resize_error(err: &DaemonError) -> DaemonError {
    match err {
        DaemonError::InvalidRequest(msg) => DaemonError::InvalidRequest(msg),
        DaemonError::LimitExceeded(msg) => DaemonError::LimitExceeded(msg),
        DaemonError::PaneNotFound(id) => DaemonError::PaneNotFound(*id),
        DaemonError::ShuttingDown => DaemonError::ShuttingDown,
        DaemonError::Disconnected => DaemonError::Disconnected,
        DaemonError::InternalClosed => DaemonError::InternalClosed,
        DaemonError::Remote { code, message } => DaemonError::Remote {
            code: code.clone(),
            message: message.clone(),
        },
        DaemonError::Pty(pty_err) => match pty_err {
            PtyError::InvalidConfig(msg) => DaemonError::Pty(PtyError::InvalidConfig(msg.clone())),
            PtyError::ResizeFailed { cols, rows, reason } => {
                DaemonError::Pty(PtyError::ResizeFailed {
                    cols: *cols,
                    rows: *rows,
                    reason: reason.clone(),
                })
            }
            PtyError::Closed => DaemonError::Pty(PtyError::Closed),
            PtyError::Io(io_err) => DaemonError::Pty(PtyError::Io(std::io::Error::new(
                io_err.kind(),
                io_err.to_string(),
            ))),
            _ => DaemonError::Remote {
                code: "resize_failed".to_owned(),
                message: err.to_string(),
            },
        },
        DaemonError::Vt(vt_err) => match vt_err {
            VtError::OutOfMemory { context } => DaemonError::Vt(VtError::OutOfMemory { context }),
            VtError::InvalidValue { context } => DaemonError::Vt(VtError::InvalidValue { context }),
            VtError::OutOfSpace { context } => DaemonError::Vt(VtError::OutOfSpace { context }),
            VtError::NoValue { context } => DaemonError::Vt(VtError::NoValue { context }),
            VtError::IoError { context } => DaemonError::Vt(VtError::IoError { context }),
            VtError::LimitExceeded { context } => {
                DaemonError::Vt(VtError::LimitExceeded { context })
            }
            VtError::Rejected { context } => DaemonError::Vt(VtError::Rejected { context }),
            VtError::Unsupported { context } => DaemonError::Vt(VtError::Unsupported { context }),
            VtError::UnknownCode { context, code } => DaemonError::Vt(VtError::UnknownCode {
                context,
                code: *code,
            }),
            VtError::ZeroDimension { cols, rows } => DaemonError::Vt(VtError::ZeroDimension {
                cols: *cols,
                rows: *rows,
            }),
            _ => DaemonError::Remote {
                code: "resize_failed".to_owned(),
                message: err.to_string(),
            },
        },
        other => DaemonError::Remote {
            code: "resize_failed".to_owned(),
            message: other.to_string(),
        },
    }
}

fn reply_coalesced_resizes(
    superseded_replies: Vec<oneshot::Sender<Result<(), DaemonError>>>,
    latest_reply: oneshot::Sender<Result<(), DaemonError>>,
    res: Result<(), DaemonError>,
) {
    match res {
        Ok(()) => {
            for superseded in superseded_replies {
                let _ = superseded.send(Ok(()));
            }
            let _ = latest_reply.send(Ok(()));
        }
        Err(err) => {
            for superseded in superseded_replies {
                let _ = superseded.send(Err(clone_resize_error(&err)));
            }
            let _ = latest_reply.send(Err(err));
        }
    }
}

async fn recv_pty_event(rx: &mut Option<mpsc::Receiver<PtyBridgeEvent>>) -> Option<PtyBridgeEvent> {
    match rx {
        Some(channel) => channel.recv().await,
        None => std::future::pending().await,
    }
}

enum PointerWork {
    Scrolls,
    Mouse,
}

async fn pointer_work(scrolls: &PendingScrolls, mouse: &PendingMouse) -> PointerWork {
    tokio::select! {
        () = scrolls.changed() => PointerWork::Scrolls,
        () = mouse.changed() => PointerWork::Mouse,
    }
}

async fn sleep_until_optional(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_queued_resizes_keeps_latest_and_preserves_barrier_cmd() {
        let (tx, mut rx) = mpsc::channel(8);
        let size_a = TerminalSize {
            cols: 90,
            rows: 30,
            pixel_width: 900,
            pixel_height: 600,
        };
        let size_b = TerminalSize {
            cols: 120,
            rows: 40,
            pixel_width: 1200,
            pixel_height: 800,
        };
        let size_c = TerminalSize {
            cols: 181,
            rows: 52,
            pixel_width: 1810,
            pixel_height: 1040,
        };

        let (reply_a, mut rx_a) = oneshot::channel();
        let (reply_b, mut rx_b) = oneshot::channel();
        let (reply_c, mut rx_c) = oneshot::channel();
        let (summary_tx, _summary_rx) = oneshot::channel();

        assert!(
            tx.try_send(PaneCmd::Resize {
                size: size_b,
                reply: reply_b
            })
            .is_ok()
        );
        assert!(
            tx.try_send(PaneCmd::Resize {
                size: size_c,
                reply: reply_c
            })
            .is_ok()
        );
        assert!(
            tx.try_send(PaneCmd::GetSummary { reply: summary_tx })
                .is_ok()
        );

        let batch = coalesce_queued_resizes(&mut rx, size_a, reply_a);
        assert_eq!(batch.latest_size, size_c);
        assert_eq!(batch.superseded_replies.len(), 2);
        assert!(matches!(
            batch.deferred_cmd,
            Some(PaneCmd::GetSummary { .. })
        ));

        reply_coalesced_resizes(
            batch.superseded_replies,
            batch.latest_reply,
            Err(DaemonError::Pty(PtyError::ResizeFailed {
                cols: size_c.cols,
                rows: size_c.rows,
                reason: "ioctl failed".to_owned(),
            })),
        );
        for rx_item in [&mut rx_a, &mut rx_b, &mut rx_c] {
            let err = rx_item
                .try_recv()
                .ok()
                .and_then(Result::err)
                .map(|e| e.to_string());
            assert!(
                err.as_deref()
                    .is_some_and(|msg| msg.contains("ioctl failed")),
                "expected propagated resize error, got {err:?}"
            );
        }

        // Coalescing must be strictly bounded to CMD_QUEUE_CAPACITY iterations.
        let (bounded_tx, mut bounded_rx) = mpsc::channel(CMD_QUEUE_CAPACITY + 2);
        let (first_tx, mut first_rx) = oneshot::channel();
        for _ in 0..=CMD_QUEUE_CAPACITY {
            let (tx_item, _rx_item) = oneshot::channel();
            assert!(
                bounded_tx
                    .try_send(PaneCmd::Resize {
                        size: size_b,
                        reply: tx_item
                    })
                    .is_ok()
            );
        }
        let bounded = coalesce_queued_resizes(&mut bounded_rx, size_a, first_tx);
        assert_eq!(bounded.superseded_replies.len(), CMD_QUEUE_CAPACITY);
        assert!(bounded.deferred_cmd.is_none());
        assert!(bounded_rx.try_recv().is_ok());
        reply_coalesced_resizes(bounded.superseded_replies, bounded.latest_reply, Ok(()));
        assert!(matches!(first_rx.try_recv(), Ok(Ok(()))));
    }

    /// Both requests are queued before the actor runs, on the one thread of the test, so the first
    /// is replaced before it reads a slice.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_search_still_reading_is_stopped_by_the_next_request()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = StoreHandle::open(&crate::StoreConfig::InMemory)?;
        let redactor = Arc::new(Redactor::new()?);
        let control_plane = Arc::new(ControlPlane::new(
            store.clone(),
            Arc::clone(&redactor),
            None,
            Vec::new(),
        )?);
        let (exited_tx, _exited_rx) = mpsc::unbounded_channel();
        let params = PaneSpawnParams {
            pane_id: PaneId(1),
            request: SpawnPaneRequest {
                shell: Some("/bin/sh".to_owned()),
                args: vec!["-c".to_owned(), "exec sleep 600".to_owned()],
                cwd: None,
                env: Vec::new(),
                size: TerminalSize {
                    cols: 80,
                    rows: 24,
                    pixel_width: 800,
                    pixel_height: 480,
                },
            },
            cwd: None,
            initial_title: None,
            pane_config: PaneConfig::default(),
            pty_grace_period_ms: FORCE_CLOSE_GRACE_MS,
            idle_compress_after: Duration::from_secs(600),
            dec2026_max_hold: Duration::from_secs(1),
            max_subscribers: 1,
            pane_slot_permit: Arc::new(tokio::sync::Semaphore::new(1)).try_acquire_owned()?,
            store,
            control_plane,
            redactor,
            exited_tx,
        };
        let handle = PaneHandle::spawn(params, &PaneStarts::default()).await?;
        let client: ClientId = 1;
        let find = |query: &str| handle.find(client, query.to_owned(), true, FindStep::Nearest);

        let first = find("first").await?;
        let second = find("second").await?;
        assert!(first.await.is_err());
        assert!(matches!(second.await?, Ok(FindOutcome::Found { .. })));

        let open = find("open").await?;
        let closed = find("").await?;
        assert!(open.await.is_err());
        assert!(closed.await.is_err());

        handle.close(true).await?;
        Ok(())
    }
}
