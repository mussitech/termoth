#![deny(unsafe_code)]

//! Persistent headless terminal daemon (`termothd`) and strongly-typed async client for Termoth.
//!
//! Architecture invariants:
//! - **Owner-only local IPC**: Unix domain sockets (`0o600` in a `0o700` directory, rejecting
//!   symlinks, UID mismatches, and live-socket hijacking, plus peer-UID verification) and Windows
//!   local named pipes with explicit current-user-SID protected DACLs (`D:P(A;;GA;;;<sid>)`),
//!   `PIPE_REJECT_REMOTE_CLIENTS`, and `FILE_FLAG_FIRST_PIPE_INSTANCE`.
//! - **Pre-allocation framing defense**: Validates `FrameHeader` (`MAX_FRAME_BYTES`, `Lane`) and
//!   `EnvelopeHeader` (`MAGIC`, `PROTOCOL_MAJOR`) before allocating variable-size payload buffers.
//! - **Authoritative headless VT/PTY actors**: Each live pane owns its `GhosttyPane` (`termoth-vt`)
//!   and `PtySession` (`termoth-pty`) with zero GPU dependency, surviving UI disconnects and
//!   reattaching with full viewport snapshots (`< 20 ms`).
//! - **Credit-based VSync delta pacing + DEC 2026**: Emits at most one in-flight `RenderDelta`
//!   per attached client, respects synchronized output up to a 150 ms safety cap, emits zero IPC
//!   for detached panes, and compresses scrollback when detached or idle.
//! - **Redaction-first persistence**: Titles, working directories, shell labels, OSC 133 command
//!   blocks, OSC 9/777 notifications, and hook notices pass through `termoth-redact` before
//!   persistence or broadcast.

mod approval_policy;
mod apps;
mod client;
mod control_plane;
mod cwd_probe;
mod front_program;
mod live_text;
mod lock_file;
mod mthop_command;
mod mthop_dismiss;
mod mthop_forget;
mod mthop_quota;
mod mthop_resume;
mod offload;
mod pane_actor;
mod pane_input;
mod pane_mouse;
mod pane_scroll;
mod pane_start;
mod patch_paths;
mod peer_pane;
mod program_turn;
mod project;
mod project_root;
mod read_only;
mod read_tools;
mod scan_monitor;
mod secret_names;
mod server;
mod settings;
mod store_worker;
mod worktrees;
// Minimal OS IPC security-primitive `unsafe` (effective UID, Windows SID/DACL) is strictly
// isolated to `sys.rs`.
#[allow(unsafe_code)]
mod sys;
mod transport;

use std::fmt;
#[cfg(unix)]
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use termoth_protocol::{
    ApprovalId, ApprovalLevel, ApprovalOutcome, ApprovalRequest, HookEventNotice, PaneId,
    PaneStatusUpdate, PaneSummary, ProtocolError,
};
use termoth_pty::{DEFAULT_GRACE_PERIOD_MS, PtyError};
use termoth_redact::RedactError;
use termoth_store::StoreError;
use termoth_timeline::TimelineError;
use termoth_vt::{
    KeyModeState, PaneConfig, PromptExitCode, RenderFrameDelta, RunCells, ScrollPosition, VtError,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tracing_subscriber::EnvFilter;

pub use client::{ApprovalLevelInForce, DaemonClient, DaemonEventStream, DaemonIdentity};
pub use control_plane::{
    DEFAULT_APPROVAL_TIMEOUT_MS, MAX_BROKER_APPROVAL_TIMEOUT_MS, MIN_APPROVAL_TIMEOUT_MS,
    sanitize_ipc_error_message,
};
pub use mthop_dismiss::MTHOP_DISMISS_UNCONFIRMED;
pub use pane_actor::{
    PaneEffectState, VtEffectOutcome, normalize_local_cwd, process_vt_effects_to_store,
};
pub use pane_start::{PANE_START_LATE, PANE_START_LIMIT, PANE_START_STUCK};
pub use server::DaemonServer;
pub use store_worker::StoreHandle;
pub use sys::{Volume, volumes};
pub use termoth_pty::{PANE_ID_ENV, PANE_INSTANCE_ENV};
pub use transport::{
    IpcEndpoint, IpcListener, IpcStream, connect_endpoint, connect_endpoint_without_waiting,
    default_ipc_endpoint, endpoint_holder_is_ours, read_framed, write_framed,
};

/// Returns the current process's effective Unix user ID (`geteuid(2)`).
#[cfg(unix)]
#[must_use]
pub fn current_effective_uid() -> u32 {
    sys::effective_uid()
}

/// Portable Unix `O_NOFOLLOW | O_NONBLOCK` flag bitmask for `OpenOptionsExt::custom_flags`.
#[cfg(unix)]
pub const UNIX_OPEN_NOFOLLOW_NONBLOCK: i32 = sys::UNIX_OPEN_NOFOLLOW_NONBLOCK;

/// Portable Unix `ELOOP` errno returned by `open(2)` with `O_NOFOLLOW` on a symlink.
#[cfg(unix)]
pub const UNIX_ELOOP: i32 = sys::UNIX_ELOOP;

/// Default idle interval before compacting detached or quiescent pane scrollback.
pub const DEFAULT_IDLE_COMPRESS_AFTER: Duration = Duration::from_secs(30);

/// Default maximum time to hold a render delta while DEC 2026 synchronized output is active.
pub const DEFAULT_DEC2026_MAX_HOLD: Duration = Duration::from_millis(150);

/// Default maximum concurrent local IPC client connections accepted by `termothd`.
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;

/// Default maximum concurrent live PTY/VT panes managed by `termothd`.
pub const DEFAULT_MAX_PANES: usize = 64;

/// Default maximum concurrent attached subscribers permitted per pane.
pub const DEFAULT_MAX_SUBSCRIBERS_PER_PANE: usize = 16;

/// Maximum permitted terminal column count for `SpawnPane` and `ResizePane`.
pub const MAX_COLS: u16 = 1024;

/// Maximum permitted terminal row count for `SpawnPane` and `ResizePane`.
pub const MAX_ROWS: u16 = 512;

/// Maximum permitted argument count on `SpawnPaneRequest`.
pub const MAX_SPAWN_ARGS: usize = 256;

/// Maximum permitted environment variable entries on `SpawnPaneRequest`.
pub const MAX_SPAWN_ENV: usize = 256;

/// Maximum permitted byte length for individual metadata strings (title, cwd, shell, arg, env, hook).
pub const MAX_METADATA_STR_BYTES: usize = 8 * 1024;

/// Maximum queued PTY stdin bytes buffered per pane before applying backpressure.
pub const MAX_QUEUED_INPUT_BYTES: usize = 1024 * 1024;

/// Maximum coalesced Kitty RGBA image bytes retained per subscriber (strictly below `MAX_FRAME_BYTES`).
pub const MAX_PENDING_KITTY_BYTES: usize = 12 * 1024 * 1024;

/// Maximum Kitty image placements retained per coalesced delta or snapshot.
pub const MAX_KITTY_PLACEMENTS: usize = 2048;

/// Errors produced by `termoth-daemon` transport, server, actors, or client operations.
///
/// Error displays never contain raw typed input bytes or matched secret values.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol framing error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("payload codec error: {0}")]
    Codec(#[from] postcard::Error),
    #[error("VT engine error: {0}")]
    Vt(#[from] VtError),
    #[error("PTY session error: {0}")]
    Pty(#[from] PtyError),
    #[error("state store error: {0}")]
    Store(#[from] StoreError),
    #[error("secret redactor error: {0}")]
    Redact(#[from] RedactError),
    #[error("timeline/approval broker error: {0}")]
    Timeline(#[from] TimelineError),
    #[error("could not determine user runtime directory for local IPC socket")]
    MissingRuntimeDir,
    #[error("unsafe IPC socket path `{}`: {reason}", .path.display())]
    UnsafeSocketPath { path: PathBuf, reason: &'static str },
    #[error(
        "insecure IPC permissions {mode:#05o} on `{}` (expected owner-only {expected:#05o})",
        .path.display()
    )]
    InsecurePermissions {
        path: PathBuf,
        mode: u32,
        expected: u32,
    },
    #[error("another termothd instance already owns the IPC endpoint `{0}`")]
    AlreadyRunning(String),
    #[error("another termothd instance already owns the database `{}`", .0.display())]
    DatabaseInUse(PathBuf),
    #[error("unsafe {lock} lock file `{}`: {reason}", .path.display())]
    UnsafeLockFile {
        lock: &'static str,
        path: PathBuf,
        reason: &'static str,
    },
    #[error("cannot use the {lock} lock file `{}`: {source}", .path.display())]
    LockFailed {
        lock: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to listen on IPC endpoint `{endpoint}`: {source}")]
    ListenFailed {
        endpoint: String,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid IPC endpoint `{endpoint}`: {reason}")]
    InvalidEndpoint {
        endpoint: String,
        reason: &'static str,
    },
    #[error("daemon disconnected before completing request")]
    Disconnected,
    #[error("daemon returned error ({code}): {message}")]
    Remote { code: String, message: String },
    #[error("unexpected daemon reply: expected {expected}, received {actual}")]
    UnexpectedReply {
        expected: &'static str,
        actual: &'static str,
    },
    #[error("pane {0} not found")]
    PaneNotFound(PaneId),
    #[error("daemon is shutting down")]
    ShuttingDown,
    #[error("invalid request parameter: {0}")]
    InvalidRequest(&'static str),
    #[error("resource limit exceeded: {0}")]
    LimitExceeded(&'static str),
    #[error("input buffer full for pane {0}")]
    InputBackpressure(PaneId),
    #[error("client outbound queue is full")]
    ClientBackpressure,
    #[error("daemon actor channel closed")]
    InternalClosed,
}

/// Configuration selecting where `termothd` opens its SQLite persistence store.
#[derive(Debug, Clone, Default)]
pub enum StoreConfig {
    /// Use `termoth_store::default_db_path()`.
    #[default]
    Default,
    /// Open a persistent owner-only SQLite database at an explicit absolute path.
    Path(PathBuf),
    /// Use an ephemeral in-memory SQLite store.
    InMemory,
}

const DEFAULT_PACK_SCAN_INTERVAL: Duration = Duration::from_secs(1);
/// How long a daemon process that is done waits for its blocking threads before it exits.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Configuration for binding and running [`DaemonServer`].
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Local IPC endpoint (Unix socket path or Windows named pipe).
    pub endpoint: IpcEndpoint,
    /// SQLite store location for pane metadata, command blocks, and notifications.
    pub store: StoreConfig,
    /// Duration of inactivity before compressing pane scrollback (`CompressionMode::Full`).
    pub idle_compress_after: Duration,
    /// Maximum time to defer delta emission while DEC 2026 synchronized output is held.
    pub dec2026_max_hold: Duration,
    /// Grace period in milliseconds for Drain-on-Close PTY teardown.
    pub pty_grace_period_ms: u64,
    /// Fail-closed VT configuration applied to every spawned pane.
    pub pane_config: PaneConfig,
    /// Maximum concurrent local IPC client connections.
    pub max_connections: usize,
    /// Maximum concurrent live PTY/VT panes.
    pub max_panes: usize,
    /// Maximum concurrent attached subscribers per pane.
    pub max_subscribers_per_pane: usize,
    /// Optional path to a read-only `mthop` v5 `bus.db` mailbox (`None` disables `mthop` reading).
    pub mthop_db_path: Option<PathBuf>,
    /// Additional workspace root directories scanned read-only for P3 pending-decision files.
    pub workspace_roots: Vec<PathBuf>,
    /// Directory of TOML workflow packs (`None` loads none).
    pub packs_dir: Option<PathBuf>,
    /// Minimum time between two reads of the packs and their watch files.
    pub pack_scan_interval: Duration,
}

impl DaemonConfig {
    /// Builds a default daemon configuration using the platform's owner-only IPC endpoint,
    /// default SQLite state store path, and default read-only `mthop` path (when resolvable).
    pub fn with_defaults() -> Result<Self, DaemonError> {
        Ok(Self {
            endpoint: default_ipc_endpoint()?,
            store: StoreConfig::Default,
            idle_compress_after: DEFAULT_IDLE_COMPRESS_AFTER,
            dec2026_max_hold: DEFAULT_DEC2026_MAX_HOLD,
            pty_grace_period_ms: DEFAULT_GRACE_PERIOD_MS,
            pane_config: PaneConfig::default(),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_panes: DEFAULT_MAX_PANES,
            max_subscribers_per_pane: DEFAULT_MAX_SUBSCRIBERS_PER_PANE,
            mthop_db_path: termoth_adapters::default_mthop_db_path().ok(),
            workspace_roots: Vec::new(),
            packs_dir: termoth_adapters::default_packs_dir().ok(),
            pack_scan_interval: DEFAULT_PACK_SCAN_INTERVAL,
        })
    }

    /// Builds a daemon configuration targeting an explicit IPC endpoint and store configuration.
    ///
    /// Leaves `mthop_db_path = None`, `packs_dir = None` and `workspace_roots = []` by default so
    /// isolated instances and tests never read host state unless configured explicitly.
    #[must_use]
    pub fn new(endpoint: IpcEndpoint, store: StoreConfig) -> Self {
        Self {
            endpoint,
            store,
            idle_compress_after: DEFAULT_IDLE_COMPRESS_AFTER,
            dec2026_max_hold: DEFAULT_DEC2026_MAX_HOLD,
            pty_grace_period_ms: DEFAULT_GRACE_PERIOD_MS,
            pane_config: PaneConfig::default(),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_panes: DEFAULT_MAX_PANES,
            max_subscribers_per_pane: DEFAULT_MAX_SUBSCRIBERS_PER_PANE,
            mthop_db_path: None,
            workspace_roots: Vec::new(),
            packs_dir: None,
            pack_scan_interval: DEFAULT_PACK_SCAN_INTERVAL,
        }
    }

    /// Loads the user's workflow packs directory when resolvable.
    #[must_use]
    pub fn with_default_packs(mut self) -> Self {
        self.packs_dir = termoth_adapters::default_packs_dir().ok();
        self
    }

    /// Enables default read-only `mthop` v5 discovery on this daemon configuration when resolvable.
    #[must_use]
    pub fn with_default_mthop(mut self) -> Self {
        self.mthop_db_path = termoth_adapters::default_mthop_db_path().ok();
        self
    }
}

/// Terminal outcome returned by [`DaemonClient::submit_approval`].
///
/// The optional `reason` string is redacted in [`fmt::Debug`] output so structured logs
/// never leak denial or resolution text.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovalSubmissionOutcome {
    pub approval_id: ApprovalId,
    pub outcome: ApprovalOutcome,
    pub reason: Option<String>,
}

impl fmt::Debug for ApprovalSubmissionOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalSubmissionOutcome")
            .field("approval_id", &self.approval_id)
            .field("outcome", &self.outcome)
            .field("reason_len", &self.reason.as_ref().map(String::len))
            .finish()
    }
}

/// Confirmation returned by [`DaemonClient::resolve_approval`].
///
/// The optional `reason` string is redacted in [`fmt::Debug`] output so structured logs
/// never leak user-supplied denial reasons.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovalResolutionAck {
    pub approval_id: ApprovalId,
    pub applied: bool,
    pub reason: Option<String>,
}

impl fmt::Debug for ApprovalResolutionAck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalResolutionAck")
            .field("approval_id", &self.approval_id)
            .field("applied", &self.applied)
            .field("reason_len", &self.reason.as_ref().map(String::len))
            .finish()
    }
}

/// Serialized snapshot payload carried inside `DaemonMessage::PaneAttached::snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSnapshotPayload {
    pub frame: RenderFrameDelta,
    pub key_mode: KeyModeState,
    pub summary: PaneSummary,
}

/// Decoded response returned by [`DaemonClient::attach_pane`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedPane {
    pub pane_id: PaneId,
    pub seq: u64,
    pub frame: RenderFrameDelta,
    pub key_mode: KeyModeState,
    pub summary: PaneSummary,
}

/// Asynchronous server-pushed event delivered by [`DaemonClient::recv_event`].
///
/// Free-text fields, terminal cell buffers, and digests are redacted in [`fmt::Debug`] output
/// (printing byte lengths or metadata only) so structured logs never leak terminal output or
/// approval/hook payloads.
#[derive(Clone, PartialEq, Eq)]
pub enum DaemonEvent {
    RenderDelta {
        pane_id: PaneId,
        seq: u64,
        delta: RenderFrameDelta,
    },
    KeyModeChanged {
        pane_id: PaneId,
        key_mode: KeyModeState,
    },
    ApprovalLevelChanged(ApprovalLevel),
    PaneStatusUpdate(PaneStatusUpdate),
    PaneClosed {
        pane_id: PaneId,
        exit_code: Option<i32>,
    },
    ApprovalRequest(ApprovalRequest),
    ApprovalResolved {
        approval_id: ApprovalId,
        applied: bool,
        reason: Option<String>,
    },
    HookEventNotice(HookEventNotice),
    /// A program asked to put `text` on the clipboard.
    ClipboardWrite {
        pane_id: PaneId,
        text: String,
    },
    Error {
        code: String,
        message: String,
    },
}

impl fmt::Debug for DaemonEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClipboardWrite { pane_id, text } => f
                .debug_struct("ClipboardWrite")
                .field("pane_id", pane_id)
                .field("bytes", &text.len())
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
            Self::ApprovalLevelChanged(level) => {
                f.debug_tuple("ApprovalLevelChanged").field(level).finish()
            }
            Self::PaneStatusUpdate(update) => f
                .debug_struct("PaneStatusUpdate")
                .field("pane_id", &update.pane_id)
                .field("status", &update.status)
                .field("title_len", &update.title.as_ref().map(String::len))
                .field("cwd_len", &update.cwd.as_ref().map(String::len))
                .field("last_exit_code", &update.last_exit_code)
                .finish(),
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
                .field("reason_len", &reason.as_ref().map(String::len))
                .finish(),
            Self::HookEventNotice(notice) => {
                f.debug_tuple("HookEventNotice").field(notice).finish()
            }
            Self::Error { code, message } => f
                .debug_struct("Error")
                .field("code", code)
                .field("message_len", &message.len())
                .finish(),
        }
    }
}

/// Encodes a [`PaneSnapshotPayload`] into compact binary bytes for `DaemonMessage::PaneAttached`.
pub fn encode_pane_snapshot(payload: &PaneSnapshotPayload) -> Result<Vec<u8>, DaemonError> {
    append_annotations(postcard::to_allocvec(payload)?, &payload.frame)
}

/// Decodes a [`PaneSnapshotPayload`] from `DaemonMessage::PaneAttached::snapshot`.
pub fn decode_pane_snapshot(bytes: &[u8]) -> Result<PaneSnapshotPayload, DaemonError> {
    let (mut payload, rest): (PaneSnapshotPayload, _) = postcard::take_from_bytes(bytes)?;
    read_annotations(rest, &mut payload.frame)?;
    Ok(payload)
}

/// Encodes a [`RenderFrameDelta`] into compact binary bytes for `RenderDeltaPayload::encoded_cells`.
pub fn encode_render_delta(delta: &RenderFrameDelta) -> Result<Vec<u8>, DaemonError> {
    append_annotations(postcard::to_allocvec(delta)?, delta)
}

/// Decodes a [`RenderFrameDelta`] from `RenderDeltaPayload::encoded_cells`.
pub fn decode_render_delta(bytes: &[u8]) -> Result<RenderFrameDelta, DaemonError> {
    let (mut delta, rest): (RenderFrameDelta, _) = postcard::take_from_bytes(bytes)?;
    read_annotations(rest, &mut delta)?;
    Ok(delta)
}

/// The runs that are not [`RunCells::Narrow`], as (row in `dirty_rows`, run in the row, mark).
type RunMarks = Vec<(u32, u32, RunCells)>;

// The scroll position, the exit codes, the run marks and the search's selected match go after the
// encoded frame or snapshot, in that order: older decoders ignore trailing bytes, and an older daemon sends fewer of them.
fn append_annotations(
    mut bytes: Vec<u8>,
    frame: &RenderFrameDelta,
) -> Result<Vec<u8>, DaemonError> {
    if let Some(scroll) = frame.scroll {
        bytes.extend(postcard::to_allocvec(&(scroll, &frame.exit_codes))?);
        let mut marks = RunMarks::new();
        for (row, dirty) in (0u32..).zip(&frame.dirty_rows) {
            for (index, run) in (0u32..).zip(&dirty.runs) {
                if run.cells != RunCells::Narrow {
                    marks.push((row, index, run.cells));
                }
            }
        }
        bytes.extend(postcard::to_allocvec(&marks)?);
        bytes.extend(postcard::to_allocvec(&frame.find)?);
    }
    Ok(bytes)
}

fn read_annotations(rest: &[u8], frame: &mut RenderFrameDelta) -> Result<(), DaemonError> {
    if rest.is_empty() {
        return Ok(());
    }
    let ((scroll, exit_codes), rest): ((ScrollPosition, Vec<PromptExitCode>), _) =
        postcard::take_from_bytes(rest)?;
    frame.scroll = Some(scroll);
    frame.exit_codes = exit_codes;
    if rest.is_empty() {
        return Ok(());
    }
    let (marks, rest): (RunMarks, _) = postcard::take_from_bytes(rest)?;
    if !rest.is_empty() {
        (frame.find, _) = postcard::take_from_bytes(rest)?;
    }
    for run in frame.dirty_rows.iter_mut().flat_map(|row| &mut row.runs) {
        run.cells = RunCells::Narrow;
    }
    for (row, index, cells) in marks {
        let run = usize::try_from(row)
            .ok()
            .and_then(|row| frame.dirty_rows.get_mut(row))
            .zip(usize::try_from(index).ok())
            .and_then(|(row, index)| row.runs.get_mut(index));
        if let Some(run) = run {
            run.cells = cells;
        }
    }
    Ok(())
}

/// Encodes a [`KeyModeState`] into compact binary bytes for `DaemonMessage::KeyModeChanged`.
pub fn encode_key_mode(mode: &KeyModeState) -> Result<Vec<u8>, DaemonError> {
    Ok(postcard::to_allocvec(mode)?)
}

/// Decodes a [`KeyModeState`] from `DaemonMessage::KeyModeChanged::encoded_key_mode`.
pub fn decode_key_mode(bytes: &[u8]) -> Result<KeyModeState, DaemonError> {
    Ok(postcard::from_bytes(bytes)?)
}

/// Initializes structured `tracing` subscriber output with `RUST_LOG` filtering (defaulting to
/// `info`) for daemon and CLI entrypoints.
pub fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

/// Builds the command that starts `termothd` in the background, apart from whatever launched it.
///
/// On Unix the daemon leads its own session, so the launching terminal's `Ctrl+C` and hang-up do
/// not reach it, and closing the Termoth pane that launched it does not end it. Its standard streams are null, so nothing fails once that terminal is
/// gone. On Windows it gets no console window.
#[must_use]
pub fn detached_daemon_command(binary: &Path, working_dir: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    sys::start_isolated(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Runs a daemon process until it is told to stop: what `termothd` and `termoth daemon` share.
///
/// Must be called from within a Tokio runtime. A daemon hosted inside another program uses
/// [`DaemonServer`] directly and leaves that program's signals alone.
pub async fn run_daemon_process(config: DaemonConfig) -> Result<(), DaemonError> {
    // Before binding, so that a terminal closing during startup is already survived.
    survive_hangup_when_detached();
    let server = DaemonServer::bind(config).await?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    tokio::spawn(wait_for_termination_signal(shutdown_tx));
    server.serve_until(shutdown_rx).await
}

/// Shuts down the runtime of a daemon process, after [`run_daemon_process`] has returned.
///
/// Dropping a runtime waits for its blocking threads without a limit, and one may never return,
/// such as a write to a pane that nothing reads or a read from a stalled mount. The process would
/// then stay, with its socket already gone. Anything still running after a short wait is left to
/// end with the process.
pub fn shutdown_daemon_runtime(runtime: Runtime) {
    let started = Instant::now();
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    // The runtime does not say whether it gave up, only the time taken does.
    if started.elapsed() >= RUNTIME_SHUTDOWN_TIMEOUT {
        tracing::warn!("exiting with blocking work still running");
    }
}

/// Keeps the daemon alive through `SIGHUP` when no standard stream is a terminal.
///
/// A terminal closing may signal every process still attached to it, including a background
/// daemon. A daemon run by hand in a terminal keeps the default and stops. A handler is used
/// rather than ignoring the signal, so that programs started by the daemon get the default back.
/// Must be called from within a Tokio runtime. Does nothing outside Unix.
fn survive_hangup_when_detached() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if std::io::stdin().is_terminal()
            || std::io::stdout().is_terminal()
            || std::io::stderr().is_terminal()
        {
            return;
        }
        // The handler stays installed for the life of the process after the stream is dropped.
        if let Err(err) = signal(SignalKind::hangup()) {
            tracing::warn!(error = %err, "failed to handle SIGHUP");
        }
    }
}

/// Waits for `Ctrl+C` (or `SIGTERM` on Unix) and signals graceful daemon shutdown on `shutdown_tx`.
async fn wait_for_termination_signal(shutdown_tx: oneshot::Sender<()>) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let sigterm = signal(SignalKind::terminate()).ok();
        let ctrl_c = tokio::signal::ctrl_c();
        match sigterm {
            Some(mut term) => {
                tokio::select! {
                    _ = ctrl_c => {}
                    _ = term.recv() => {}
                }
            }
            None => {
                let _ = ctrl_c.await;
            }
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }

    let _ = shutdown_tx.send(());
}

#[cfg(test)]
mod tests {
    use super::*;
    use termoth_protocol::FindMatch;
    use termoth_vt::{
        CellRun, CellStyle, CursorSnapshot, DirtyRow, KittyDelta, RenderColors, RenderDirtyKind,
        SemanticKind,
    };

    #[test]
    fn scroll_position_travels_past_the_frame_older_peers_know() -> Result<(), DaemonError> {
        let mut frame = RenderFrameDelta {
            cols: 80,
            rows: 24,
            dirty: RenderDirtyKind::Full,
            synchronized_output: false,
            active_screen_alt: false,
            cursor: CursorSnapshot::default(),
            colors: RenderColors::default(),
            dirty_rows: Vec::new(),
            kitty: KittyDelta::default(),
            scroll: None,
            exit_codes: Vec::new(),
            find: None,
        };
        // What an older daemon sends.
        let old = postcard::to_allocvec(&frame)?;
        assert_eq!(decode_render_delta(&old)?, frame);

        frame.scroll = Some(ScrollPosition {
            offset_from_bottom: 3,
            total_rows: 100,
        });
        frame.exit_codes.push(PromptExitCode { row: 2, code: 1 });
        frame.find = Some(FindMatch {
            index: 1,
            row: 40,
            col: 2,
            end_row: 40,
            end_col: 5,
        });
        let run = |cells| CellRun {
            start_col: 0,
            cell_span: 2,
            text: "ab".to_owned(),
            style: CellStyle::default(),
            hyperlink: None,
            semantic: SemanticKind::Output,
            selected: false,
            cells,
        };
        frame.dirty_rows.push(DirtyRow {
            viewport_y: 0,
            row_id: [1, 1],
            soft_wrapped: false,
            wrap_continuation: false,
            semantic_prompt: None,
            runs: vec![run(RunCells::Narrow), run(RunCells::Cluster)],
        });
        let new = encode_render_delta(&frame)?;
        assert_eq!(decode_render_delta(&new)?, frame);
        // What an older client does with it.
        let read_by_old: RenderFrameDelta = postcard::from_bytes(&new)?;
        assert_eq!(read_by_old.scroll, None);
        Ok(())
    }
}
