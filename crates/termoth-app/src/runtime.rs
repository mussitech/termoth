mod dismiss;
mod find;
mod presence;

pub use dismiss::{DismissRun, DismissStop, DismissSupportAnswer};
pub use find::{FindReply, FindRequest};
pub use presence::{Apps, Look};

use std::collections::btree_map::Entry as BTreeEntry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use gpui::Global;
use termoth_daemon::{
    AttachedPane, DaemonClient, DaemonConfig, DaemonError, DaemonEvent, DaemonEventStream,
    DaemonIdentity, DaemonServer, PANE_START_LATE, PANE_START_LIMIT, PANE_START_STUCK,
    detached_daemon_command, sanitize_ipc_error_message,
};
use termoth_protocol::{
    AgentReport, ApprovalDecision, ApprovalDecisionRecord, ApprovalId, ApprovalLevel,
    ApprovalRequest, HookEventCursor, HookEventNotice, HookHistory, HookHistoryEntry,
    HookHistoryQuery, MAX_HOOK_EVENTS, MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES,
    MTHOP_FORGET_MIN_MINOR, MTHOP_RESUME_MIN_MINOR, MouseButton, MouseInput, MthopBusState,
    MthopForgetRequest, MthopForgetResult, MthopPeerLocation, MthopPeerSummary, MthopQuota,
    MthopResumeOutcome, MthopResumeRefusal, MthopResumeRequest, MthopSessionAccount, PaneId,
    PanePidInfo, PaneStatus, PaneStatusUpdate, PaneSummary, PaneWait, PendingAskSummary, ScrollTo,
    SpawnPaneRequest, TerminalSize, TimelineEventSummary,
};
use termoth_redact::Redactor;
use termoth_ui::layout::ProjectId;
use termoth_ui::{SplitAxis, encode_paste_bytes};
use termoth_vt::{KeyModeState, RenderFrameDelta};
use thiserror::Error;
use tokio::runtime::{Builder as TokioRuntimeBuilder, Handle as TokioHandle, Runtime};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::app_model::WindowKey;

use crate::before_save::Before;
use crate::chrome::REDACTOR_UNAVAILABLE_PLACEHOLDER;
use crate::control_plane_state::{
    DEFAULT_HOOK_EVENTS_LIMIT, DEFAULT_TIMELINE_LIMIT, HistoryCut, HookHistoryUpdate, PeerPlace,
    ResolutionFeedbackKind,
};
use crate::daemon_settings::{DaemonSettingsChoice, DaemonSettingsCommand};
use crate::exact_view::{ExactReply, ExactTarget};
use crate::quote_paths::dropped_paths;
use crate::settings_link::SettingsLink;
use crate::state_persist::LayoutWrite;
use crate::workspace_view::unix_now_ms;

const UI_EVENT_QUEUE_CAPACITY: usize = 256;
const FAST_INPUT_QUEUE_CAPACITY: usize = 512;
const MAX_PENDING_ACK_PANES: usize = 1024;
const MAX_PENDING_RESIZES: usize = 1024;
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(90);
/// Extended settle window used during macOS native Fullscreen Space animations (~500 ms with
/// pauses exceeding 90 ms between resize frames) so shells receive one settled `SIGWINCH`
/// instead of intermediate mid-animation reflows.
const FULLSCREEN_RESIZE_SETTLE: Duration = Duration::from_millis(480);
/// Settle window holding intermediate PTY resizes while the fluid critically damped spring
/// sidebar drawer (`~200ms` perceived glide, `~270ms` full settle to `epsilon = 0.002`) glides
/// open or closed so shells receive a single clean post-settle `SIGWINCH`.
pub const SIDEBAR_TOGGLE_RESIZE_SETTLE: Duration = Duration::from_millis(300);
/// Upper bound on any animated resize hold so callers can never overflow `Instant` arithmetic
/// or indefinitely freeze PTY resize delivery.
const MAX_RESIZE_HOLD: Duration = Duration::from_secs(2);
const SIBLING_CONNECT_ATTEMPTS: usize = 20;
const SIBLING_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(50);
const OWNER_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest a start waits for a daemon that is ending: its terminals get a grace period and its
/// database a moment to close.
const ENDING_DAEMON_TIMEOUT: Duration = Duration::from_secs(30);
const OWNER_RETRY_DELAY: Duration = Duration::from_millis(100);
const EMBEDDED_CONNECT_ATTEMPTS: usize = 10;
const EMBEDDED_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(20);
/// Pause before each look for a daemon after a lost connection, doubling up to the maximum.
const WAIT_FIRST_DELAY: Duration = Duration::from_secs(1);
const WAIT_MAX_DELAY: Duration = Duration::from_secs(4);
/// Looks in a row at a daemon that answers but cannot be used before waiting stops.
const WAIT_UNUSABLE_LIMIT: u32 = 3;
const EMBEDDED_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const RPC_TIMEOUT: Duration = Duration::from_secs(15);
/// The daemon runs programs to forget sessions, which can take most of a minute.
const FORGET_TIMEOUT: Duration = Duration::from_secs(90);

/// How a request to forget sessions ended.
#[derive(Clone, PartialEq, Eq)]
pub enum MthopForgetReply {
    /// One result per session.
    Answered(Vec<MthopForgetResult>),
    /// The daemon is too old.
    Unsupported,
    TooManySessions,
    TooManyPending,
    NoAnswer,
    /// A sanitised reason.
    Failed(String),
}

impl fmt::Debug for MthopForgetReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answered(results) => f.debug_tuple("Answered").field(results).finish(),
            Self::Unsupported => f.write_str("Unsupported"),
            Self::TooManySessions => f.write_str("TooManySessions"),
            Self::TooManyPending => f.write_str("TooManyPending"),
            Self::NoAnswer => f.write_str("NoAnswer"),
            Self::Failed(reason) => f
                .debug_struct("Failed")
                .field("reason_len", &reason.len())
                .finish(),
        }
    }
}

const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest wait for a daemon that acknowledged `Shutdown` to stop listening.
/// Above the daemon's own shutdown limits: connection drain, pane close and store close.
const DAEMON_EXIT_TIMEOUT: Duration = Duration::from_secs(30);
const DAEMON_EXIT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);
const DAEMON_EXIT_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Shown when a connected daemon does not say who it is or what it runs.
pub const DAEMON_STATE_UNREADABLE: &str =
    "Could not read the daemon's state. Reconnect to try again.";
/// Shown when the daemon could not be asked to stop.
pub const RESTART_DAEMON_FAILED: &str =
    "Could not restart the daemon. Run `termoth ctl shutdown`, then Reconnect.";
const CONTROL_PLANE_REFRESH_MIN_INTERVAL: Duration = Duration::from_millis(150);
const CONTROL_PLANE_ACTIVE_POLL_INTERVAL: Duration = Duration::from_secs(5);
const CONTROL_PLANE_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(15);
const MAX_CONTROL_PLANE_REASON_BYTES: usize = 256;
const REDACTOR_UNAVAILABLE_REASON: &str = "[redactor unavailable]";

/// Errors encountered while initializing the dedicated Tokio background runtime.
#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("failed to initialize Tokio runtime: {0}")]
    Init(#[from] io::Error),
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
            if TokioHandle::try_current().is_err() {
                runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
            } else {
                runtime.shutdown_background();
            }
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
    /// Empty shell reopening one terminal of a saved tab, in `fallback` when its own folder is
    /// gone. The layout file knows it by `tag`.
    Recall { fallback: PathBuf, tag: u64 },
    /// Fresh shell in the place of a terminal that ended before it could be attached to.
    Reopen { dead: PaneId, fallback: PathBuf },
}

impl SpawnPurpose {
    fn fallback(&self) -> Option<&Path> {
        match self {
            Self::Recall { fallback, .. } | Self::Reopen { fallback, .. } => Some(fallback),
            _ => None,
        }
    }
}

/// A folder on a dead mount counts as gone rather than holding the terminals behind it.
async fn folder_exists(path: String) -> bool {
    let look = tokio::task::spawn_blocking(move || std::path::Path::new(&path).is_dir());
    matches!(
        tokio::time::timeout(Duration::from_secs(2), look).await,
        Ok(Ok(true))
    )
}

/// What the footer and About call a daemon whose version the app cannot read.
pub const DAEMON_VERSION_UNKNOWN: &str = "Daemon version unknown";

/// How the connected daemon's build compares with this app's.
///
/// Only the package version is compared: two builds sharing one version number look equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonBuild {
    /// Same version, including the in-process embedded daemon.
    Current,
    /// A daemon that reports no usable version.
    Unknown,
    /// Holds the daemon's version.
    Older(String),
    /// Holds the daemon's version.
    Newer(String),
}

impl DaemonBuild {
    #[must_use]
    pub fn compare(reported: Option<&str>, app: &str) -> Self {
        let Some(version) = reported else {
            return Self::Unknown;
        };
        if version == app {
            return Self::Current;
        }
        match (version_key(version), version_key(app)) {
            (Some(daemon), Some(app)) => match daemon.cmp(&app) {
                std::cmp::Ordering::Less => Self::Older(version.to_owned()),
                std::cmp::Ordering::Greater => Self::Newer(version.to_owned()),
                // Only build metadata differs, which has no order: nothing to offer.
                std::cmp::Ordering::Equal => Self::Current,
            },
            _ => Self::Unknown,
        }
    }

    /// A newer daemon is left alone: an older one may refuse its database.
    #[must_use]
    pub fn offers_restart(&self) -> bool {
        matches!(self, Self::Unknown | Self::Older(_))
    }
}

/// A SemVer pre-release identifier; numbers order below text.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PreRelease<'a> {
    Numeric(u64),
    Text(&'a str),
}

/// SemVer precedence: the core, then release above pre-release, then the identifiers.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct VersionKey<'a> {
    core: [u64; 3],
    release: bool,
    pre: Vec<PreRelease<'a>>,
}

fn numeric_identifier(raw: &str) -> Option<u64> {
    let canonical = raw == "0" || !raw.starts_with('0');
    (canonical && raw.bytes().all(|b| b.is_ascii_digit()))
        .then(|| raw.parse().ok())
        .flatten()
}

fn version_key(version: &str) -> Option<VersionKey<'_>> {
    let version = version.split('+').next()?;
    let (core, pre) = match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    };
    let mut parts = core.split('.').map(numeric_identifier);
    let core = [parts.next()??, parts.next()??, parts.next()??];
    if parts.next().is_some() {
        return None;
    }
    let release = pre.is_none();
    let mut identifiers = Vec::new();
    for raw in pre.into_iter().flat_map(|pre| pre.split('.')) {
        if raw.is_empty() {
            return None;
        }
        identifiers.push(if raw.bytes().all(|b| b.is_ascii_digit()) {
            PreRelease::Numeric(numeric_identifier(raw)?)
        } else {
            PreRelease::Text(raw)
        });
    }
    Some(VersionKey {
        core,
        release,
        pre: identifiers,
    })
}

/// Which daemon a set of pane ids belongs to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DaemonStamp {
    pub instance_id: Option<u64>,
    /// Process id, kept only for a daemon that reports no instance id.
    pub pid: Option<u32>,
    /// Read from a layout file written before daemons were recorded in it.
    pub old_format: bool,
}

/// Whether pane ids held for `layout` still name the same terminals on the connected daemon.
///
/// Pane ids restart at 1 in every daemon. Daemons too old to report an instance are the same one
/// only when both process ids are known and equal, and never after a restart this app asked for.
///
/// A file in the old format names no daemon at all. It is trusted once against a daemon without
/// an instance id, so that upgrading the app does not drop the tabs; the next save records the
/// daemon. A daemon with an instance id is newer than the one that wrote such a file.
#[must_use]
pub fn same_daemon(layout: DaemonStamp, connected: DaemonStamp, restarted: bool) -> bool {
    !restarted
        && match (layout.instance_id, connected.instance_id) {
            (None, None) => {
                layout.old_format
                    || matches!((layout.pid, connected.pid), (Some(a), Some(b)) if a == b)
            }
            (a, b) => a == b,
        }
}

/// Whether `now` is provably not the daemon `old`. An unknown identity proves nothing.
fn is_other_daemon(old: DaemonStamp, now: DaemonStamp) -> bool {
    old.instance_id != now.instance_id || matches!((old.pid, now.pid), (Some(a), Some(b)) if a != b)
}

/// What is known of the pane a resume named.
#[derive(Debug, Clone)]
pub enum ResumedPane {
    Listed(PaneSummary),
    /// The daemon listed its panes and this one is not among them.
    Gone,
    /// No pane was named, or the list failed: nothing is known.
    Unlisted,
    /// The request ended with the connection.
    Lost,
}

/// Events bridged from Tokio `termoth-daemon` tasks back onto the GPUI foreground thread.
pub enum DaemonUiEvent {
    /// Connected to `termothd` (external or in-process) with the current live pane list.
    Connected {
        existing_panes: Vec<PaneSummary>,
        /// Which of them were opened with a tag.
        pane_tags: Vec<(PaneId, u64)>,
        embedded: bool,
        daemon_build: DaemonBuild,
        daemon: DaemonStamp,
        /// A restart this app asked for stopped the previous daemon.
        restarted: bool,
        connection_generation: u64,
    },
    /// Initial or manual connection attempt failed.
    ConnectionFailed {
        connection_generation: u64,
        message: String,
        /// Waiting for a daemon may heal this: see [`DaemonBridge::wait_for_daemon`].
        retry: bool,
    },
    /// Reply to [`DaemonBridge::read_agent_reports`].
    AgentReports {
        reports: Vec<AgentReport>,
        /// Empty from a daemon too old to say when a wait began.
        waits: Vec<PaneWait>,
        connection_generation: u64,
    },
    /// The daemon answered, or was given up on, about the approval level.
    ApprovalLevelSent,
    /// Active IPC connection closed.
    Disconnected { connection_generation: u64 },
    /// Reply to [`DaemonBridge::find_in_pane`].
    Find {
        ticket: u64,
        reply: FindReply,
        connection_generation: u64,
    },
    /// Response to an explicit `list_panes` refresh.
    PaneList {
        panes: Vec<PaneSummary>,
        /// Which of them were opened with a tag.
        pane_tags: Vec<(PaneId, u64)>,
        /// When the list was asked for: a terminal opened later may be missing.
        asked_at: Instant,
        connection_generation: u64,
    },
    /// Response to a `list_pane_pids` telemetry refresh mapping live panes to shell PIDs.
    PanePids {
        daemon_pid: u32,
        panes: Vec<PanePidInfo>,
        connection_generation: u64,
    },
    /// A [`SpawnPurpose::Recall`] shell did not start.
    RecallFailed { connection_generation: u64 },
    /// A terminal to attach to has ended meanwhile.
    PaneGone {
        pane_id: PaneId,
        connection_generation: u64,
    },
    /// A newly spawned pane is ready to be placed in the workspace and attached.
    PaneSpawned {
        pane_id: PaneId,
        purpose: SpawnPurpose,
        /// The window that asked for it.
        asker: WindowKey,
        initial_size: TerminalSize,
        initial_cwd: Option<PathBuf>,
        connection_generation: u64,
    },
    /// Pane attachment succeeded with an authoritative full viewport snapshot.
    PaneAttached {
        attached: Box<AttachedPane>,
        connection_generation: u64,
    },
    /// Incremental VSync-paced viewport delta from `termothd`.
    RenderDelta {
        pane_id: PaneId,
        seq: u64,
        delta: Box<RenderFrameDelta>,
        connection_generation: u64,
    },
    /// Updated keyboard mode flags synced into the local 0-RTT [`termoth_vt::KeyEncoder`].
    KeyModeChanged {
        pane_id: PaneId,
        key_mode: KeyModeState,
        connection_generation: u64,
    },
    /// Pane status, title, working directory, or exit code update.
    PaneStatusUpdate {
        update: PaneStatusUpdate,
        connection_generation: u64,
    },
    /// Pane process exited or was closed.
    PaneClosed {
        pane_id: PaneId,
        exit_code: Option<i32>,
        connection_generation: u64,
    },
    /// Pending approval request emitted by `termothd`, stamped with a per-connection sequence.
    ApprovalRequest {
        request: ApprovalRequest,
        event_seq: u64,
        connection_generation: u64,
    },
    /// Approval resolution outcome emitted by `termothd`, stamped with a per-connection sequence.
    ApprovalResolved {
        approval_id: ApprovalId,
        applied: bool,
        reason: Option<String>,
        event_seq: u64,
        connection_generation: u64,
    },
    /// A program asked to put `text` on the clipboard.
    ClipboardWrite {
        pane_id: PaneId,
        text: String,
        connection_generation: u64,
    },
    /// Files of a drop whose names could not be typed safely, and the program in front, if
    /// known.
    DropLeftOut {
        left_out: usize,
        total: usize,
        program: Option<String>,
    },
    /// Answers [`DaemonBridge::copy_pane_text`]: the text, and whether older text was left
    /// out. `Ok(None)` from a daemon too old to read it.
    PaneText {
        pane_id: PaneId,
        outcome: Result<Option<(String, bool)>, ()>,
        connection_generation: u64,
    },
    /// External or shell-integration hook event notice.
    HookEventNotice {
        notice: HookEventNotice,
        connection_generation: u64,
    },
    /// Authoritative pending-asks snapshot (P0..P3) returned by `termothd` alongside the
    /// per-connection `snapshot_seq` sampled right before issuing `list_pending_asks`.
    PendingAsksSnapshot {
        asks: Vec<PendingAskSummary>,
        snapshot_seq: u64,
        connection_generation: u64,
    },
    /// Authoritative discovered `mthop` peers snapshot returned by `termothd`.
    MthopPeersSnapshot {
        peers: Vec<MthopPeerSummary>,
        /// By index of `peers`; empty from a daemon too old to place them.
        places: Vec<PeerPlace>,
        accounts: Vec<MthopSessionAccount>,
        can_forget: bool,
        /// Asked only when `peers` is empty; `None` from an older daemon.
        bus: Option<MthopBusState>,
        /// The moment before the peers were read.
        read_ms: u64,
        connection_generation: u64,
    },
    /// The answer to [`DaemonBridge::forget_mthop_sessions`].
    MthopForgetFinished { reply: MthopForgetReply },
    /// The answer to [`DaemonBridge::resume_mthop_session`]; the error is sanitised.
    MthopResumeFinished {
        outcome: Result<MthopResumeOutcome, String>,
        /// What is known of the pane the outcome names.
        pane: ResumedPane,
        connection_generation: u64,
    },
    /// The resume is taking long; [`DaemonUiEvent::MthopResumeFinished`] still follows.
    MthopResumeSlow { connection_generation: u64 },
    /// The answer to [`DaemonBridge::read_mthop_quota`]; `None` from a daemon too old to say,
    /// and the error is sanitised.
    MthopQuotaRead {
        quota: Result<Option<MthopQuota>, String>,
        connection_generation: u64,
    },
    /// Authoritative redacted timeline snapshot returned by `termothd`.
    TimelineSnapshot {
        pane_id: Option<PaneId>,
        events: Vec<TimelineEventSummary>,
        connection_generation: u64,
    },
    /// Persisted hook history returned by `termothd`: all of it, or what is new.
    HookHistorySnapshot {
        update: HookHistoryUpdate,
        /// Who decided the approvals among the events.
        decisions: Vec<ApprovalDecisionRecord>,
        connection_generation: u64,
    },
    /// The hook history could not be listed. The next poll tries again.
    HookEventsFailed { connection_generation: u64 },
    /// Outcome of a client-initiated CAS `resolve_approval` RPC.
    ApprovalResolutionOutcome {
        approval_id: ApprovalId,
        kind: ResolutionFeedbackKind,
        reason: Option<String>,
        event_seq: Option<u64>,
        connection_generation: u64,
    },
    /// Answer to [`DaemonBridge::request_exact_command`].
    ExactCommand {
        target: ExactTarget,
        reply: ExactReply,
    },
    /// Non-fatal daemon RPC or decode error.
    Error {
        context: &'static str,
        message: String,
        /// Fixed text for a known error kind, safe to show.
        reason: Option<&'static str>,
        /// The window whose request failed, when one window asked.
        asker: Option<WindowKey>,
    },
}

impl fmt::Debug for DaemonUiEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApprovalLevelSent => f.write_str("ApprovalLevelSent"),
            Self::Connected {
                existing_panes,
                embedded,
                daemon_build,
                restarted,
                connection_generation,
                ..
            } => f
                .debug_struct("Connected")
                .field("existing_panes", &existing_panes.len())
                .field("embedded", embedded)
                .field("daemon_build", daemon_build)
                .field("restarted", restarted)
                .field("connection_generation", connection_generation)
                .finish(),
            Self::ConnectionFailed {
                connection_generation,
                message,
                retry,
            } => f
                .debug_struct("ConnectionFailed")
                .field("connection_generation", connection_generation)
                .field("message_len", &message.len())
                .field("retry", retry)
                .finish(),
            Self::Disconnected {
                connection_generation,
            } => f
                .debug_struct("Disconnected")
                .field("connection_generation", connection_generation)
                .finish(),
            Self::Find { ticket, reply, .. } => f
                .debug_struct("Find")
                .field("ticket", ticket)
                .field("reply", reply)
                .finish(),
            Self::AgentReports { reports, .. } => f
                .debug_struct("AgentReports")
                .field("reports", &reports.len())
                .finish(),
            Self::PaneList { panes, .. } => f
                .debug_struct("PaneList")
                .field("count", &panes.len())
                .finish(),
            Self::PanePids {
                daemon_pid, panes, ..
            } => f
                .debug_struct("PanePids")
                .field("daemon_pid", daemon_pid)
                .field("count", &panes.len())
                .finish(),
            Self::PaneSpawned {
                pane_id,
                purpose,
                initial_size,
                ..
            } => f
                .debug_struct("PaneSpawned")
                .field("pane_id", pane_id)
                .field("purpose", purpose)
                .field("initial_size", initial_size)
                .finish(),
            Self::PaneGone { pane_id, .. } => f
                .debug_struct("PaneGone")
                .field("pane_id", pane_id)
                .finish(),
            Self::PaneAttached { attached, .. } => f
                .debug_struct("PaneAttached")
                .field("pane_id", &attached.pane_id)
                .field("seq", &attached.seq)
                .finish(),
            Self::RenderDelta { pane_id, seq, .. } => f
                .debug_struct("RenderDelta")
                .field("pane_id", pane_id)
                .field("seq", seq)
                .finish(),
            Self::KeyModeChanged {
                pane_id, key_mode, ..
            } => f
                .debug_struct("KeyModeChanged")
                .field("pane_id", pane_id)
                .field("key_mode", key_mode)
                .finish(),
            Self::PaneStatusUpdate { update, .. } => f
                .debug_struct("PaneStatusUpdate")
                .field("pane_id", &update.pane_id)
                .field("status", &update.status)
                .field("has_title", &update.title.is_some())
                .field("has_cwd", &update.cwd.is_some())
                .finish(),
            Self::PaneClosed {
                pane_id, exit_code, ..
            } => f
                .debug_struct("PaneClosed")
                .field("pane_id", pane_id)
                .field("exit_code", exit_code)
                .finish(),
            Self::ApprovalRequest {
                request,
                event_seq,
                connection_generation,
            } => f
                .debug_struct("ApprovalRequest")
                .field("request", request)
                .field("event_seq", event_seq)
                .field("connection_generation", connection_generation)
                .finish(),
            Self::ApprovalResolved {
                approval_id,
                applied,
                reason,
                event_seq,
                connection_generation,
            } => f
                .debug_struct("ApprovalResolved")
                .field("approval_id", approval_id)
                .field("applied", applied)
                .field("reason_len", &reason.as_ref().map(String::len))
                .field("event_seq", event_seq)
                .field("connection_generation", connection_generation)
                .finish(),
            Self::ClipboardWrite { pane_id, text, .. } => f
                .debug_struct("ClipboardWrite")
                .field("pane_id", pane_id)
                .field("bytes", &text.len())
                .finish(),
            Self::DropLeftOut {
                left_out, total, ..
            } => f
                .debug_struct("DropLeftOut")
                .field("left_out", left_out)
                .field("total", total)
                .finish(),
            Self::PaneText { pane_id, .. } => f
                .debug_struct("PaneText")
                .field("pane_id", pane_id)
                .finish_non_exhaustive(),
            Self::HookEventNotice {
                notice,
                connection_generation,
            } => f
                .debug_struct("HookEventNotice")
                .field("notice", notice)
                .field("connection_generation", connection_generation)
                .finish(),
            Self::PendingAsksSnapshot {
                asks,
                snapshot_seq,
                connection_generation,
            } => f
                .debug_struct("PendingAsksSnapshot")
                .field("count", &asks.len())
                .field("snapshot_seq", snapshot_seq)
                .field("connection_generation", connection_generation)
                .finish(),
            Self::RecallFailed {
                connection_generation,
            } => f
                .debug_struct("RecallFailed")
                .field("connection_generation", connection_generation)
                .finish(),
            Self::MthopResumeSlow {
                connection_generation,
            } => f
                .debug_struct("MthopResumeSlow")
                .field("connection_generation", connection_generation)
                .finish(),
            Self::MthopQuotaRead { .. } => f.debug_struct("MthopQuotaRead").finish_non_exhaustive(),
            Self::MthopResumeFinished { outcome, .. } => f
                .debug_struct("MthopResumeFinished")
                .field("outcome", &outcome.as_ref().map_err(String::len))
                .finish(),
            Self::MthopForgetFinished { reply } => f
                .debug_struct("MthopForgetFinished")
                .field("reply", reply)
                .finish(),
            Self::MthopPeersSnapshot {
                peers,
                bus,
                connection_generation,
                ..
            } => f
                .debug_struct("MthopPeersSnapshot")
                .field("count", &peers.len())
                .field("bus", bus)
                .field("connection_generation", connection_generation)
                .finish(),
            Self::TimelineSnapshot {
                pane_id,
                events,
                connection_generation,
            } => f
                .debug_struct("TimelineSnapshot")
                .field("pane_id", pane_id)
                .field("count", &events.len())
                .field("connection_generation", connection_generation)
                .finish(),
            Self::HookHistorySnapshot {
                update,
                connection_generation,
                ..
            } => f
                .debug_struct("HookHistorySnapshot")
                .field("update", update)
                .field("connection_generation", connection_generation)
                .finish(),
            Self::HookEventsFailed {
                connection_generation,
            } => f
                .debug_struct("HookEventsFailed")
                .field("connection_generation", connection_generation)
                .finish(),
            Self::ExactCommand { target, reply } => f
                .debug_struct("ExactCommand")
                .field("target", target)
                .field("reply", reply)
                .finish(),
            Self::ApprovalResolutionOutcome {
                approval_id,
                kind,
                reason,
                event_seq,
                connection_generation,
            } => f
                .debug_struct("ApprovalResolutionOutcome")
                .field("approval_id", approval_id)
                .field("kind", kind)
                .field("reason_len", &reason.as_ref().map(String::len))
                .field("event_seq", event_seq)
                .field("connection_generation", connection_generation)
                .finish(),
            Self::Error {
                context, message, ..
            } => f
                .debug_struct("Error")
                .field("context", context)
                .field("message_len", &message.len())
                .finish(),
        }
    }
}

struct InputCommand {
    pane_id: PaneId,
    action: InputAction,
}

/// One lane for both, so that input typed after a scroll returns the pane to the bottom.
enum InputAction {
    Bytes(Vec<u8>),
    Scroll(ScrollTo),
    Mouse(MouseInput),
    Clear,
    /// Dropped files: their line is written once the daemon has said who reads it.
    Drop {
        paths: Vec<PathBuf>,
        bracketed: bool,
        /// The app sees an agent in the terminal.
        agent: bool,
    },
}

/// Lossless coalescing queue for VSync `FrameAck(pane_id, seq)` signals, isolated from the
/// drop-on-full terminal input queue so paste/scroll bursts can never drop a `FrameAck` and
/// wedge `PaneActor.in_flight_seq`.
#[derive(Default)]
struct PendingFrameAcks {
    by_pane: StdMutex<BTreeMap<PaneId, u64>>,
    notify: Notify,
}

impl PendingFrameAcks {
    fn record(&self, pane_id: PaneId, seq: u64) {
        {
            let mut map = self
                .by_pane
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let len = map.len();
            match map.entry(pane_id) {
                BTreeEntry::Occupied(mut occupied) => {
                    if seq > *occupied.get() {
                        occupied.insert(seq);
                    }
                }
                BTreeEntry::Vacant(vacant) => {
                    if len < MAX_PENDING_ACK_PANES {
                        vacant.insert(seq);
                    }
                }
            }
        }
        self.notify.notify_one();
    }

    fn take_all(&self) -> Vec<(PaneId, u64)> {
        let mut map = self
            .by_pane
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *map).into_iter().collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingResizeEntry {
    size: TerminalSize,
    deadline: tokio::time::Instant,
}

#[derive(Default)]
struct PendingResizesInner {
    by_pane: BTreeMap<PaneId, PendingResizeEntry>,
    hold_until: Option<tokio::time::Instant>,
}

/// Serialized trailing-edge coalescing queue for `ResizePane` RPCs.
///
/// First-reported pane geometry (`immediate = true`) flushes with zero delay so newly spawned
/// or reattached shells start at the live grid size immediately; subsequent interactive resizes
/// coalesce behind a trailing-edge [`RESIZE_DEBOUNCE`] window (extended to
/// [`FULLSCREEN_RESIZE_SETTLE`] across macOS fullscreen Space transitions) so smooth window
/// animations and split drags emit a single settled `SIGWINCH` in strict order.
#[derive(Default)]
struct PendingResizes {
    inner: StdMutex<PendingResizesInner>,
    notify: Notify,
}

impl PendingResizes {
    fn record(&self, pane_id: PaneId, size: TerminalSize, immediate: bool) {
        self.record_at(
            pane_id,
            size,
            immediate,
            tokio::time::Instant::from_std(std::time::Instant::now()),
        );
    }

    fn extend_settle(&self, duration: Duration) {
        self.extend_settle_at(
            duration,
            tokio::time::Instant::from_std(std::time::Instant::now()),
        );
    }

    fn extend_settle_at(&self, duration: Duration, now: tokio::time::Instant) {
        let Some(target) = now.checked_add(duration.min(MAX_RESIZE_HOLD)) else {
            return;
        };
        let shifted_existing = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let effective = state
                .hold_until
                .map_or(target, |existing| existing.max(target));
            state.hold_until = Some(effective);
            let mut shifted = false;
            for entry in state.by_pane.values_mut() {
                if entry.deadline > now && entry.deadline < effective {
                    entry.deadline = effective;
                    shifted = true;
                }
            }
            shifted
        };
        if shifted_existing {
            self.notify.notify_one();
        }
    }

    fn record_at(
        &self,
        pane_id: PaneId,
        size: TerminalSize,
        immediate: bool,
        now: tokio::time::Instant,
    ) {
        {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let new_deadline = if immediate {
                now
            } else {
                let base = now + RESIZE_DEBOUNCE;
                match state.hold_until {
                    Some(hold) if hold > now => base.max(hold),
                    _ => base,
                }
            };
            let len = state.by_pane.len();
            match state.by_pane.entry(pane_id) {
                BTreeEntry::Occupied(mut occupied) => {
                    let existing = occupied.get_mut();
                    existing.size = size;
                    existing.deadline = if existing.deadline <= now {
                        existing.deadline.min(new_deadline)
                    } else {
                        new_deadline
                    };
                }
                BTreeEntry::Vacant(vacant) => {
                    if len < MAX_PENDING_RESIZES {
                        vacant.insert(PendingResizeEntry {
                            size,
                            deadline: new_deadline,
                        });
                    }
                }
            }
        }
        self.notify.notify_one();
    }

    fn cancel_pane(&self, pane_id: PaneId) {
        let removed = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.by_pane.remove(&pane_id).is_some()
        };
        if removed {
            self.notify.notify_one();
        }
    }

    fn take_ready(&self) -> (Vec<(PaneId, TerminalSize)>, Option<tokio::time::Instant>) {
        self.take_ready_at(tokio::time::Instant::from_std(std::time::Instant::now()))
    }

    fn take_ready_at(
        &self,
        now: tokio::time::Instant,
    ) -> (Vec<(PaneId, TerminalSize)>, Option<tokio::time::Instant>) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.hold_until.is_some_and(|hold| hold <= now) {
            state.hold_until = None;
        }
        let mut ready = Vec::new();
        let mut next_deadline: Option<tokio::time::Instant> = None;
        state.by_pane.retain(|&pane_id, entry| {
            if entry.deadline <= now {
                ready.push((pane_id, entry.size));
                false
            } else {
                next_deadline = Some(match next_deadline {
                    Some(cur) => cur.min(entry.deadline),
                    None => entry.deadline,
                });
                true
            }
        });
        (ready, next_deadline)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ControlPlaneRefreshMask {
    asks: bool,
    peers: bool,
    timeline: bool,
    hooks: bool,
    /// List the whole hook history again instead of what is new.
    hooks_reload: bool,
}

impl ControlPlaneRefreshMask {
    const ALL: Self = Self {
        asks: true,
        peers: true,
        timeline: true,
        hooks: true,
        hooks_reload: false,
    };

    const INITIAL_IDLE: Self = Self {
        asks: true,
        peers: true,
        timeline: true,
        hooks: false,
        hooks_reload: false,
    };

    const ASKS_ONLY: Self = Self {
        asks: true,
        peers: false,
        timeline: false,
        hooks: false,
        hooks_reload: false,
    };

    const PEERS_ONLY: Self = Self {
        asks: false,
        peers: true,
        timeline: false,
        hooks: false,
        hooks_reload: false,
    };

    const TIMELINE_ONLY: Self = Self {
        asks: false,
        peers: false,
        timeline: true,
        hooks: false,
        hooks_reload: false,
    };

    const TIMELINE_AND_HOOKS: Self = Self {
        asks: false,
        peers: false,
        timeline: true,
        hooks: true,
        hooks_reload: false,
    };

    const ASKS_AND_PEERS: Self = Self {
        asks: true,
        peers: true,
        timeline: false,
        hooks: false,
        hooks_reload: false,
    };

    const ASKS_TIMELINE_AND_HOOKS: Self = Self {
        asks: true,
        peers: false,
        timeline: true,
        hooks: true,
        hooks_reload: false,
    };

    const ASKS_AND_TIMELINE: Self = Self {
        asks: true,
        peers: false,
        timeline: true,
        hooks: false,
        hooks_reload: false,
    };

    const fn is_empty(self) -> bool {
        !(self.asks || self.peers || self.timeline || self.hooks)
    }

    /// Whether a refresh of `self` reads every list that one of `other` does.
    const fn covers(self, other: Self) -> bool {
        (self.asks || !other.asks)
            && (self.peers || !other.peers)
            && (self.timeline || !other.timeline)
            && (self.hooks || !other.hooks)
    }

    fn merge(&mut self, other: Self) {
        self.asks |= other.asks;
        self.peers |= other.peers;
        self.timeline |= other.timeline;
        self.hooks |= other.hooks;
        self.hooks_reload |= other.hooks_reload;
    }
}

struct ControlPlaneRefreshInner {
    pending: ControlPlaneRefreshMask,
    timeline_pane: Option<PaneId>,
    timeline_limit: u32,
    hook_events_limit: Option<u32>,
    active: bool,
}

impl Default for ControlPlaneRefreshInner {
    fn default() -> Self {
        Self {
            pending: ControlPlaneRefreshMask::default(),
            timeline_pane: None,
            timeline_limit: DEFAULT_TIMELINE_LIMIT,
            hook_events_limit: Some(DEFAULT_HOOK_EVENTS_LIMIT),
            active: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlPlaneRefreshRequest {
    mask: ControlPlaneRefreshMask,
    timeline_pane: Option<PaneId>,
    timeline_limit: u32,
    hook_events_limit: Option<u32>,
    active: bool,
}

/// Coalesced, single-worker refresh coordinator for control-plane RPC snapshots.
///
/// Persists active-surface cadence and timeline filter settings on [`DaemonBridge`] across
/// reconnects while coalescing bursts of daemon push events and UI refresh requests into at most
/// one throttled refresh cycle per [`CONTROL_PLANE_REFRESH_MIN_INTERVAL`].
#[derive(Default)]
struct ControlPlaneRefreshState {
    inner: StdMutex<ControlPlaneRefreshInner>,
    notify: Notify,
}

impl ControlPlaneRefreshState {
    fn request(&self, mask: ControlPlaneRefreshMask) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.pending.merge(mask);
        }
        self.notify.notify_one();
    }

    fn request_initial_hydration(&self) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mask = if inner.active {
                ControlPlaneRefreshMask::ALL
            } else {
                ControlPlaneRefreshMask::INITIAL_IDLE
            };
            inner.pending.merge(mask);
        }
        self.notify.notify_one();
    }

    fn request_for_hook_notice(&self) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mask = if inner.active {
                ControlPlaneRefreshMask::TIMELINE_AND_HOOKS
            } else {
                ControlPlaneRefreshMask::TIMELINE_ONLY
            };
            inner.pending.merge(mask);
        }
        self.notify.notify_one();
    }

    fn request_all(&self, timeline_pane: Option<PaneId>) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.timeline_pane = timeline_pane;
            inner.pending.merge(ControlPlaneRefreshMask::ALL);
        }
        self.notify.notify_one();
    }

    fn request_timeline(&self, pane_id: Option<PaneId>, limit: u32) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.timeline_pane = pane_id;
            inner.timeline_limit = limit;
            inner.pending.timeline = true;
        }
        self.notify.notify_one();
    }

    fn request_hook_events(&self, limit: Option<u32>, reload: bool) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.hook_events_limit = limit;
            inner.pending.hooks = true;
            inner.pending.hooks_reload |= reload;
        }
        self.notify.notify_one();
    }

    fn set_active(&self, active: bool) {
        let changed = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if inner.active == active {
                false
            } else {
                inner.active = active;
                if active {
                    inner.pending.merge(ControlPlaneRefreshMask::ALL);
                }
                true
            }
        };
        if changed {
            self.notify.notify_one();
        }
    }

    fn reset_timeline_pane(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.timeline_pane = None;
    }

    fn take_pending(&self) -> ControlPlaneRefreshRequest {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mask = std::mem::take(&mut inner.pending);
        ControlPlaneRefreshRequest {
            mask,
            timeline_pane: inner.timeline_pane,
            timeline_limit: inner.timeline_limit,
            hook_events_limit: inner.hook_events_limit,
            active: inner.active,
        }
    }
}

/// When the periodic read is due. Only a refresh that reads all it asks for moves the deadline,
/// so that a stream of other requests cannot put it off.
struct PeriodicRead {
    read_at: tokio::time::Instant,
}

impl PeriodicRead {
    const fn mask(active: bool) -> ControlPlaneRefreshMask {
        if active {
            ControlPlaneRefreshMask::ALL
        } else {
            ControlPlaneRefreshMask::ASKS_ONLY
        }
    }

    fn deadline(&self, active: bool) -> tokio::time::Instant {
        self.read_at
            + if active {
                CONTROL_PLANE_ACTIVE_POLL_INTERVAL
            } else {
                CONTROL_PLANE_IDLE_POLL_INTERVAL
            }
    }

    fn add_if_due(&self, req: &mut ControlPlaneRefreshRequest, now: tokio::time::Instant) {
        if now >= self.deadline(req.active) {
            req.mask.merge(Self::mask(req.active));
        }
    }

    fn refreshed(&mut self, req: &ControlPlaneRefreshRequest, now: tokio::time::Instant) {
        if req.mask.covers(Self::mask(req.active)) {
            self.read_at = now;
        }
    }
}

#[derive(Default)]
struct ConnectionState {
    generation: u64,
    /// Latest generation whose `Connected` the UI has handled.
    accepted_generation: u64,
    /// A requested restart stopped a daemon and no `Connected` has reported it yet.
    daemon_stopped: bool,
    client: Option<Arc<DaemonClient>>,
    input_tx: Option<mpsc::Sender<InputCommand>>,
    /// Started by the first search of the connection.
    find_tx: Option<mpsc::UnboundedSender<FindRequest>>,
    /// The place in the lane of each release still to come, taken with its press.
    releases: Vec<(MouseButton, mpsc::OwnedPermit<InputCommand>)>,
    pending_acks: Option<Arc<PendingFrameAcks>>,
    pending_resizes: Option<Arc<PendingResizes>>,
    control_plane_event_seq: Option<Arc<AtomicU64>>,
    embedded_shutdown: Option<oneshot::Sender<()>>,
    embedded_task: Option<JoinHandle<()>>,
    pump_task: Option<JoinHandle<()>>,
    input_task: Option<JoinHandle<()>>,
    ack_task: Option<JoinHandle<()>>,
    resize_task: Option<JoinHandle<()>>,
    control_plane_task: Option<JoinHandle<()>>,
    /// Looks that ended with no usable daemon, over every wait.
    failed_looks: u64,
}

fn clear_active_connection(guard: &mut ConnectionState) {
    guard.client = None;
    guard.input_tx = None;
    guard.find_tx = None;
    guard.releases.clear();
    guard.pending_acks = None;
    guard.pending_resizes = None;
    guard.control_plane_event_seq = None;
    if let Some(input_task) = guard.input_task.take() {
        input_task.abort();
    }
    if let Some(ack_task) = guard.ack_task.take() {
        ack_task.abort();
    }
    if let Some(resize_task) = guard.resize_task.take() {
        resize_task.abort();
    }
    if let Some(control_plane_task) = guard.control_plane_task.take() {
        control_plane_task.abort();
    }
}

/// Non-blocking bridge between the GPUI UI thread and `termoth-daemon` running on Tokio.
///
/// Connects to an already-running `termothd`, spawns a verified sibling `termothd` binary when
/// available, or starts an in-process [`DaemonServer`] fallback on [`TokioRuntimeGlobal`] so
/// the desktop shell always boots into a live PTY/VT session.
pub struct DaemonBridge {
    rt: TokioHandle,
    event_tx: async_channel::Sender<DaemonUiEvent>,
    state: Arc<StdMutex<ConnectionState>>,
    control_plane_refresh: Arc<ControlPlaneRefreshState>,
    redactor: Option<Arc<Redactor>>,
    /// A [`Self::read_agent_reports`] has not answered yet.
    reading_agent_reports: Arc<AtomicBool>,
    settings: Arc<SettingsLink>,
    /// This bridge's name in [`Self::settings`].
    seat: u64,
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
    /// to pump on GPUI's foreground executor. Nothing is saved: the app gives its own settings
    /// link to [`Self::start_with`].
    #[must_use]
    pub fn start(rt: TokioHandle) -> (Self, async_channel::Receiver<DaemonUiEvent>) {
        Self::start_with(rt, Arc::new(SettingsLink::new(None)))
    }

    /// [`Self::start`] over the app's settings link.
    pub(crate) fn start_with(
        rt: TokioHandle,
        settings: Arc<SettingsLink>,
    ) -> (Self, async_channel::Receiver<DaemonUiEvent>) {
        let (event_tx, event_rx) = async_channel::bounded(UI_EVENT_QUEUE_CAPACITY);
        let redactor = match Redactor::new() {
            Ok(redactor) => Some(Arc::new(redactor)),
            Err(_) => {
                tracing::error!(
                    "failed to initialize daemon bridge secret redactor; control-plane reasons will fail closed"
                );
                None
            }
        };
        let bridge = Self {
            rt,
            event_tx,
            state: Arc::new(StdMutex::new(ConnectionState::default())),
            control_plane_refresh: Arc::new(ControlPlaneRefreshState::default()),
            redactor,
            reading_agent_reports: Arc::default(),
            seat: settings.add_bridge(),
            settings,
        };
        bridge.connect(ConnectMode::Start);
        (bridge, event_rx)
    }

    /// Whether this process runs a daemon right now, connected to it or not: a reconnect joins
    /// it like any other daemon, and it ends with this process.
    #[must_use]
    pub fn hosts_daemon(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .embedded_task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
    }

    /// The daemon settings in force, over what the reader last `known`; `None` when there is
    /// nowhere to save them.
    #[must_use]
    pub fn saved_daemon_settings(
        &self,
        known: DaemonSettingsChoice,
    ) -> Option<DaemonSettingsChoice> {
        self.settings.saved(known)
    }

    /// The level the connected daemon says it is on, `None` while it has said none.
    #[must_use]
    pub fn approval_level_in_force(&self) -> Option<ApprovalLevel> {
        self.settings.level_in_force()
    }

    /// Whether the connected daemon is too old to have levels.
    #[must_use]
    pub fn daemon_has_no_levels(&self) -> bool {
        self.settings.daemon_has_no_levels()
    }

    /// Saves the approval level and tells the daemon, now or on the next connection. Asks already
    /// waiting keep waiting.
    ///
    /// # Errors
    ///
    /// It could not be saved, and the daemon is not told: what was saved then, `None` when there
    /// is nowhere to save.
    pub fn choose_approval_level(&self, level: ApprovalLevel) -> Result<(), Option<Before>> {
        self.settings.choose_level(level)?;
        let client = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .client
            .clone();
        if let Some(client) = client {
            let link = Arc::clone(&self.settings);
            let event_tx = self.event_tx.clone();
            self.rt.spawn(async move {
                link.keep_level_sent(&client).await;
                // The screen shows the level in force.
                let _ = event_tx.send(DaemonUiEvent::ApprovalLevelSent).await;
            });
        }
        Ok(())
    }

    /// Saves one setting and tells the daemon, now or on the next connection.
    ///
    /// # Errors
    ///
    /// It could not be saved, and the daemon is not told: what was saved then.
    pub fn choose_daemon_setting(&self, command: DaemonSettingsCommand) -> Result<(), Before> {
        // Held before the client is looked for: a connection made in between sends it.
        self.settings.choose(command)?;
        let client = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .client
            .clone();
        if let Some(client) = client {
            let link = Arc::clone(&self.settings);
            self.rt
                .spawn(async move { link.send_changed(&client).await });
        }
        Ok(())
    }

    /// Whether the daemon settings have somewhere to be saved.
    #[must_use]
    pub fn saves_settings(&self) -> bool {
        self.settings.saves()
    }

    /// Whether the daemon takes the settings; `None` while no daemon has said.
    #[must_use]
    pub fn daemon_takes_settings(&self) -> Option<bool> {
        self.settings.taken()
    }

    /// Initiates a fresh daemon connection attempt (or reconnects after a disconnect).
    pub fn reconnect(&self) {
        self.connect(ConnectMode::Start);
    }

    /// Connects again once a daemon answers, without ever starting one: a daemon that was shut
    /// down on purpose stays down. [`Self::reconnect`] ends the wait.
    ///
    /// `lost_generation` is the connection that failed; nothing happens if it has been replaced.
    pub fn wait_for_daemon(&self, lost_generation: u64) {
        let current = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation;
        // Only the UI thread starts connections, so the generation cannot move in between.
        if current == lost_generation {
            self.connect(ConnectMode::Wait);
        }
    }

    /// Looks that ended with no usable daemon, over every wait.
    #[must_use]
    pub fn failed_looks(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failed_looks
    }

    /// Asks the connected daemon to shut down, closing every pane it owns, then connects again.
    ///
    /// Call only after the user confirmed. A daemon that cannot be stopped is left running and
    /// reported through [`DaemonUiEvent::Error`] once reconnected.
    pub fn restart_daemon(&self) {
        self.connect(ConnectMode::Restart);
    }

    fn connect(&self, mode: ConnectMode) {
        let rt = self.rt.clone();
        let event_tx = self.event_tx.clone();
        let state = Arc::clone(&self.state);
        let cp_refresh = Arc::clone(&self.control_plane_refresh);
        let redactor = self.redactor.clone();
        let settings = Arc::clone(&self.settings);
        let seat = self.seat;

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.generation = guard.generation.wrapping_add(1);
        if guard.generation == 0 {
            guard.generation = 1;
        }
        let my_generation = guard.generation;
        // Taken under the same lock as the generation bump so nothing else can use it.
        let retiring = (mode == ConnectMode::Restart)
            .then(|| guard.client.take())
            .flatten();
        if let Some(prev_pump) = guard.pump_task.take() {
            prev_pump.abort();
        }
        clear_active_connection(&mut guard);
        cp_refresh.reset_timeline_pane();

        let task = self.rt.spawn(async move {
            let mut restart_failed = false;
            let mut retired = None;
            if let Some(old) = retiring {
                let shutdown = shut_down_daemon(old).await;
                retired = shutdown.daemon;
                if shutdown.stopped {
                    // Survives a failed connect, so the next one still drops the dead pane ids.
                    state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .daemon_stopped = true;
                } else {
                    restart_failed = true;
                }
            }
            let opened = match mode {
                ConnectMode::Wait => wait_for_session(&state).await,
                ConnectMode::Start | ConnectMode::Restart => start_session(&rt).await,
            };
            let Session {
                client,
                event_stream,
                embedded,
                identity,
                daemon,
                existing_panes,
                pane_tags,
            } = match opened {
                Ok(session) => session,
                Err(failure) => {
                    report_connection_failure(
                        &state,
                        &event_tx,
                        my_generation,
                        failure.message,
                        // A restart the user confirmed ends with what it reports.
                        failure.retry && mode != ConnectMode::Restart,
                        restart_failed,
                    )
                    .await;
                    return;
                }
            };
            let is_embedded = embedded.is_some();
            // It outlived the wait and left since: the restart worked after all.
            if restart_failed && retired.is_some_and(|old| is_other_daemon(old, daemon)) {
                restart_failed = false;
                state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .daemon_stopped = true;
            }
            let daemon_build = if is_embedded {
                DaemonBuild::Current
            } else {
                DaemonBuild::compare(identity.version.as_deref(), env!("CARGO_PKG_VERSION"))
            };

            let (input_tx, mut input_rx) = mpsc::channel::<InputCommand>(FAST_INPUT_QUEUE_CAPACITY);
            let pending_acks = Arc::new(PendingFrameAcks::default());
            let pending_resizes = Arc::new(PendingResizes::default());
            let pump_pending_resizes = Arc::clone(&pending_resizes);
            let control_plane_event_seq = Arc::new(AtomicU64::new(0));

            struct EmbeddedHandles {
                shutdown_tx: Option<oneshot::Sender<()>>,
                server_task: Option<JoinHandle<()>>,
            }

            enum InstallOutcome {
                Superseded(Option<EmbeddedHandles>),
                Installed(Option<EmbeddedHandles>),
            }

            // Before the client is installed, so ahead of any request that opens a terminal.
            settings.connected(seat, my_generation, &client);
            settings.send_saved(&client).await;
            settings.send_level(&client).await;

            let install_outcome = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.generation != my_generation {
                    let stale = embedded.map(|(tx, task)| EmbeddedHandles {
                        shutdown_tx: Some(tx),
                        server_task: Some(task),
                    });
                    InstallOutcome::Superseded(stale)
                } else {
                    let input_client = Arc::clone(&client);
                    let input_events = event_tx.clone();
                    let input_task = rt.spawn(async move {
                        while let Some(cmd) = input_rx.recv().await {
                            // Never log raw input bytes (security invariant).
                            let sent = match cmd.action {
                                InputAction::Bytes(bytes) => {
                                    input_client.send_input_async(cmd.pane_id, bytes).await
                                }
                                // `false` is a daemon too old to scroll, whose frames carry no
                                // position either.
                                InputAction::Scroll(to) => {
                                    run_rpc(input_client.scroll_pane(cmd.pane_id, to))
                                        .await
                                        .map(|_| ())
                                }
                                InputAction::Drop {
                                    paths,
                                    bracketed,
                                    agent,
                                } => {
                                    type_dropped(
                                        &input_client,
                                        cmd.pane_id,
                                        &paths,
                                        bracketed,
                                        agent,
                                        &input_events,
                                    )
                                    .await
                                }
                                InputAction::Clear => run_rpc(input_client.clear_pane(cmd.pane_id))
                                    .await
                                    .map(|_| ()),
                                InputAction::Mouse(input) => {
                                    run_rpc(input_client.mouse_input(cmd.pane_id, input))
                                        .await
                                        .map(|_| ())
                                }
                            };
                            if let Err(err) = sent {
                                tracing::debug!(
                                    pane_id = %cmd.pane_id,
                                    error = %err,
                                    "failed to forward fast-lane input bytes"
                                );
                                break;
                            }
                        }
                    });

                    let ack_client = Arc::clone(&client);
                    let ack_state = Arc::clone(&pending_acks);
                    let ack_task = rt.spawn(async move {
                        loop {
                            let batch = ack_state.take_all();
                            if batch.is_empty() {
                                ack_state.notify.notified().await;
                                continue;
                            }
                            for (pane_id, seq) in batch {
                                if let Err(err) = ack_client.frame_ack(pane_id, seq).await {
                                    tracing::debug!(
                                        %pane_id,
                                        seq,
                                        error = %err,
                                        "failed to forward frame ack"
                                    );
                                    return;
                                }
                            }
                        }
                    });

                    let resize_client = Arc::clone(&client);
                    let resize_state = Arc::clone(&pending_resizes);
                    let resize_task = rt.spawn(async move {
                        loop {
                            let (ready, next_deadline) = resize_state.take_ready();
                            if !ready.is_empty() {
                                for (pane_id, size) in ready {
                                    if let Err(err) =
                                        run_rpc(resize_client.resize_pane(pane_id, size)).await
                                    {
                                        tracing::debug!(
                                            %pane_id,
                                            cols = size.cols,
                                            rows = size.rows,
                                            error = %err,
                                            "resize_pane failed"
                                        );
                                        if matches!(
                                            err,
                                            DaemonError::Disconnected | DaemonError::ShuttingDown
                                        ) {
                                            return;
                                        }
                                    }
                                }
                                continue;
                            }

                            match next_deadline {
                                Some(deadline) => {
                                    tokio::select! {
                                        () = tokio::time::sleep_until(deadline) => {}
                                        () = resize_state.notify.notified() => {}
                                    }
                                }
                                None => {
                                    resize_state.notify.notified().await;
                                }
                            }
                        }
                    });

                    clear_active_connection(&mut guard);
                    guard.client = Some(Arc::clone(&client));
                    guard.input_tx = Some(input_tx);
                    guard.pending_acks = Some(pending_acks);
                    guard.pending_resizes = Some(pending_resizes);
                    guard.control_plane_event_seq = Some(Arc::clone(&control_plane_event_seq));
                    guard.input_task = Some(input_task);
                    guard.ack_task = Some(ack_task);
                    guard.resize_task = Some(resize_task);

                    let replaced = if let Some((shutdown_tx, server_task)) = embedded {
                        let prev_tx = guard.embedded_shutdown.replace(shutdown_tx);
                        let prev_task = guard.embedded_task.replace(server_task);
                        Some(EmbeddedHandles {
                            shutdown_tx: prev_tx,
                            server_task: prev_task,
                        })
                    } else {
                        None
                    };
                    InstallOutcome::Installed(replaced)
                }
            };

            let replaced_embedded = match install_outcome {
                InstallOutcome::Superseded(stale) => {
                    if let Some(handles) = stale {
                        await_embedded_shutdown(handles.shutdown_tx, handles.server_task).await;
                    }
                    return;
                }
                InstallOutcome::Installed(replaced) => replaced,
            };

            if let Some(handles) = replaced_embedded {
                await_embedded_shutdown(handles.shutdown_tx, handles.server_task).await;
            }

            let restarted = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.generation != my_generation {
                    return;
                }
                std::mem::take(&mut guard.daemon_stopped)
            };

            // Anything chosen while the client was being installed.
            settings.send_changed(&client).await;
            if settings.send_level(&client).await {
                let (link, client) = (Arc::clone(&settings), Arc::clone(&client));
                let event_tx = event_tx.clone();
                tokio::spawn(async move {
                    link.keep_level_sent(&client).await;
                    let _ = event_tx.send(DaemonUiEvent::ApprovalLevelSent).await;
                });
            }

            if event_tx
                .send(DaemonUiEvent::Connected {
                    existing_panes,
                    pane_tags,
                    embedded: is_embedded,
                    daemon_build,
                    daemon,
                    restarted,
                    connection_generation: my_generation,
                })
                .await
                .is_err()
            {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.generation == my_generation {
                    clear_active_connection(&mut guard);
                }
                return;
            }

            // After `Connected`, which clears earlier notices.
            if restart_failed {
                let _ = event_tx
                    .send(DaemonUiEvent::Error {
                        context: "restart_daemon",
                        message: RESTART_DAEMON_FAILED.to_owned(),
                        reason: None,
                        asker: None,
                    })
                    .await;
            }

            {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.generation != my_generation {
                    return;
                }
                let cp_client = Arc::clone(&client);
                let cp_event_tx = event_tx.clone();
                let cp_state = Arc::clone(&cp_refresh);
                let cp_event_seq = Arc::clone(&control_plane_event_seq);
                let cp_hooks = HookFeed::new(redactor.clone());
                let cp_task = rt.spawn(async move {
                    run_control_plane_worker(
                        cp_client,
                        cp_event_tx,
                        cp_state,
                        cp_event_seq,
                        my_generation,
                        cp_hooks,
                    )
                    .await;
                });
                guard.control_plane_task = Some(cp_task);
            }

            if let Some(mut stream) = event_stream {
                while let Some(mut ev) = stream.recv().await {
                    if let DaemonEvent::KeyModeChanged { key_mode, .. } = &mut ev {
                        key_mode.mouse_tracking &= client.takes_mouse();
                    }
                    let (ui_event, trigger) = map_daemon_event(
                        ev,
                        &control_plane_event_seq,
                        &pump_pending_resizes,
                        redactor.as_deref(),
                        my_generation,
                    );
                    if event_tx.send(ui_event).await.is_err() {
                        break;
                    }
                    match trigger {
                        ControlPlaneEventTrigger::None => {}
                        ControlPlaneEventTrigger::Mask(mask) => cp_refresh.request(mask),
                        ControlPlaneEventTrigger::HookNotice => {
                            cp_refresh.request_for_hook_notice();
                        }
                    }
                }
            }

            let should_emit_disconnect = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.generation == my_generation {
                    clear_active_connection(&mut guard);
                    true
                } else {
                    false
                }
            };
            if should_emit_disconnect {
                let _ = event_tx
                    .send(DaemonUiEvent::Disconnected {
                        connection_generation: my_generation,
                    })
                    .await;
            }
        });

        guard.pump_task = Some(task);
    }

    /// Takes the connection announced by `Connected`, opening it to pane operations. Returns
    /// `false` for a connection that has since been replaced.
    pub fn accept_connection(&self, generation: u64) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.generation != generation {
            return false;
        }
        guard.accepted_generation = generation;
        true
    }

    /// The only way to the connection for anything naming a pane id. `None` until the UI has
    /// accepted it: before that, the ids the UI holds may belong to another daemon.
    fn pane_connection(&self) -> Option<std::sync::MutexGuard<'_, ConnectionState>> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.accepted_generation == guard.generation).then_some(guard)
    }

    /// Whether a pane operation would be forwarded now.
    #[must_use]
    pub fn accepts_pane_ops(&self) -> bool {
        self.pane_connection()
            .is_some_and(|guard| guard.client.is_some())
    }

    /// Whether `generation` is the latest connection attempt, successful or not.
    #[must_use]
    pub fn is_current_generation(&self, generation: u64) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
            == generation
    }

    /// Whether a pane event tagged with `generation` is about the panes the UI holds.
    #[must_use]
    pub fn is_accepted_generation(&self, generation: u64) -> bool {
        self.pane_connection()
            .is_some_and(|guard| guard.generation == generation)
    }

    /// The client for requests that name no pane id.
    fn unaddressed_client(&self) -> Option<(Arc<DaemonClient>, u64)> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .client
            .clone()
            .map(|client| (client, guard.generation))
    }

    fn current_control_plane_connection(&self) -> Option<(Arc<DaemonClient>, u64, Arc<AtomicU64>)> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let client = guard.client.clone()?;
        let event_seq = guard.control_plane_event_seq.clone()?;
        Some((client, guard.generation, event_seq))
    }

    /// Queries the daemon for all currently live panes.
    pub fn list_panes(&self) {
        let Some((client, connection_generation)) = self.unaddressed_client() else {
            return;
        };
        let event_tx = self.event_tx.clone();
        let asked_at = Instant::now();
        self.rt.spawn(async move {
            match list_tagged_panes(&client).await {
                Ok((panes, pane_tags)) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::PaneList {
                            panes,
                            pane_tags,
                            asked_at,
                            connection_generation,
                        })
                        .await;
                }
                Err(err) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::Error {
                            context: "list_panes",
                            message: sanitize_ipc_error_message(&err),
                            reason: daemon_error_reason(&err),
                            asker: None,
                        })
                        .await;
                }
            }
        });
    }

    /// Queries the daemon for its PID and spawned shell PIDs of all currently live panes.
    pub fn list_pane_pids(&self) {
        let Some((client, connection_generation)) = self.unaddressed_client() else {
            return;
        };
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            match run_rpc(client.list_pane_pids()).await {
                Ok((daemon_pid, mut panes)) => {
                    panes.truncate(termoth_monitor::MAX_TRACKED_PANES);
                    let _ = event_tx
                        .send(DaemonUiEvent::PanePids {
                            daemon_pid,
                            panes,
                            connection_generation,
                        })
                        .await;
                }
                Err(err) => {
                    log_control_plane_rpc_error("list_pane_pids", &err);
                }
            }
        });
    }

    /// Asks what each pane's agent says it is doing. A daemon too old to say answers nothing.
    pub fn read_agent_reports(&self) {
        let Some((client, connection_generation)) = self.unaddressed_client() else {
            return;
        };
        if self.reading_agent_reports.swap(true, Ordering::AcqRel) {
            return;
        }
        let reading = Arc::clone(&self.reading_agent_reports);
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            let answer = run_rpc(client.agent_states()).await;
            reading.store(false, Ordering::Release);
            match answer {
                Ok(Some((reports, waits))) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::AgentReports {
                            reports,
                            waits,
                            connection_generation,
                        })
                        .await;
                }
                Ok(None) => {}
                Err(err) => log_control_plane_rpc_error("agent_states", &err),
            }
        });
    }

    /// Spawns a new persistent PTY/VT pane on `termothd` without blocking the UI thread.
    pub fn spawn_pane(
        &self,
        request: SpawnPaneRequest,
        title: Option<String>,
        purpose: SpawnPurpose,
        asker: WindowKey,
    ) {
        self.spawn_pane_after(request, title, purpose, None, asker);
    }

    /// [`Self::spawn_pane`] once the layout that says what the pane is for was `written`.
    pub fn spawn_pane_after(
        &self,
        request: SpawnPaneRequest,
        title: Option<String>,
        purpose: SpawnPurpose,
        written: Option<LayoutWrite>,
        asker: WindowKey,
    ) {
        // Refused until accepted: the new pane belongs in the tree of that daemon only.
        let Some((client, connection_generation)) = self
            .pane_connection()
            .and_then(|guard| Some((guard.client.clone()?, guard.generation)))
        else {
            return;
        };
        let initial_size = request.size;
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            let mut request = request;
            if let Some(fallback) = purpose.fallback()
                && let Some(cwd) = request.cwd.clone()
                && !folder_exists(cwd).await
            {
                request.cwd = fallback.to_str().map(str::to_owned);
            }
            let initial_cwd = request.cwd.as_deref().map(PathBuf::from);
            if let Some(written) = written {
                let _ = tokio::task::spawn_blocking(move || written.wait()).await;
            }
            let spawned = if let SpawnPurpose::Recall { tag, .. } = &purpose {
                run_rpc(client.spawn_pane_tagged(request, *tag)).await
            } else {
                run_rpc(client.spawn_pane(request, title)).await
            };
            match spawned {
                Ok(pane_id) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::PaneSpawned {
                            pane_id,
                            purpose,
                            asker,
                            initial_size,
                            initial_cwd,
                            connection_generation,
                        })
                        .await;
                }
                Err(err) => {
                    if matches!(purpose, SpawnPurpose::Recall { .. }) {
                        let _ = event_tx
                            .send(DaemonUiEvent::RecallFailed {
                                connection_generation,
                            })
                            .await;
                    }
                    let _ = event_tx
                        .send(DaemonUiEvent::Error {
                            context: "spawn_pane",
                            message: sanitize_ipc_error_message(&err),
                            reason: daemon_error_reason(&err),
                            asker: Some(asker),
                        })
                        .await;
                }
            }
        });
    }

    /// Attaches the UI to `pane_id` at `size`, receiving an authoritative viewport snapshot.
    pub fn attach_pane(&self, pane_id: PaneId, size: TerminalSize) {
        let Some((client, connection_generation)) = self
            .pane_connection()
            .and_then(|guard| Some((guard.client.clone()?, guard.generation)))
        else {
            return;
        };
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            match run_rpc(client.attach_pane(pane_id, size)).await {
                Ok(mut attached) => {
                    // With a daemon too old to take the mouse it stays the person's.
                    attached.key_mode.mouse_tracking &= client.takes_mouse();
                    let _ = event_tx
                        .send(DaemonUiEvent::PaneAttached {
                            attached: Box::new(attached),
                            connection_generation,
                        })
                        .await;
                }
                Err(err) if is_pane_gone(&err) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::PaneGone {
                            pane_id,
                            connection_generation,
                        })
                        .await;
                }
                Err(err) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::Error {
                            context: "attach_pane",
                            message: sanitize_ipc_error_message(&err),
                            reason: daemon_error_reason(&err),
                            asker: None,
                        })
                        .await;
                }
            }
        });
    }

    fn cancel_pending_resize(&self, pane_id: PaneId) {
        let pending_resizes = self
            .pane_connection()
            .and_then(|guard| guard.pending_resizes.clone());
        if let Some(resizes) = pending_resizes {
            resizes.cancel_pane(pane_id);
        }
    }

    /// Detaches UI subscriptions from `pane_id` without closing its underlying shell process.
    pub fn detach_pane(&self, pane_id: PaneId) {
        self.cancel_pending_resize(pane_id);
        let Some(client) = self
            .pane_connection()
            .and_then(|guard| guard.client.clone())
        else {
            return;
        };
        self.rt.spawn(async move {
            if let Err(err) = run_rpc(client.detach_pane(pane_id)).await {
                tracing::debug!(%pane_id, error = %err, "detach_pane failed");
            }
        });
    }

    /// Enqueues 0-RTT encoded terminal input bytes onto the ordered fast lane (never logs bytes).
    ///
    /// Returns `true` when the payload was accepted into the bounded fast-lane channel, or
    /// `false` when `bytes` is empty, disconnected, or the fast-lane queue is full/closed.
    pub fn send_input_async(&self, pane_id: PaneId, bytes: Vec<u8>) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let input_tx = self
            .pane_connection()
            .and_then(|guard| guard.input_tx.clone());
        let Some(tx) = input_tx else {
            return false;
        };
        let action = InputAction::Bytes(bytes);
        if tx.try_send(InputCommand { pane_id, action }).is_ok() {
            true
        } else {
            tracing::debug!(
                %pane_id,
                "dropping terminal input because fast-lane queue is full or closed"
            );
            false
        }
    }

    /// Types the paths of dropped files into `pane_id`, in order with what is typed.
    pub fn send_dropped_paths(
        &self,
        pane_id: PaneId,
        paths: Vec<PathBuf>,
        bracketed: bool,
        agent: bool,
    ) {
        let input_tx = self
            .pane_connection()
            .and_then(|guard| guard.input_tx.clone());
        let action = InputAction::Drop {
            paths,
            bracketed,
            agent,
        };
        if input_tx.is_none_or(|tx| tx.try_send(InputCommand { pane_id, action }).is_err()) {
            tracing::debug!(%pane_id, "dropping a file drop: the fast lane is full or closed");
        }
    }

    /// Whether the daemon takes [`Self::mouse_input`].
    pub fn takes_mouse(&self) -> bool {
        self.pane_connection()
            .and_then(|guard| guard.client.clone())
            .is_some_and(|client| client.takes_mouse())
    }

    /// Whether the connected daemon is known to read the quota and resume on an account.
    pub fn takes_quota(&self) -> bool {
        self.unaddressed_client()
            .is_some_and(|(client, _)| client.takes_quota())
    }

    /// Tells the daemon what the person did with the mouse over `pane_id`, without waiting.
    pub fn mouse_input(&self, pane_id: PaneId, input: MouseInput) {
        let Some(mut guard) = self.pane_connection() else {
            return;
        };
        let Some(tx) = guard.input_tx.clone() else {
            return;
        };
        // Motion leaves room in the lane for what is typed.
        if matches!(input, MouseInput::Move { .. }) && tx.capacity() < FAST_INPUT_QUEUE_CAPACITY / 2
        {
            return;
        }
        let command = InputCommand {
            pane_id,
            action: InputAction::Mouse(input),
        };
        let sent = match input {
            MouseInput::Press { button, .. } => {
                // Both or none, so that the release neither waits for room nor passes a later press.
                let places = tx
                    .try_reserve()
                    .ok()
                    .zip(tx.clone().try_reserve_owned().ok());
                places.map(|(press, release)| {
                    press.send(command);
                    guard.releases.retain(|(held, _)| *held != button);
                    guard.releases.push((button, release));
                })
            }
            MouseInput::Release { button, .. } => {
                let held = guard.releases.iter().position(|(held, _)| *held == button);
                held.map(|index| {
                    guard.releases.swap_remove(index).1.send(command);
                })
            }
            MouseInput::Move { .. } | MouseInput::Wheel { .. } => tx.try_send(command).ok(),
        };
        if sent.is_none() {
            tracing::debug!(%pane_id, "dropping a mouse event: no room in the fast lane, or its press had none");
        }
    }

    /// Clears the history and screen of `pane_id` without waiting for a reply. `false` when the
    /// connected daemon is too old to do it; nothing is sent then.
    pub fn clear_pane(&self, pane_id: PaneId) -> bool {
        let Some(guard) = self.pane_connection() else {
            return false;
        };
        let takes = guard
            .client
            .as_ref()
            .is_some_and(|client| client.takes_clear());
        if takes
            && let Some(tx) = guard.input_tx.as_ref()
            && tx
                .try_send(InputCommand {
                    pane_id,
                    action: InputAction::Clear,
                })
                .is_err()
        {
            tracing::debug!(%pane_id, "dropping a clear because the fast-lane queue is full or closed");
        }
        takes
    }

    /// Asks for the history and screen of `pane_id`, answered by [`DaemonUiEvent::PaneText`].
    pub fn copy_pane_text(&self, pane_id: PaneId) {
        let Some((client, expected_generation)) = self
            .pane_connection()
            .and_then(|guard| Some((guard.client.clone()?, guard.generation)))
        else {
            return;
        };
        let event_tx = self.event_tx.clone();
        let state = Arc::clone(&self.state);
        self.rt.spawn(async move {
            let outcome = run_rpc(client.pane_text(pane_id)).await.map_err(|err| {
                tracing::warn!(%pane_id, error = %err, "failed to read a pane's text");
            });
            if is_connection_generation_current(&state, expected_generation) {
                let _ = event_tx
                    .send(DaemonUiEvent::PaneText {
                        pane_id,
                        outcome,
                        connection_generation: expected_generation,
                    })
                    .await;
            }
        });
    }

    /// Moves the view of `pane_id` over its history without waiting for a reply.
    pub fn scroll_pane(&self, pane_id: PaneId, to: ScrollTo) {
        let input_tx = self
            .pane_connection()
            .and_then(|guard| guard.input_tx.clone());
        let action = InputAction::Scroll(to);
        if let Some(tx) = input_tx
            && tx.try_send(InputCommand { pane_id, action }).is_err()
        {
            tracing::debug!(%pane_id, "dropping a scroll because the fast-lane queue is full or closed");
        }
    }

    /// Schedules a serialized terminal size update for `pane_id`.
    ///
    /// Pass `immediate = true` on a pane's first reported geometry (after spawn, attach, or
    /// reconnect) to flush with zero delay; pass `immediate = false` for subsequent interactive
    /// resizes so bursts coalesce behind a trailing-edge debounce window.
    pub fn resize_pane(&self, pane_id: PaneId, size: TerminalSize, immediate: bool) {
        let pending_resizes = self
            .pane_connection()
            .and_then(|guard| guard.pending_resizes.clone());
        if let Some(resizes) = pending_resizes {
            resizes.record(pane_id, size, immediate);
        }
    }

    /// Holds debounced (`immediate = false`) PTY resizes for `duration` (capped at
    /// [`MAX_RESIZE_HOLD`]) across animated layout transitions (such as the fluid spring sidebar
    /// drawer or macOS fullscreen Space animation) so shells receive a single settled `SIGWINCH`,
    /// while leaving initial-spawn (`immediate = true`) resizes unaffected.
    pub fn hold_resizes_for(&self, duration: Duration) {
        let pending_resizes = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending_resizes
            .clone();
        if let Some(resizes) = pending_resizes {
            resizes.extend_settle(duration);
        }
    }

    /// Briefly extends the trailing-edge resize settle window during fullscreen transitions so
    /// macOS Space animations do not emit intermediate mid-transition `SIGWINCH` reflows while
    /// leaving initial-spawn (`immediate = true`) resizes unaffected.
    pub fn begin_fullscreen_resize_settle(&self) {
        self.hold_resizes_for(FULLSCREEN_RESIZE_SETTLE);
    }

    /// Losslessly coalesces and forwards presentation of frame `seq` so `termothd` can release
    /// the next VSync delta without ever being dropped by an input burst.
    pub fn frame_ack(&self, pane_id: PaneId, seq: u64) {
        let pending_acks = self
            .pane_connection()
            .and_then(|guard| guard.pending_acks.clone());
        if let Some(acks) = pending_acks {
            acks.record(pane_id, seq);
        }
    }

    /// Closes `pane_id` through the daemon's Drain-on-Close lifecycle.
    pub fn close_pane(&self, pane_id: PaneId, force: bool) {
        self.cancel_pending_resize(pane_id);
        let Some((client, expected_generation)) = self
            .pane_connection()
            .and_then(|guard| Some((guard.client.clone()?, guard.generation)))
        else {
            return;
        };
        let event_tx = self.event_tx.clone();
        let state = Arc::clone(&self.state);
        let cp_refresh = Arc::clone(&self.control_plane_refresh);
        self.rt.spawn(async move {
            match run_rpc(client.close_pane(pane_id, force)).await {
                Ok(exit_code) => {
                    if !is_connection_generation_current(&state, expected_generation) {
                        return;
                    }
                    let _ = event_tx
                        .send(DaemonUiEvent::PaneClosed {
                            pane_id,
                            exit_code,
                            connection_generation: expected_generation,
                        })
                        .await;
                    if is_connection_generation_current(&state, expected_generation) {
                        cp_refresh.request(ControlPlaneRefreshMask::ASKS_ONLY);
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        %pane_id,
                        error_kind = safe_daemon_error_kind(&err),
                        "close_pane returned error"
                    );
                }
            }
        });
    }

    /// Triggers a coalesced control-plane refresh across pending asks, `mthop` peers,
    /// timeline (filtered by `timeline_pane`), and persisted hook events.
    pub fn refresh_control_plane(&self, timeline_pane: Option<PaneId>) {
        self.control_plane_refresh.request_all(timeline_pane);
    }

    /// Triggers a coalesced `list_pending_asks` refresh without spawning unbounded tasks.
    pub fn list_pending_asks(&self) {
        self.control_plane_refresh
            .request(ControlPlaneRefreshMask::ASKS_ONLY);
    }

    /// Triggers a coalesced `list_mthop_peers` refresh without spawning unbounded tasks.
    pub fn list_mthop_peers(&self) {
        self.control_plane_refresh
            .request(ControlPlaneRefreshMask::PEERS_ONLY);
    }

    /// Asks the daemon to forget closed sessions and reports one
    /// [`DaemonUiEvent::MthopForgetFinished`]. `false` when no daemon is connected.
    #[must_use]
    pub fn forget_mthop_sessions(&self, sessions: Vec<MthopForgetRequest>) -> bool {
        let Some((client, _)) = self.unaddressed_client() else {
            return false;
        };
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            let request = client.forget_mthop_sessions(sessions);
            let reply =
                match tokio::time::timeout(FORGET_TIMEOUT, request).await {
                    Ok(Ok(Some(results))) => MthopForgetReply::Answered(results),
                    Ok(Ok(None)) => MthopForgetReply::Unsupported,
                    Ok(Err(DaemonError::Remote { code, message })) => match code.as_str() {
                        "too_many_sessions" => MthopForgetReply::TooManySessions,
                        "too_many_pending_forgets" => MthopForgetReply::TooManyPending,
                        _ => MthopForgetReply::Failed(sanitize_ipc_error_message(
                            &DaemonError::Remote { code, message },
                        )),
                    },
                    Ok(Err(err)) => MthopForgetReply::Failed(sanitize_ipc_error_message(&err)),
                    Err(_) => MthopForgetReply::NoAnswer,
                };
            let _ = event_tx
                .send(DaemonUiEvent::MthopForgetFinished { reply })
                .await;
        });
        true
    }

    /// Asks the daemon to resume a closed session in a new pane and reports one
    /// [`DaemonUiEvent::MthopResumeFinished`]. `false` when no daemon takes pane requests.
    #[must_use]
    pub fn resume_mthop_session(&self, session: MthopResumeRequest, size: TerminalSize) -> bool {
        self.start_mthop_resume(session, size, None)
    }

    /// [`Self::resume_mthop_session`] on an account the quota reported.
    #[must_use]
    pub fn resume_mthop_session_on(
        &self,
        session: MthopResumeRequest,
        size: TerminalSize,
        account: String,
    ) -> bool {
        self.start_mthop_resume(session, size, Some(account))
    }

    /// Reads what is left of each account and reports one [`DaemonUiEvent::MthopQuotaRead`].
    /// `false` when no daemon is connected.
    #[must_use]
    pub fn read_mthop_quota(&self, refresh: bool) -> bool {
        let Some((client, connection_generation)) = self.unaddressed_client() else {
            return false;
        };
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            let quota =
                match tokio::time::timeout(FORGET_TIMEOUT, client.mthop_quota(refresh)).await {
                    Ok(answer) => answer.map_err(|err| sanitize_ipc_error_message(&err)),
                    Err(_) => Err("The daemon did not answer".to_owned()),
                };
            let _ = event_tx
                .send(DaemonUiEvent::MthopQuotaRead {
                    quota,
                    connection_generation,
                })
                .await;
        });
        true
    }

    fn start_mthop_resume(
        &self,
        session: MthopResumeRequest,
        size: TerminalSize,
        account: Option<String>,
    ) -> bool {
        let Some((client, connection_generation)) = self
            .pane_connection()
            .and_then(|guard| Some((guard.client.clone()?, guard.generation)))
        else {
            return false;
        };
        let event_tx = self.event_tx.clone();
        self.rt.spawn(async move {
            let request = async {
                match account {
                    Some(account) => client.resume_mthop_session_on(session, size, account).await,
                    None => client.resume_mthop_session(session, size).await,
                }
            };
            tokio::pin!(request);
            let answer = match tokio::time::timeout(FORGET_TIMEOUT, &mut request).await {
                Ok(answer) => answer,
                // Not given up: a pane opened late must still get its tab.
                Err(_) => {
                    let _ = event_tx
                        .send(DaemonUiEvent::MthopResumeSlow {
                            connection_generation,
                        })
                        .await;
                    request.await
                }
            };
            let mut lost = false;
            let outcome = match answer {
                Ok(Some(outcome)) => Ok(outcome),
                Ok(None) => Err("The daemon is too old to resume".to_owned()),
                Err(err) => {
                    lost = is_disconnect_error(&err);
                    Err(sanitize_ipc_error_message(&err))
                }
            };
            let named = match outcome {
                Ok(MthopResumeOutcome::Started(pane_id)) => Some((pane_id, true)),
                Ok(MthopResumeOutcome::Refused(MthopResumeRefusal::AlreadyResuming(pane))) => {
                    pane.map(|pane_id| (pane_id, false))
                }
                _ => None,
            };
            let pane = match named {
                Some((pane_id, new)) => match run_rpc(client.list_panes()).await {
                    Ok(panes) => panes
                        .into_iter()
                        .find(|pane| pane.pane_id == pane_id)
                        .map_or(ResumedPane::Gone, ResumedPane::Listed),
                    // The pane just opened, so it gets its tab without the list.
                    Err(_) if new => ResumedPane::Listed(PaneSummary {
                        pane_id,
                        status: PaneStatus::Idle,
                        title: None,
                        cwd: None,
                        size,
                    }),
                    Err(_) => ResumedPane::Unlisted,
                },
                None if lost => ResumedPane::Lost,
                None => ResumedPane::Unlisted,
            };
            let _ = event_tx
                .send(DaemonUiEvent::MthopResumeFinished {
                    outcome,
                    pane,
                    connection_generation,
                })
                .await;
        });
        true
    }

    /// Triggers a coalesced refresh of both `mthop` peers and pending asks.
    pub fn list_mthop_peers_and_asks(&self) {
        self.control_plane_refresh
            .request(ControlPlaneRefreshMask::ASKS_AND_PEERS);
    }

    /// Triggers a coalesced redacted `list_timeline` refresh for `pane_id` capped to `limit`.
    pub fn list_timeline(&self, pane_id: Option<PaneId>, limit: u32) {
        self.control_plane_refresh.request_timeline(pane_id, limit);
    }

    /// Triggers a coalesced read of the hook events recorded since the last one, keeping
    /// `limit` for the next full listing.
    pub fn list_hook_events(&self, limit: Option<u32>) {
        self.control_plane_refresh.request_hook_events(limit, false);
    }

    /// Triggers a coalesced full listing of the hook history, capped to `limit`.
    pub fn reload_hook_events(&self, limit: Option<u32>) {
        self.control_plane_refresh.request_hook_events(limit, true);
    }

    /// Switches background control-plane polling cadence between active (`5s`, when Agent View,
    /// Pending Asks Hub, Hook Inspector, or Settings -> Hooks is open) and idle (`15s`, Terminal mode).
    pub fn set_control_plane_active(&self, active: bool) {
        self.control_plane_refresh.set_active(active);
    }

    /// Asks for the exact command of one open approval. Always answers with
    /// [`DaemonUiEvent::ExactCommand`], unless the connection changed meanwhile.
    pub fn request_exact_command(&self, target: ExactTarget) {
        let event_tx = self.event_tx.clone();
        let connection = self
            .current_control_plane_connection()
            .filter(|(_, generation, _)| *generation == target.connection_generation);
        let state = Arc::clone(&self.state);
        self.rt.spawn(async move {
            let reply = match connection {
                Some((client, generation, _)) => {
                    let result =
                        run_rpc(client.exact_command(target.approval_id, target.digest)).await;
                    if !is_connection_generation_current(&state, generation) {
                        return;
                    }
                    match result {
                        Ok(Some(command)) => ExactReply::Command(Box::new(command)),
                        Ok(None) => ExactReply::Unavailable,
                        Err(err) => {
                            log_control_plane_rpc_error("exact_command", &err);
                            ExactReply::Failed
                        }
                    }
                }
                None => ExactReply::Failed,
            };
            let _ = event_tx
                .send(DaemonUiEvent::ExactCommand { target, reply })
                .await;
        });
    }

    /// Submits a CAS-verified `resolve_approval` RPC to `termothd` without blocking the UI thread.
    ///
    /// Always emits [`DaemonUiEvent::ApprovalResolutionOutcome`] (unless superseded by a
    /// disconnect/reconnect generation change, which clears state via `on_disconnected`) and
    /// triggers a coalesced asks+timeline refresh so UI state never wedges.
    pub fn resolve_approval(
        &self,
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
        reason: Option<String>,
    ) {
        let event_tx = self.event_tx.clone();
        let Some((client, expected_generation, event_seq_counter)) =
            self.current_control_plane_connection()
        else {
            let outcome = DaemonUiEvent::ApprovalResolutionOutcome {
                approval_id,
                kind: ResolutionFeedbackKind::Failed,
                reason: Some("daemon disconnected".to_owned()),
                event_seq: None,
                connection_generation: 0,
            };
            if let Err(async_channel::TrySendError::Full(outcome)) = event_tx.try_send(outcome) {
                self.rt.spawn(async move {
                    let _ = event_tx.send(outcome).await;
                });
            }
            return;
        };

        let state = Arc::clone(&self.state);
        let cp_refresh = Arc::clone(&self.control_plane_refresh);
        let redactor = self.redactor.clone();
        self.rt.spawn(async move {
            let rpc_res = run_rpc(client.resolve_approval_as_person(
                approval_id,
                expected_payload_sha256,
                decision,
                reason,
            ))
            .await;

            if !is_connection_generation_current(&state, expected_generation) {
                return;
            }

            match rpc_res {
                Ok(ack) if ack.approval_id != approval_id => {
                    tracing::debug!(
                        expected = %approval_id,
                        received = %ack.approval_id,
                        "resolve_approval returned mismatched approval_id"
                    );
                    let _ = event_tx
                        .send(DaemonUiEvent::ApprovalResolutionOutcome {
                            approval_id,
                            kind: ResolutionFeedbackKind::Failed,
                            reason: Some(
                                "daemon returned mismatched approval identifier".to_owned(),
                            ),
                            event_seq: None,
                            connection_generation: expected_generation,
                        })
                        .await;
                }
                Ok(ack) if ack.applied => {
                    let seq = next_control_plane_event_seq(&event_seq_counter);
                    let safe_reason = ack
                        .reason
                        .as_deref()
                        .map(|text| sanitize_bounded_reason(redactor.as_deref(), text));
                    let _ = event_tx
                        .send(DaemonUiEvent::ApprovalResolutionOutcome {
                            approval_id,
                            kind: ResolutionFeedbackKind::Applied,
                            reason: safe_reason,
                            event_seq: Some(seq),
                            connection_generation: expected_generation,
                        })
                        .await;
                }
                Ok(ack) => {
                    let seq = next_control_plane_event_seq(&event_seq_counter);
                    let safe_reason = ack
                        .reason
                        .as_deref()
                        .map(|text| sanitize_bounded_reason(redactor.as_deref(), text));
                    let _ = event_tx
                        .send(DaemonUiEvent::ApprovalResolutionOutcome {
                            approval_id,
                            kind: ResolutionFeedbackKind::NotApplied,
                            reason: safe_reason,
                            event_seq: Some(seq),
                            connection_generation: expected_generation,
                        })
                        .await;
                }
                Err(DaemonError::Remote { code, message })
                    if matches!(
                        code.as_str(),
                        "approval_not_applied" | "approval_already_resolved" | "approval_expired"
                    ) =>
                {
                    let seq = next_control_plane_event_seq(&event_seq_counter);
                    let safe_reason = sanitize_bounded_reason(redactor.as_deref(), &message);
                    let _ = event_tx
                        .send(DaemonUiEvent::ApprovalResolutionOutcome {
                            approval_id,
                            kind: ResolutionFeedbackKind::NotApplied,
                            reason: Some(safe_reason),
                            event_seq: Some(seq),
                            connection_generation: expected_generation,
                        })
                        .await;
                }
                Err(err) => {
                    log_control_plane_rpc_error("resolve_approval", &err);
                    let safe_reason =
                        sanitize_bounded_reason(redactor.as_deref(), &err.to_string());
                    let _ = event_tx
                        .send(DaemonUiEvent::ApprovalResolutionOutcome {
                            approval_id,
                            kind: ResolutionFeedbackKind::Failed,
                            reason: Some(safe_reason),
                            event_seq: None,
                            connection_generation: expected_generation,
                        })
                        .await;
                }
            }

            if is_connection_generation_current(&state, expected_generation) {
                cp_refresh.request(ControlPlaneRefreshMask::ASKS_AND_TIMELINE);
            }
        });
    }
}

impl Drop for DaemonBridge {
    fn drop(&mut self) {
        self.settings.remove_bridge(self.seat);
        let (embedded_shutdown, embedded_task) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.generation = guard.generation.wrapping_add(1);
            if let Some(pump) = guard.pump_task.take() {
                pump.abort();
            }
            clear_active_connection(&mut guard);
            (guard.embedded_shutdown.take(), guard.embedded_task.take())
        };
        shutdown_embedded_server(&self.rt, embedded_shutdown, embedded_task);
    }
}

struct Shutdown {
    /// `false` if the daemon may still be running.
    stopped: bool,
    /// Who was asked to stop, when it could be read.
    daemon: Option<DaemonStamp>,
}

/// Requests shutdown and waits until the daemon is gone. Never signals a process.
async fn shut_down_daemon(client: Arc<DaemonClient>) -> Shutdown {
    let retiring = identify(&client).await.ok().map(|(_, stamp)| stamp);
    let outcome = |stopped| Shutdown {
        stopped,
        daemon: retiring,
    };
    match run_rpc(client.shutdown()).await {
        Ok(()) | Err(DaemonError::Disconnected) => {}
        Err(err) => {
            tracing::warn!(
                kind = safe_daemon_error_kind(&err),
                "daemon did not accept the shutdown request"
            );
            return outcome(false);
        }
    }
    drop(client);
    let deadline = tokio::time::Instant::now() + DAEMON_EXIT_TIMEOUT;
    loop {
        let attempt_deadline =
            deadline.min(tokio::time::Instant::now() + DAEMON_EXIT_ATTEMPT_TIMEOUT);
        let gone = tokio::time::timeout_at(attempt_deadline, async {
            match DaemonClient::connect_default().await {
                Err(err) => is_no_listener_error(&err),
                // Still listening: only another daemon's identity proves the old one left.
                Ok(next) => match (identify(&next).await, retiring) {
                    (Ok((_, now)), Some(old)) => is_other_daemon(old, now),
                    _ => false,
                },
            }
        })
        .await;
        if matches!(gone, Ok(true)) {
            return outcome(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return outcome(false);
        }
        tokio::time::sleep(DAEMON_EXIT_POLL_INTERVAL).await;
    }
}

/// Who the connected daemon is.
async fn identify(client: &DaemonClient) -> Result<(DaemonIdentity, DaemonStamp), DaemonError> {
    let identity = run_rpc(client.daemon_info()).await?;
    let pid = match identity.instance_id {
        Some(_) => None,
        None => run_rpc(client.list_pane_pids())
            .await
            .ok()
            .map(|(pid, _)| pid),
    };
    let stamp = DaemonStamp {
        instance_id: identity.instance_id,
        pid,
        old_format: false,
    };
    Ok((identity, stamp))
}

/// The live panes and the tags of those that have one. A failure is never an empty list.
type TaggedPanes = (Vec<PaneSummary>, Vec<(PaneId, u64)>);

async fn list_tagged_panes(client: &DaemonClient) -> Result<TaggedPanes, DaemonError> {
    let panes = run_rpc(client.list_panes()).await?;
    // Asked second, so that no listed pane lacks its tag.
    let tags = run_rpc(client.list_pane_tags()).await?;
    Ok((panes, tags))
}

/// Identity and live panes of a freshly connected daemon.
async fn read_daemon_state(
    client: &DaemonClient,
) -> Result<(DaemonIdentity, DaemonStamp, TaggedPanes), DaemonError> {
    let (identity, stamp) = identify(client).await?;
    let panes = list_tagged_panes(client).await?;
    Ok((identity, stamp, panes))
}

fn is_pane_gone(err: &DaemonError) -> bool {
    match err {
        DaemonError::PaneNotFound(_) => true,
        DaemonError::Remote { code, .. } => code == "pane_not_found",
        _ => false,
    }
}

async fn report_connection_failure(
    state: &StdMutex<ConnectionState>,
    event_tx: &async_channel::Sender<DaemonUiEvent>,
    connection_generation: u64,
    message: String,
    retry: bool,
    restart_failed: bool,
) {
    {
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.generation != connection_generation {
            return;
        }
        clear_active_connection(&mut guard);
    }
    let _ = event_tx
        .send(DaemonUiEvent::ConnectionFailed {
            connection_generation,
            message,
            retry,
        })
        .await;
    if restart_failed {
        let _ = event_tx
            .send(DaemonUiEvent::Error {
                context: "restart_daemon",
                message: RESTART_DAEMON_FAILED.to_owned(),
                reason: None,
                asker: None,
            })
            .await;
    }
}

/// Text for a known error kind. Anything else shows no reason.
fn daemon_error_reason(err: &DaemonError) -> Option<&'static str> {
    match err {
        DaemonError::Io(io_err) if io_err.kind() == io::ErrorKind::TimedOut => Some("timed out"),
        DaemonError::Disconnected => Some("connection lost"),
        DaemonError::ShuttingDown => Some("the daemon is shutting down"),
        DaemonError::PaneNotFound(_) => Some("the terminal no longer exists"),
        DaemonError::LimitExceeded(_) => Some("a limit was reached"),
        DaemonError::InputBackpressure(_) | DaemonError::ClientBackpressure => {
            Some("the daemon is busy")
        }
        DaemonError::Remote { code, message } if code == "spawn_failed" => {
            pane_start_reason(message)
        }
        _ => None,
    }
}

/// Text for a pane start the daemon refused or gave up on. The protocol gives these no code of
/// their own, so the whole message is compared with the daemon's; one that differs, as from a
/// daemon of another version, shows no reason.
fn pane_start_reason(message: &str) -> Option<&'static str> {
    [
        (PANE_START_LATE, "the command may still run briefly"),
        (PANE_START_STUCK, "a similar start may still run"),
        (PANE_START_LIMIT, "many earlier starts may still run"),
    ]
    .into_iter()
    .find(|&(sent, _)| message == sanitize_ipc_error_message(&DaemonError::LimitExceeded(sent)))
    .map(|(_, reason)| reason)
}

/// How long the daemon has to say who reads a drop, as what is typed after it waits.
const FRONT_ANSWER_LIMIT: Duration = Duration::from_millis(500);

/// Types the paths into `pane_id`, quoted for who reads there now; nothing once it is gone.
async fn type_dropped(
    client: &DaemonClient,
    pane_id: PaneId,
    paths: &[PathBuf],
    bracketed: bool,
    agent: bool,
    events: &async_channel::Sender<DaemonUiEvent>,
) -> Result<(), DaemonError> {
    let answer = tokio::time::timeout(FRONT_ANSWER_LIMIT, client.foreground_program(pane_id)).await;
    let program = match answer {
        Ok(Ok(program)) => program,
        Ok(Err(err)) if is_pane_gone(&err) => return Ok(()),
        Ok(Err(_)) | Err(_) => None,
    };
    let (line, left_out) = dropped_paths(paths, program.as_deref(), agent, bracketed);
    if left_out > 0 {
        // Never waits: the UI being busy must not hold what is typed.
        let _ = events.try_send(DaemonUiEvent::DropLeftOut {
            left_out,
            total: paths.len(),
            program,
        });
    }
    let bytes = encode_paste_bytes(&line, bracketed);
    if bytes.is_empty() {
        return Ok(());
    }
    client.send_input_async(pane_id, bytes).await
}

async fn run_rpc<T, F>(fut: F) -> Result<T, DaemonError>
where
    F: Future<Output = Result<T, DaemonError>>,
{
    match tokio::time::timeout(RPC_TIMEOUT, fut).await {
        Ok(res) => res,
        Err(_) => Err(DaemonError::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            "daemon RPC timed out",
        ))),
    }
}

fn is_connection_generation_current(
    state: &StdMutex<ConnectionState>,
    expected_generation: u64,
) -> bool {
    let guard = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.generation == expected_generation && guard.client.is_some()
}

fn sanitize_bounded_reason(redactor: Option<&Redactor>, raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let Some(redactor) = redactor else {
        return REDACTOR_UNAVAILABLE_REASON.to_owned();
    };
    redactor
        .redact_and_sanitize(raw, true, MAX_CONTROL_PLANE_REASON_BYTES)
        .trim()
        .to_owned()
}

fn safe_daemon_error_kind(err: &DaemonError) -> &'static str {
    match err {
        DaemonError::Io(io_err) if io_err.kind() == io::ErrorKind::TimedOut => "timeout",
        DaemonError::Io(_) => "io",
        DaemonError::Protocol(_) => "protocol",
        DaemonError::Codec(_) => "codec",
        DaemonError::Vt(_) => "vt",
        DaemonError::Pty(_) => "pty",
        DaemonError::Store(_) => "store",
        DaemonError::Redact(_) => "redact",
        DaemonError::Timeline(_) => "timeline",
        DaemonError::MissingRuntimeDir => "missing_runtime_dir",
        DaemonError::UnsafeSocketPath { .. } => "unsafe_socket_path",
        DaemonError::InsecurePermissions { .. } => "insecure_permissions",
        DaemonError::AlreadyRunning(_) => "already_running",
        DaemonError::DatabaseInUse(_) => "database_in_use",
        DaemonError::UnsafeLockFile { .. } => "unsafe_lock_file",
        DaemonError::LockFailed { .. } => "lock_failed",
        DaemonError::ListenFailed { .. } => "listen_failed",
        DaemonError::InvalidEndpoint { .. } => "invalid_endpoint",
        DaemonError::Disconnected => "disconnected",
        DaemonError::Remote { .. } => "remote",
        DaemonError::UnexpectedReply { .. } => "unexpected_reply",
        DaemonError::PaneNotFound(_) => "pane_not_found",
        DaemonError::ShuttingDown => "shutting_down",
        DaemonError::InvalidRequest(_) => "invalid_request",
        DaemonError::LimitExceeded(_) => "limit_exceeded",
        DaemonError::InputBackpressure(_) => "input_backpressure",
        DaemonError::ClientBackpressure => "client_backpressure",
        DaemonError::InternalClosed => "internal_closed",
    }
}

/// Connection failure text for the UI, never carrying a local path.
fn connection_failure_message(err: &DaemonError) -> String {
    match err {
        // The sanitizer drops the paths these carry.
        DaemonError::Io(_)
        | DaemonError::AlreadyRunning(_)
        | DaemonError::DatabaseInUse(_)
        | DaemonError::UnsafeLockFile { .. }
        | DaemonError::LockFailed { .. }
        | DaemonError::ListenFailed { .. }
        | DaemonError::UnsafeSocketPath { .. }
        | DaemonError::InsecurePermissions { .. }
        | DaemonError::InvalidEndpoint { .. } => sanitize_ipc_error_message(err),
        DaemonError::Store(_) => "could not open the state store".to_owned(),
        DaemonError::MissingRuntimeDir => "no runtime directory for the daemon".to_owned(),
        DaemonError::Protocol(_) => "the daemon reply could not be read".to_owned(),
        DaemonError::Disconnected => "the daemon closed the connection".to_owned(),
        _ => "could not connect to the daemon".to_owned(),
    }
}

fn next_control_plane_event_seq(counter: &AtomicU64) -> u64 {
    counter.fetch_add(1, Ordering::AcqRel).saturating_add(1)
}

fn safe_remote_error_code(code: &str) -> &'static str {
    match code {
        "approval_not_applied" => "approval_not_applied",
        "approval_not_found" => "approval_not_found",
        "approval_already_resolved" => "approval_already_resolved",
        "approval_digest_mismatch" => "approval_digest_mismatch",
        "approval_expired" => "approval_expired",
        "approval_cas_conflict" => "approval_cas_conflict",
        "digest_mismatch" => "digest_mismatch",
        "store_error" => "store_error",
        "invalid_request" => "invalid_request",
        "capacity_exceeded" => "capacity_exceeded",
        "rate_limited" => "rate_limited",
        "timeout" => "timeout",
        "internal" => "internal",
        "unauthorized" => "unauthorized",
        "unsupported" => "unsupported",
        "pane_not_found" => "pane_not_found",
        "pane_closed" => "pane_closed",
        "pane_closing" => "pane_closing",
        _ => "unknown",
    }
}

fn log_control_plane_rpc_error(rpc: &'static str, err: &DaemonError) {
    let error_kind = safe_daemon_error_kind(err);
    if let DaemonError::Remote { code, .. } = err {
        let remote_code = safe_remote_error_code(code);
        tracing::debug!(rpc, error_kind, remote_code, "control-plane RPC failed");
    } else {
        tracing::debug!(rpc, error_kind, "control-plane RPC failed");
    }
}

fn is_disconnect_error(err: &DaemonError) -> bool {
    matches!(err, DaemonError::Disconnected | DaemonError::ShuttingDown)
}

async fn fetch_and_emit_asks(
    client: &DaemonClient,
    event_tx: &async_channel::Sender<DaemonUiEvent>,
    event_seq: &AtomicU64,
    connection_generation: u64,
    enabled: bool,
) -> bool {
    if !enabled {
        return true;
    }
    let snapshot_seq = event_seq.load(Ordering::Acquire);
    match run_rpc(client.list_pending_asks()).await {
        Ok(asks) => event_tx
            .send(DaemonUiEvent::PendingAsksSnapshot {
                asks,
                snapshot_seq,
                connection_generation,
            })
            .await
            .is_ok(),
        Err(err) => {
            log_control_plane_rpc_error("list_pending_asks", &err);
            !is_disconnect_error(&err)
        }
    }
}

/// The peers with their places, or the peers alone from a daemon too old to place them.
/// `proto_minor` keeps the daemon's version for the connection, so it is asked for only once.
async fn read_peers(
    client: &DaemonClient,
    proto_minor: &mut Option<u16>,
) -> Result<PeersRead, DaemonError> {
    let Some(located) = client.list_mthop_peer_locations().await? else {
        return Ok(PeersRead {
            peers: client.list_mthop_peers().await?,
            places: Vec::new(),
            accounts: Vec::new(),
            can_forget: false,
        });
    };
    let minor = match *proto_minor {
        Some(known) => known,
        None => *proto_minor.insert(client.ping().await?.1),
    };
    // The daemon runs on this machine, and it cannot run `mthop` on Windows.
    let can_forget = !cfg!(windows) && minor >= MTHOP_FORGET_MIN_MINOR;
    let any_closed = located
        .iter()
        .any(|located| located.location == MthopPeerLocation::Closed);
    let (resumable, accounts) = if !cfg!(windows) && minor >= MTHOP_RESUME_MIN_MINOR && any_closed {
        // At once, so that both together take no longer than one may.
        tokio::join!(
            read_extra("list_mthop_resumable", client.list_mthop_resumable()),
            read_extra(
                "list_mthop_session_accounts",
                client.list_mthop_session_accounts()
            ),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let (peers, places) = located
        .into_iter()
        .map(|located| {
            let place = PeerPlace {
                key: located.key,
                location: located.location,
                resume: resumable
                    .iter()
                    .find(|session| session.key == located.key)
                    .copied(),
            };
            (located.peer, place)
        })
        .unzip();
    Ok(PeersRead {
        peers,
        places,
        accounts,
        can_forget,
    })
}

/// What one read of the peers gave.
struct PeersRead {
    peers: Vec<MthopPeerSummary>,
    places: Vec<PeerPlace>,
    accounts: Vec<MthopSessionAccount>,
    can_forget: bool,
}

/// Something shown beside the list: failing or hanging, it costs only itself, never the list.
async fn read_extra<T>(
    what: &'static str,
    read: impl Future<Output = Result<Option<Vec<T>>, DaemonError>>,
) -> Vec<T> {
    match tokio::time::timeout(RPC_TIMEOUT / 2, read).await {
        Ok(answer) => answer
            .inspect_err(|err| log_control_plane_rpc_error(what, err))
            .ok()
            .flatten()
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

async fn fetch_and_emit_peers(
    client: &DaemonClient,
    event_tx: &async_channel::Sender<DaemonUiEvent>,
    connection_generation: u64,
    enabled: bool,
    proto_minor: &mut Option<u16>,
) -> bool {
    if !enabled {
        return true;
    }
    let read_ms = unix_now_ms();
    match run_rpc(read_peers(client, proto_minor)).await {
        Ok(PeersRead {
            peers,
            places,
            accounts,
            can_forget,
        }) => {
            let bus = if peers.is_empty() {
                run_rpc(client.mthop_bus_state())
                    .await
                    .inspect_err(|err| log_control_plane_rpc_error("mthop_bus_state", err))
                    .unwrap_or_default()
            } else {
                None
            };
            event_tx
                .send(DaemonUiEvent::MthopPeersSnapshot {
                    peers,
                    places,
                    accounts,
                    can_forget,
                    bus,
                    read_ms,
                    connection_generation,
                })
                .await
                .is_ok()
        }
        Err(err) => {
            log_control_plane_rpc_error("list_mthop_peers", &err);
            !is_disconnect_error(&err)
        }
    }
}

async fn fetch_and_emit_timeline(
    client: &DaemonClient,
    event_tx: &async_channel::Sender<DaemonUiEvent>,
    connection_generation: u64,
    enabled: bool,
    pane_id: Option<PaneId>,
    limit: u32,
) -> bool {
    if !enabled {
        return true;
    }
    match run_rpc(client.list_timeline(pane_id, limit)).await {
        Ok(events) => event_tx
            .send(DaemonUiEvent::TimelineSnapshot {
                pane_id,
                events,
                connection_generation,
            })
            .await
            .is_ok(),
        Err(err) => {
            log_control_plane_rpc_error("list_timeline", &err);
            !is_disconnect_error(&err)
        }
    }
}

async fn fetch_and_emit_hooks(
    client: &DaemonClient,
    event_tx: &async_channel::Sender<DaemonUiEvent>,
    connection_generation: u64,
    enabled: bool,
    limit: Option<u32>,
    feed: &mut HookFeed,
) -> bool {
    if !enabled {
        return true;
    }
    let max = u32::try_from(MAX_HOOK_EVENTS).unwrap_or(u32::MAX);
    let failed = DaemonUiEvent::HookEventsFailed {
        connection_generation,
    };
    match read_hook_history(client, limit.unwrap_or(max), &mut feed.cursor).await {
        Ok(mut update) => {
            let any = !update.events_mut().is_empty();
            // Not only as many as the events read: newer decisions would push theirs out.
            let decisions = read_decisions(client, if any { max } else { 0 }).await;
            let event = if let Ok(update) = feed.redact(update).await {
                DaemonUiEvent::HookHistorySnapshot {
                    update,
                    decisions,
                    connection_generation,
                }
            } else {
                // Nothing was delivered, so the next read starts over.
                feed.cursor = None;
                failed
            };
            event_tx.send(event).await.is_ok()
        }
        Err(err) => {
            log_control_plane_rpc_error("list_hook_history", &err);
            !is_disconnect_error(&err) && event_tx.send(failed).await.is_ok()
        }
    }
}

/// Who decided the newest `limit` approvals. Empty when it cannot be read: the history is shown
/// without it.
async fn read_decisions(client: &DaemonClient, limit: u32) -> Vec<ApprovalDecisionRecord> {
    if limit == 0 {
        return Vec::new();
    }
    run_rpc(client.approval_decisions(limit))
        .await
        .unwrap_or_else(|err| {
            log_control_plane_rpc_error("list_approval_decisions", &err);
            Vec::new()
        })
}

/// What the control-plane worker keeps between reads of the hook history.
struct HookFeed {
    redactor: Option<Arc<Redactor>>,
    cursor: Option<HookEventCursor>,
    /// Redacted rows of the last listing from a daemon without a cursor, which sends the
    /// whole history on every read.
    legacy_rows: HashMap<u64, HookHistoryEntry>,
}

impl HookFeed {
    fn new(redactor: Option<Arc<Redactor>>) -> Self {
        Self {
            redactor,
            cursor: None,
            legacy_rows: HashMap::new(),
        }
    }

    /// Redacts a reply on a blocking thread, so that the UI only ever receives redacted rows.
    async fn redact(
        &mut self,
        mut update: HookHistoryUpdate,
    ) -> Result<HookHistoryUpdate, tokio::task::JoinError> {
        let redactor = self.redactor.clone();
        let mut held = std::mem::take(&mut self.legacy_rows);
        let (update, held) = tokio::task::spawn_blocking(move || {
            redact_hook_update(redactor.as_deref(), &mut held, &mut update);
            (update, held)
        })
        .await?;
        self.legacy_rows = held;
        Ok(update)
    }
}

/// Redacts the events of a reply, reusing the rows already in `held`.
fn redact_hook_update(
    redactor: Option<&Redactor>,
    held: &mut HashMap<u64, HookHistoryEntry>,
    update: &mut HookHistoryUpdate,
) {
    let clean = |raw: &str, single_line: bool, max_bytes: usize| match redactor {
        _ if raw.is_empty() => String::new(),
        Some(redactor) => redactor.redact_and_sanitize(raw, single_line, max_bytes),
        None => REDACTOR_UNAVAILABLE_PLACEHOLDER.to_owned(),
    };
    let legacy = matches!(
        update,
        HookHistoryUpdate::Full {
            instance_id: None,
            ..
        }
    );
    for entry in update.events_mut() {
        if let Some(known) = held.get(&entry.event.hook_event_id)
            && known.event.created_at_ms == entry.event.created_at_ms
        {
            entry.event = known.event.clone();
            entry.tool.clone_from(&known.tool);
            continue;
        }
        let ev = &mut entry.event;
        ev.hook_name = clean(&ev.hook_name, true, MAX_PROTOCOL_TAG_BYTES);
        ev.agent_kind = clean(&ev.agent_kind, true, MAX_PROTOCOL_TAG_BYTES);
        ev.detail = clean(&ev.detail, false, MAX_PROTOCOL_TEXT_BYTES);
        ev.outcome = ev
            .outcome
            .as_deref()
            .map(|outcome| clean(outcome, true, MAX_PROTOCOL_TAG_BYTES));
        if let Some(tool) = entry.tool.as_mut() {
            tool.0 = clean(&tool.0, true, MAX_PROTOCOL_TAG_BYTES);
        }
    }
    if legacy {
        *held = update
            .events_mut()
            .iter()
            .map(|entry| (entry.event.hook_event_id, entry.clone()))
            .collect();
    }
}

fn newest_hook_cursor(history: &HookHistory) -> Option<HookEventCursor> {
    history
        .events
        .iter()
        .map(|entry| entry.event.hook_event_id)
        .max()
        .map(|hook_event_id| HookEventCursor {
            instance_id: history.instance_id,
            hook_event_id,
        })
}

/// Reads what is new after `cursor`, or the whole history when there is no cursor or the
/// daemon cannot continue from it.
async fn read_hook_history(
    client: &DaemonClient,
    limit: u32,
    cursor: &mut Option<HookEventCursor>,
) -> Result<HookHistoryUpdate, DaemonError> {
    let query = HookHistoryQuery {
        limit: Some(limit),
        approvals_only: false,
        after: None,
    };
    if let Some(after) = *cursor {
        let newer = run_rpc(client.list_hook_history(HookHistoryQuery {
            after: Some(after),
            ..query
        }))
        .await?;
        match newer {
            Some(history) if !history.reset && !history.truncated => {
                *cursor = newest_hook_cursor(&history).or(Some(after));
                return Ok(HookHistoryUpdate::New {
                    events: history.events,
                });
            }
            _ => *cursor = None,
        }
    }
    let Some(history) = run_rpc(client.list_hook_history(query)).await? else {
        let events = run_rpc(client.list_hook_events(Some(limit))).await?;
        return Ok(HookHistoryUpdate::legacy(events, limit));
    };
    // Taken only once every request has answered: a failed one leaves no cursor, so the
    // next read lists everything again.
    let next = newest_hook_cursor(&history);
    let instance_id = history.instance_id;
    let mut events = history.events;
    let mut cut = HistoryCut::None;
    if history.truncated {
        cut = HistoryCut::Approvals;
        // The whole history also wants the approvals that newer notices pushed out.
        if usize::try_from(limit).is_ok_and(|limit| limit >= MAX_HOOK_EVENTS) {
            let approvals = run_rpc(client.list_hook_history(HookHistoryQuery {
                approvals_only: true,
                ..query
            }))
            .await?;
            if let Some(approvals) = approvals {
                if !approvals.truncated {
                    cut = HistoryCut::Events;
                }
                let held: HashSet<u64> = events
                    .iter()
                    .map(|entry| entry.event.hook_event_id)
                    .collect();
                // Anything newer than the cursor arrives with the next read.
                let newest = next.map_or(0, |next| next.hook_event_id);
                events.extend(approvals.events.into_iter().filter(|entry| {
                    let id = entry.event.hook_event_id;
                    id <= newest && !held.contains(&id)
                }));
                events.sort_by_key(|entry| {
                    std::cmp::Reverse((entry.event.created_at_ms, entry.event.hook_event_id))
                });
            }
        }
    }
    *cursor = next;
    Ok(HookHistoryUpdate::Full {
        instance_id: Some(instance_id),
        events,
        cut,
        limit,
    })
}

async fn execute_control_plane_refresh(
    client: &DaemonClient,
    event_tx: &async_channel::Sender<DaemonUiEvent>,
    event_seq: &AtomicU64,
    connection_generation: u64,
    req: ControlPlaneRefreshRequest,
    hooks: &mut HookFeed,
    proto_minor: &mut Option<u16>,
) -> bool {
    if req.mask.hooks_reload {
        hooks.cursor = None;
    }
    let (asks_ok, peers_ok, timeline_ok, hooks_ok) = tokio::join!(
        fetch_and_emit_asks(
            client,
            event_tx,
            event_seq,
            connection_generation,
            req.mask.asks,
        ),
        fetch_and_emit_peers(
            client,
            event_tx,
            connection_generation,
            req.mask.peers,
            proto_minor,
        ),
        fetch_and_emit_timeline(
            client,
            event_tx,
            connection_generation,
            req.mask.timeline,
            req.timeline_pane,
            req.timeline_limit,
        ),
        fetch_and_emit_hooks(
            client,
            event_tx,
            connection_generation,
            req.mask.hooks,
            req.hook_events_limit,
            hooks,
        ),
    );

    asks_ok && peers_ok && timeline_ok && hooks_ok
}

async fn run_control_plane_worker(
    client: Arc<DaemonClient>,
    event_tx: async_channel::Sender<DaemonUiEvent>,
    refresh_state: Arc<ControlPlaneRefreshState>,
    event_seq: Arc<AtomicU64>,
    connection_generation: u64,
    mut hooks: HookFeed,
) {
    // Immediately hydrate control-plane snapshots right after `Connected` is delivered.
    refresh_state.request_initial_hydration();
    let mut last_refresh_at: Option<tokio::time::Instant> = None;
    let mut periodic = PeriodicRead {
        read_at: tokio::time::Instant::now(),
    };
    // This worker serves one connection.
    let mut proto_minor = None;

    loop {
        let mut req = refresh_state.take_pending();
        // Checked here too: requests may leave no moment to wait in.
        periodic.add_if_due(&mut req, tokio::time::Instant::now());
        if !req.mask.is_empty() {
            if let Some(last) = last_refresh_at {
                let min_next = last + CONTROL_PLANE_REFRESH_MIN_INTERVAL;
                let now = tokio::time::Instant::now();
                if min_next > now {
                    tokio::time::sleep_until(min_next).await;
                }
                let drained = refresh_state.take_pending();
                let mut merged = req.mask;
                merged.merge(drained.mask);
                req = ControlPlaneRefreshRequest {
                    mask: merged,
                    timeline_pane: drained.timeline_pane,
                    timeline_limit: drained.timeline_limit,
                    hook_events_limit: drained.hook_events_limit,
                    active: drained.active,
                };
            }

            if !execute_control_plane_refresh(
                &client,
                &event_tx,
                &event_seq,
                connection_generation,
                req,
                &mut hooks,
                &mut proto_minor,
            )
            .await
            {
                return;
            }
            let now = tokio::time::Instant::now();
            last_refresh_at = Some(now);
            periodic.refreshed(&req, now);
            continue;
        }

        tokio::select! {
            () = tokio::time::sleep_until(periodic.deadline(req.active)) => {}
            () = refresh_state.notify.notified() => {}
        }
    }
}

async fn await_embedded_shutdown(
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_task: Option<JoinHandle<()>>,
) {
    if let Some(tx) = shutdown_tx {
        let _ = tx.send(());
    }
    if let Some(task) = server_task {
        let abort_handle = task.abort_handle();
        if tokio::time::timeout(EMBEDDED_SHUTDOWN_TIMEOUT, task)
            .await
            .is_err()
        {
            abort_handle.abort();
        }
    }
}

fn shutdown_embedded_server(
    rt: &TokioHandle,
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_task: Option<JoinHandle<()>>,
) {
    if let Some(tx) = shutdown_tx {
        let _ = tx.send(());
    }
    let Some(task) = server_task else {
        return;
    };
    let abort_handle = task.abort_handle();
    if TokioHandle::try_current().is_err() {
        if rt
            .block_on(tokio::time::timeout(EMBEDDED_SHUTDOWN_TIMEOUT, task))
            .is_err()
        {
            abort_handle.abort();
        }
    } else {
        rt.spawn(async move {
            if tokio::time::timeout(EMBEDDED_SHUTDOWN_TIMEOUT, task)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
        });
    }
}

enum ControlPlaneEventTrigger {
    None,
    Mask(ControlPlaneRefreshMask),
    HookNotice,
}

fn map_daemon_event(
    event: DaemonEvent,
    control_plane_event_seq: &AtomicU64,
    pending_resizes: &PendingResizes,
    redactor: Option<&Redactor>,
    connection_generation: u64,
) -> (DaemonUiEvent, ControlPlaneEventTrigger) {
    match event {
        DaemonEvent::RenderDelta {
            pane_id,
            seq,
            delta,
        } => (
            DaemonUiEvent::RenderDelta {
                pane_id,
                seq,
                delta: Box::new(delta),
                connection_generation,
            },
            ControlPlaneEventTrigger::None,
        ),
        // Read from the connection itself; this only draws again.
        DaemonEvent::ApprovalLevelChanged(_) => (
            DaemonUiEvent::ApprovalLevelSent,
            ControlPlaneEventTrigger::None,
        ),
        DaemonEvent::KeyModeChanged { pane_id, key_mode } => (
            DaemonUiEvent::KeyModeChanged {
                pane_id,
                key_mode,
                connection_generation,
            },
            ControlPlaneEventTrigger::None,
        ),
        DaemonEvent::PaneStatusUpdate(update) => (
            DaemonUiEvent::PaneStatusUpdate {
                update,
                connection_generation,
            },
            ControlPlaneEventTrigger::None,
        ),
        DaemonEvent::PaneClosed { pane_id, exit_code } => {
            pending_resizes.cancel_pane(pane_id);
            (
                DaemonUiEvent::PaneClosed {
                    pane_id,
                    exit_code,
                    connection_generation,
                },
                ControlPlaneEventTrigger::Mask(ControlPlaneRefreshMask::ASKS_ONLY),
            )
        }
        DaemonEvent::ApprovalRequest(request) => {
            let event_seq = next_control_plane_event_seq(control_plane_event_seq);
            (
                DaemonUiEvent::ApprovalRequest {
                    request,
                    event_seq,
                    connection_generation,
                },
                ControlPlaneEventTrigger::Mask(ControlPlaneRefreshMask::ASKS_AND_TIMELINE),
            )
        }
        DaemonEvent::ApprovalResolved {
            approval_id,
            applied,
            reason,
        } => {
            let event_seq = next_control_plane_event_seq(control_plane_event_seq);
            let safe_reason = reason
                .as_deref()
                .map(|text| sanitize_bounded_reason(redactor, text));
            (
                DaemonUiEvent::ApprovalResolved {
                    approval_id,
                    applied,
                    reason: safe_reason,
                    event_seq,
                    connection_generation,
                },
                ControlPlaneEventTrigger::Mask(ControlPlaneRefreshMask::ASKS_TIMELINE_AND_HOOKS),
            )
        }
        DaemonEvent::ClipboardWrite { pane_id, text } => (
            DaemonUiEvent::ClipboardWrite {
                pane_id,
                text,
                connection_generation,
            },
            ControlPlaneEventTrigger::None,
        ),
        DaemonEvent::HookEventNotice(notice) => (
            DaemonUiEvent::HookEventNotice {
                notice,
                connection_generation,
            },
            ControlPlaneEventTrigger::HookNotice,
        ),
        DaemonEvent::Error { code, message } => (
            DaemonUiEvent::Error {
                context: "daemon_event",
                message: format!("{code}: {message}"),
                reason: None,
                asker: None,
            },
            ControlPlaneEventTrigger::None,
        ),
    }
}

/// Returns `true` only when `err` indicates that no `termothd` listener exists yet.
///
/// Security, permission, missing runtime directory, and endpoint validation errors return `false`
/// so callers fail closed without spawning a daemon or falling back to an embedded server.
fn is_no_listener_error(err: &DaemonError) -> bool {
    match err {
        DaemonError::Io(io_err) => matches!(
            io_err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        ),
        _ => false,
    }
}

/// Returns `true` for errors that may legitimately occur transiently while connecting to a
/// newly bound in-process embedded server.
#[cfg(windows)]
fn is_embedded_retryable_error(err: &DaemonError) -> bool {
    is_no_listener_error(err)
        || matches!(
            err,
            DaemonError::Io(io_err)
                if io_err.kind() == io::ErrorKind::WouldBlock
                    || io_err.raw_os_error() == Some(231)
        )
}

/// Returns `true` for errors that may legitimately occur transiently while connecting to a
/// newly bound in-process embedded server.
#[cfg(not(windows))]
fn is_embedded_retryable_error(err: &DaemonError) -> bool {
    is_no_listener_error(err)
}

/// Returns `true` for errors that may legitimately occur transiently while polling a freshly
/// spawned sibling `termothd` before it finishes binding and hardening its IPC endpoint.
#[cfg(target_os = "macos")]
fn is_post_spawn_retryable_error(err: &DaemonError) -> bool {
    // On macOS, `bind()` creates the socket file before `harden_socket_file()` applies `0o600`.
    // Only tolerate that brief socket-mode window during post-spawn polling, never on initial
    // pre-spawn connect and never for parent directory permissions (`0o700`).
    is_embedded_retryable_error(err)
        || matches!(
            err,
            DaemonError::InsecurePermissions {
                expected: 0o600,
                ..
            }
        )
}

/// Returns `true` for errors that may legitimately occur transiently while polling a freshly
/// spawned sibling `termothd` before it finishes binding and hardening its IPC endpoint.
#[cfg(not(target_os = "macos"))]
fn is_post_spawn_retryable_error(err: &DaemonError) -> bool {
    is_embedded_retryable_error(err)
}

fn validate_sibling_paths(parent: &Path, candidate: &Path, reference_exe: &Path) -> bool {
    let Ok(parent_meta) = std::fs::symlink_metadata(parent) else {
        return false;
    };
    if parent_meta.file_type().is_symlink() || !parent_meta.file_type().is_dir() {
        return false;
    }

    let Ok(candidate_meta) = std::fs::symlink_metadata(candidate) else {
        return false;
    };
    if candidate_meta.file_type().is_symlink() || !candidate_meta.file_type().is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        let Ok(exe_meta) = std::fs::symlink_metadata(reference_exe) else {
            return false;
        };
        let exe_uid = exe_meta.uid();
        let parent_uid = parent_meta.uid();
        let cand_uid = candidate_meta.uid();

        if (parent_uid != 0 && parent_uid != exe_uid) || (parent_meta.mode() & 0o022) != 0 {
            tracing::warn!(
                dir = %parent.display(),
                "refusing sibling termothd in untrusted or group/world-writable directory"
            );
            return false;
        }
        if (cand_uid != 0 && cand_uid != exe_uid)
            || (candidate_meta.mode() & 0o022) != 0
            || (candidate_meta.mode() & 0o111) == 0
        {
            tracing::warn!(
                binary = %candidate.display(),
                "refusing sibling termothd with unsafe ownership or permissions"
            );
            return false;
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        let _ = reference_exe;
        if (parent_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || (candidate_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return false;
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = reference_exe;
    }

    true
}

fn sibling_daemon_binary() -> Option<(PathBuf, PathBuf)> {
    let current_exe = std::env::current_exe().ok()?;
    let parent = current_exe.parent()?;
    let binary_name = if cfg!(windows) {
        "termothd.exe"
    } else {
        "termothd"
    };
    let candidate = parent.join(binary_name);
    validate_sibling_paths(parent, &candidate, &current_exe)
        .then(|| (candidate, safe_spawn_dir(parent)))
}

fn safe_spawn_dir(parent: &Path) -> PathBuf {
    let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(home) = std::env::var_os(home_var).filter(|v| !v.is_empty()) {
        let home_path = PathBuf::from(home);
        if home_path.is_absolute()
            && std::fs::symlink_metadata(&home_path)
                .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
        {
            return home_path;
        }
    }
    parent.to_path_buf()
}

struct SiblingChildGuard {
    child: Option<tokio::process::Child>,
    rt: TokioHandle,
    kill_on_drop: bool,
}

impl SiblingChildGuard {
    fn new(child: tokio::process::Child, rt: TokioHandle) -> Self {
        Self {
            child: Some(child),
            rt,
            kill_on_drop: true,
        }
    }

    fn exited(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return true;
        };
        match child.try_wait() {
            Ok(Some(_)) => {
                self.child = None;
                true
            }
            Ok(None) | Err(_) => false,
        }
    }

    fn detach_with_reaper(mut self) {
        self.kill_on_drop = false;
        if let Some(mut child) = self.child.take() {
            self.rt.spawn(async move {
                let _ = child.wait().await;
            });
        }
    }

    async fn kill_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
        }
    }
}

impl Drop for SiblingChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let kill = self.kill_on_drop;
            self.rt.spawn(async move {
                if kill {
                    let _ = child.kill().await;
                } else {
                    let _ = child.wait().await;
                }
            });
        }
    }
}

struct ConnectedDaemon {
    client: DaemonClient,
    embedded: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectMode {
    /// Connect, starting a daemon when none listens.
    Start,
    /// Shut the connected daemon down, then as [`Self::Start`].
    Restart,
    /// Connect only to a daemon that someone else starts.
    Wait,
}

/// A connected daemon that said who it is and which panes it has.
struct Session {
    client: Arc<DaemonClient>,
    event_stream: Option<DaemonEventStream>,
    embedded: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
    identity: DaemonIdentity,
    daemon: DaemonStamp,
    existing_panes: Vec<PaneSummary>,
    pane_tags: Vec<(PaneId, u64)>,
}

struct ConnectFailure {
    message: String,
    retry: bool,
    /// The daemon is on its way out: a new one can be started once it is gone.
    ending: bool,
}

impl ConnectFailure {
    /// Security, permission and setup errors need the user: looking again cannot heal them.
    fn from_error(err: &DaemonError) -> Self {
        tracing::warn!(error = %err, "failed to connect to or start termothd");
        Self {
            message: connection_failure_message(err),
            retry: is_post_spawn_retryable_error(err)
                || matches!(
                    err,
                    DaemonError::AlreadyRunning(_)
                        | DaemonError::DatabaseInUse(_)
                        | DaemonError::Disconnected
                ),
            ending: false,
        }
    }
}

async fn start_session(rt: &TokioHandle) -> Result<Session, ConnectFailure> {
    start_session_with(|| connect_or_start_daemon(rt)).await
}

async fn start_session_with<F>(mut connect: impl FnMut() -> F) -> Result<Session, ConnectFailure>
where
    F: Future<Output = Result<ConnectedDaemon, DaemonError>>,
{
    let deadline = tokio::time::Instant::now() + ENDING_DAEMON_TIMEOUT;
    loop {
        let connected = connect()
            .await
            .map_err(|err| ConnectFailure::from_error(&err))?;
        match open_session(connected).await {
            // The app before this one is still ending its daemon: start a new one after it.
            Err(failure) if failure.ending && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(OWNER_RETRY_DELAY).await;
            }
            opened => return opened,
        }
    }
}

/// Looks for a daemon until one answers. Never starts one.
async fn wait_for_session(state: &StdMutex<ConnectionState>) -> Result<Session, ConnectFailure> {
    let mut delay = WAIT_FIRST_DELAY;
    let mut unusable = 0;
    loop {
        tokio::time::sleep(delay).await;
        delay = WAIT_MAX_DELAY.min(delay * 2);
        let failure = match DaemonClient::connect_default().await {
            Ok(client) => {
                let connected = ConnectedDaemon {
                    client,
                    embedded: None,
                };
                match open_session(connected).await {
                    Ok(session) => return Ok(session),
                    // One that is leaving reads badly once; an incompatible one every time.
                    Err(failure) => Some(failure),
                }
            }
            // A socket is briefly too open while it is being bound, and forever if left so.
            Err(err @ DaemonError::InsecurePermissions { .. })
                if is_post_spawn_retryable_error(&err) =>
            {
                Some(ConnectFailure::from_error(&err))
            }
            Err(err) if is_post_spawn_retryable_error(&err) => None,
            Err(err) => return Err(ConnectFailure::from_error(&err)),
        };
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .failed_looks += 1;
        match failure {
            // One that is ending will be gone: however long it takes, look again.
            Some(failure) if failure.ending => {}
            Some(failure) => {
                unusable += 1;
                if unusable >= WAIT_UNUSABLE_LIMIT {
                    return Err(ConnectFailure {
                        retry: false,
                        ..failure
                    });
                }
            }
            None => unusable = 0,
        }
    }
}

/// Reads the daemon's state before the client is installed, so no pane id reaches an
/// unidentified daemon.
async fn open_session(connected: ConnectedDaemon) -> Result<Session, ConnectFailure> {
    let ConnectedDaemon {
        mut client,
        embedded,
    } = connected;
    let event_stream = client.take_events();
    let client = Arc::new(client);
    if presence::join(&client).await {
        return Err(ConnectFailure {
            message: DAEMON_STATE_UNREADABLE.to_owned(),
            retry: true,
            ending: true,
        });
    }
    match read_daemon_state(&client).await {
        Ok((identity, daemon, (existing_panes, pane_tags))) => {
            if let Err(err) = run_rpc(client.accept_clipboard_writes()).await {
                tracing::debug!(
                    kind = safe_daemon_error_kind(&err),
                    "failed to ask for clipboard writes"
                );
            }
            Ok(Session {
                client,
                event_stream,
                embedded,
                identity,
                daemon,
                existing_panes,
                pane_tags,
            })
        }
        Err(err) => {
            tracing::warn!(
                kind = safe_daemon_error_kind(&err),
                "failed to read the daemon state after connecting"
            );
            if let Some((shutdown_tx, server_task)) = embedded {
                await_embedded_shutdown(Some(shutdown_tx), Some(server_task)).await;
            }
            Err(ConnectFailure {
                message: DAEMON_STATE_UNREADABLE.to_owned(),
                retry: true,
                ending: false,
            })
        }
    }
}

async fn connect_or_start_daemon(rt: &TokioHandle) -> Result<ConnectedDaemon, DaemonError> {
    match DaemonClient::connect_default().await {
        Ok(client) => {
            return Ok(ConnectedDaemon {
                client,
                embedded: None,
            });
        }
        Err(err) if is_no_listener_error(&err) => {
            tracing::debug!(
                error = %err,
                "default termothd endpoint has no listener; attempting auto-start"
            );
        }
        Err(err) => return Err(err),
    }

    if let Some((daemon_bin, safe_cwd)) = sibling_daemon_binary() {
        tracing::info!(binary = %daemon_bin.display(), "spawning sibling termothd daemon");
        let std_cmd = detached_daemon_command(&daemon_bin, &safe_cwd);

        match tokio::process::Command::from(std_cmd).spawn() {
            Ok(child) => {
                let mut child_guard = SiblingChildGuard::new(child, rt.clone());
                let mut last_err: Option<DaemonError> = None;

                for _ in 0..SIBLING_CONNECT_ATTEMPTS {
                    tokio::time::sleep(SIBLING_CONNECT_RETRY_DELAY).await;
                    match DaemonClient::connect_default().await {
                        Ok(client) => {
                            child_guard.detach_with_reaper();
                            return Ok(ConnectedDaemon {
                                client,
                                embedded: None,
                            });
                        }
                        Err(err) if is_post_spawn_retryable_error(&err) => {
                            last_err = Some(err);
                            if child_guard.exited() {
                                tracing::debug!("sibling termothd exited before becoming ready");
                                break;
                            }
                        }
                        Err(err) => {
                            child_guard.kill_and_reap().await;
                            return Err(err);
                        }
                    }
                }

                child_guard.kill_and_reap().await;
                if let Some(err @ DaemonError::InsecurePermissions { .. }) = last_err {
                    return Err(err);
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

    start_embedded_or_join_owner(rt).await
}

/// Starts the in-process daemon, or joins the one that owns the endpoint or the database.
///
/// An owner listens only once its store is open, and may instead be shutting down. So until
/// [`OWNER_WAIT_TIMEOUT`] this alternates between connecting to it and binding again.
async fn start_embedded_or_join_owner(rt: &TokioHandle) -> Result<ConnectedDaemon, DaemonError> {
    let config = DaemonConfig::with_defaults()?;
    let deadline = tokio::time::Instant::now() + OWNER_WAIT_TIMEOUT;
    // A failed connect that says more than "nothing is listening".
    let mut connect_err = None;
    loop {
        let owned = match DaemonServer::bind(config.clone()).await {
            Ok(server) => return connect_embedded(rt, server).await,
            Err(err @ (DaemonError::AlreadyRunning(_) | DaemonError::DatabaseInUse(_))) => err,
            Err(err) => return Err(err),
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(connect_err.unwrap_or(owned));
        }
        tokio::time::sleep(OWNER_RETRY_DELAY).await;
        match DaemonClient::connect_default().await {
            Ok(client) => {
                return Ok(ConnectedDaemon {
                    client,
                    embedded: None,
                });
            }
            Err(err) if is_post_spawn_retryable_error(&err) => {
                connect_err = (!is_no_listener_error(&err)).then_some(err);
            }
            Err(err) => return Err(err),
        }
    }
}

async fn connect_embedded(
    rt: &TokioHandle,
    server: DaemonServer,
) -> Result<ConnectedDaemon, DaemonError> {
    tracing::info!(
        endpoint = %server.endpoint(),
        "running in-process embedded termothd server"
    );
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let server_task = rt.spawn(async move {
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
            Ok(client) => {
                return Ok(ConnectedDaemon {
                    client,
                    embedded: Some((shutdown_tx, server_task)),
                });
            }
            Err(err) if is_embedded_retryable_error(&err) => {
                last_err = Some(err);
            }
            Err(err) => {
                await_embedded_shutdown(Some(shutdown_tx), Some(server_task)).await;
                return Err(err);
            }
        }
    }
    await_embedded_shutdown(Some(shutdown_tx), Some(server_task)).await;
    Err(last_err.unwrap_or(DaemonError::Disconnected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_is_offered_only_for_an_older_or_unknown_daemon() {
        let offered = |reported| DaemonBuild::compare(reported, "0.2.0").offers_restart();
        assert!(offered(None));
        assert!(offered(Some("0.1.9")));
        assert!(offered(Some("0.2.0-rc.1")));
        assert!(!offered(Some("0.2.0")));
        assert!(!offered(Some("0.10.0")));
    }

    #[test]
    fn pane_ids_are_trusted_only_for_the_same_daemon_instance() {
        let id = |instance_id| DaemonStamp {
            instance_id,
            ..DaemonStamp::default()
        };
        assert!(same_daemon(id(Some(1)), id(Some(1)), false));
        assert!(!same_daemon(id(Some(1)), id(Some(2)), false));
        // A layout saved before instance ids, against a daemon that has one.
        assert!(!same_daemon(id(None), id(Some(2)), false));
        // Two daemons without ids: the same one only by a known, equal process id.
        let old = |pid| DaemonStamp {
            pid: Some(pid),
            ..DaemonStamp::default()
        };
        assert!(same_daemon(old(10), old(10), false));
        assert!(!same_daemon(old(10), old(10), true));
        assert!(!same_daemon(old(10), old(11), false));
        assert!(!same_daemon(id(None), old(11), false));
        assert!(!same_daemon(id(None), id(None), false));
        // Which is not proof that a daemon asked to stop has left.
        assert!(!is_other_daemon(id(None), id(None)));

        // A file in the old format is trusted against a daemon without an instance id only.
        let file = DaemonStamp {
            old_format: true,
            ..DaemonStamp::default()
        };
        assert!(same_daemon(file, old(11), false));
        assert!(same_daemon(file, id(None), false));
        assert!(!same_daemon(file, id(Some(2)), false));
        assert!(!same_daemon(file, old(11), true));
        // A recorded id never falls back to that trust.
        assert!(!same_daemon(id(Some(1)), old(11), false));
        assert!(!same_daemon(old(10), id(None), false));
    }

    #[test]
    fn reused_pane_id_is_unreachable_until_the_connection_is_accepted() -> io::Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread().build()?;
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (input_tx, mut input_rx) = mpsc::channel(4);
        let bridge = DaemonBridge {
            rt: rt.handle().clone(),
            event_tx,
            state: Arc::new(StdMutex::new(ConnectionState {
                generation: 1,
                input_tx: Some(input_tx),
                ..ConnectionState::default()
            })),
            control_plane_refresh: Arc::new(ControlPlaneRefreshState::default()),
            redactor: None,
            reading_agent_reports: Arc::default(),
            settings: Arc::default(),
            seat: 0,
        };
        let type_into_pane_1 = || bridge.send_input_async(PaneId(1), b"x".to_vec());

        assert!(bridge.accept_connection(1));
        assert!(type_into_pane_1());
        // A new daemon is installed and has its own pane 1; the UI still holds the old one.
        bridge
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation = 2;
        assert!(!type_into_pane_1());
        assert!(!bridge.accept_connection(1));
        assert!(!type_into_pane_1());
        assert!(bridge.accept_connection(2));
        assert!(type_into_pane_1());
        assert_eq!(std::iter::from_fn(|| input_rx.try_recv().ok()).count(), 2);
        Ok(())
    }

    /// A person who quits and reopens at once gets a new daemon, not a window without terminals.
    #[cfg(unix)]
    #[test]
    fn a_start_while_the_old_daemon_ends_gets_a_new_one() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = std::env::temp_dir().join(format!("tm-end-{}", std::process::id()));
        use termoth_daemon::{DaemonConfig, IpcEndpoint, StoreConfig};
        let endpoint = IpcEndpoint::from_path(dir.join("r").join("d.sock"));
        let mut config =
            DaemonConfig::new(endpoint.clone(), StoreConfig::Path(dir.join("db/s.db")));
        config.pty_grace_period_ms = 500;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            use termoth_daemon::DaemonServer;
            use termoth_protocol::{AppPresence, SpawnPaneRequest, TerminalSize};
            let old = DaemonServer::bind(config.clone()).await?;
            let (_old_tx, old_rx) = oneshot::channel::<()>();
            let old_task = tokio::spawn(old.serve_until(old_rx));

            let app = DaemonClient::connect(&endpoint).await?;
            app.app_presence(AppPresence::Join).await?;
            // It ignores the polite signals, so the old daemon takes the whole grace to end.
            app.spawn_pane(
                SpawnPaneRequest {
                    shell: Some("/bin/sh".to_owned()),
                    args: vec!["-c".to_owned(), "trap '' HUP TERM; sleep 30".to_owned()],
                    cwd: None,
                    env: Vec::new(),
                    size: TerminalSize {
                        rows: 24,
                        cols: 80,
                        pixel_width: 0,
                        pixel_height: 0,
                    },
                },
                None,
            )
            .await?;
            app.app_presence(AppPresence::ShutdownIfLast).await?;

            let started = StdMutex::new(None);
            let new = &started;
            let session = start_session_with(|| {
                let (endpoint, config) = (endpoint.clone(), config.clone());
                async move {
                    if let Ok(client) = DaemonClient::connect(&endpoint).await {
                        return Ok(ConnectedDaemon {
                            client,
                            embedded: None,
                        });
                    }
                    let server = DaemonServer::bind(config).await?;
                    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
                    let task = tokio::spawn(server.serve_until(shutdown_rx));
                    *new.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some((shutdown_tx, task));
                    Ok(ConnectedDaemon {
                        client: DaemonClient::connect(&endpoint).await?,
                        embedded: None,
                    })
                }
            })
            .await
            .map_err(|failure| failure.message)?;

            assert!(old_task.is_finished());
            assert!(session.existing_panes.is_empty());
            drop(session);
            let running = started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some((shutdown_tx, task)) = running {
                drop(shutdown_tx);
                task.await??;
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        })?;
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn connect_error_classification_fails_closed_on_security_and_permission_errors() {
        let not_found = DaemonError::Io(io::Error::new(io::ErrorKind::NotFound, "missing"));
        let refused = DaemonError::Io(io::Error::new(io::ErrorKind::ConnectionRefused, "refused"));
        let denied = DaemonError::Io(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        let unsafe_path = DaemonError::UnsafeSocketPath {
            path: PathBuf::from("/tmp/termothd.sock"),
            reason: "symlink",
        };
        let insecure_sock = DaemonError::InsecurePermissions {
            path: PathBuf::from("/tmp/termothd.sock"),
            mode: 0o644,
            expected: 0o600,
        };
        let insecure_dir = DaemonError::InsecurePermissions {
            path: PathBuf::from("/tmp/termoth"),
            mode: 0o755,
            expected: 0o700,
        };

        assert!(is_no_listener_error(&not_found));
        assert!(is_no_listener_error(&refused));
        assert!(!is_no_listener_error(&denied));
        assert!(!is_no_listener_error(&DaemonError::MissingRuntimeDir));
        assert!(!is_no_listener_error(&unsafe_path));
        assert!(!is_no_listener_error(&insecure_sock));
        assert!(!is_no_listener_error(&insecure_dir));

        assert!(!is_post_spawn_retryable_error(&denied));
        assert!(!is_post_spawn_retryable_error(
            &DaemonError::MissingRuntimeDir
        ));
        assert!(!is_post_spawn_retryable_error(&unsafe_path));
        assert!(!is_post_spawn_retryable_error(&insecure_dir));
        #[cfg(target_os = "macos")]
        assert!(is_post_spawn_retryable_error(&insecure_sock));
        #[cfg(not(target_os = "macos"))]
        assert!(!is_post_spawn_retryable_error(&insecure_sock));
    }

    #[test]
    fn pending_frame_acks_coalesce_monotonically_without_dropping() {
        let acks = PendingFrameAcks::default();
        acks.record(PaneId(1), 5);
        acks.record(PaneId(1), 3);
        acks.record(PaneId(1), 9);
        acks.record(PaneId(2), 1);

        assert_eq!(acks.take_all(), vec![(PaneId(1), 9), (PaneId(2), 1)]);
        assert!(acks.take_all().is_empty());
    }

    #[test]
    fn pending_resizes_immediate_first_trailing_debounce_and_cancel() {
        let resizes = PendingResizes::default();
        let t0 = tokio::time::Instant::from_std(std::time::Instant::now());
        let initial = TerminalSize {
            cols: 112,
            rows: 34,
            pixel_width: 941,
            pixel_height: 680,
        };
        let mid = TerminalSize {
            cols: 145,
            rows: 42,
            pixel_width: 1218,
            pixel_height: 840,
        };
        let settled = TerminalSize {
            cols: 181,
            rows: 52,
            pixel_width: 1520,
            pixel_height: 1040,
        };

        // First reported size flushes immediately (0 ms delay).
        resizes.record_at(PaneId(1), initial, true, t0);
        let (ready, next) = resizes.take_ready_at(t0);
        assert_eq!(ready, vec![(PaneId(1), initial)]);
        assert_eq!(next, None);

        // Subsequent animation frames coalesce behind a trailing-edge debounce window
        // so only the single final settled size is ever emitted.
        let t1 = t0 + Duration::from_millis(10);
        resizes.record_at(PaneId(1), mid, false, t1);
        let (ready, next) = resizes.take_ready_at(t1);
        assert!(ready.is_empty());
        assert_eq!(next, Some(t1 + RESIZE_DEBOUNCE));

        let t2 = t0 + Duration::from_millis(50);
        resizes.record_at(PaneId(1), settled, false, t2);
        let (ready, next) = resizes.take_ready_at(t1 + RESIZE_DEBOUNCE);
        assert!(ready.is_empty());
        assert_eq!(next, Some(t2 + RESIZE_DEBOUNCE));

        // Closed panes cancel cleanly before their debounce deadline fires, while
        // multiple ready panes flush in deterministic PaneId order.
        resizes.record_at(PaneId(3), initial, false, t2);
        resizes.record_at(PaneId(2), mid, false, t2);
        resizes.cancel_pane(PaneId(2));

        let (ready, next) = resizes.take_ready_at(t2 + RESIZE_DEBOUNCE);
        assert_eq!(ready, vec![(PaneId(1), settled), (PaneId(3), initial)]);
        assert_eq!(next, None);

        // An un-flushed immediate resize preserves its immediate deadline when a debounced
        // animated resize arrives right behind it instead of being postponed by RESIZE_DEBOUNCE.
        let t3 = t2 + RESIZE_DEBOUNCE + Duration::from_millis(10);
        resizes.record_at(PaneId(4), initial, true, t3);
        let t4 = t3 + Duration::from_millis(5);
        resizes.record_at(PaneId(4), settled, false, t4);
        let (ready, next) = resizes.take_ready_at(t4);
        assert_eq!(ready, vec![(PaneId(4), settled)]);
        assert_eq!(next, None);

        // Fullscreen transition hold delays debounced animation frames until settled while
        // preserving 0 ms immediate resizes for newly spawned panes.
        let t5 = t4 + Duration::from_millis(20);
        resizes.extend_settle_at(FULLSCREEN_RESIZE_SETTLE, t5);
        resizes.record_at(PaneId(1), mid, false, t5 + Duration::from_millis(120));
        resizes.record_at(PaneId(5), initial, true, t5 + Duration::from_millis(120));
        let (ready, next) = resizes.take_ready_at(t5 + Duration::from_millis(250));
        assert_eq!(ready, vec![(PaneId(5), initial)]);
        assert_eq!(next, Some(t5 + FULLSCREEN_RESIZE_SETTLE));
        let (ready, next) = resizes.take_ready_at(t5 + FULLSCREEN_RESIZE_SETTLE);
        assert_eq!(ready, vec![(PaneId(1), mid)]);
        assert_eq!(next, None);
    }

    #[test]
    fn pending_resizes_sidebar_toggle_hold_coalesces_animation_frames_into_single_settle_resize() {
        let resizes = PendingResizes::default();
        let t0 = tokio::time::Instant::from_std(std::time::Instant::now());
        let frame_1 = TerminalSize {
            cols: 120,
            rows: 38,
            pixel_width: 1008,
            pixel_height: 760,
        };
        let frame_2 = TerminalSize {
            cols: 134,
            rows: 38,
            pixel_width: 1126,
            pixel_height: 760,
        };
        let final_settled = TerminalSize {
            cols: 148,
            rows: 38,
            pixel_width: 1243,
            pixel_height: 760,
        };
        let fresh_pane = TerminalSize {
            cols: 80,
            rows: 24,
            pixel_width: 672,
            pixel_height: 480,
        };

        // Hold resizes across the critically damped spring sidebar toggle (~270ms full settle,
        // 300ms resize hold) so intermediate animation frames coalesce into ONE single SIGWINCH.
        resizes.extend_settle_at(SIDEBAR_TOGGLE_RESIZE_SETTLE, t0);

        // Intermediate animation frames arrive during the glide and must NOT emit early across 0..270ms.
        resizes.record_at(PaneId(1), frame_1, false, t0 + Duration::from_millis(32));
        resizes.record_at(PaneId(1), frame_2, false, t0 + Duration::from_millis(110));
        resizes.record_at(
            PaneId(1),
            final_settled,
            false,
            t0 + Duration::from_millis(210),
        );
        // Immediate initial-spawn resize for another pane still flushes without waiting for hold.
        resizes.record_at(PaneId(2), fresh_pane, true, t0 + Duration::from_millis(210));

        let (ready, next) = resizes.take_ready_at(t0 + Duration::from_millis(240));
        assert_eq!(ready, vec![(PaneId(2), fresh_pane)]);
        assert_eq!(next, Some(t0 + SIDEBAR_TOGGLE_RESIZE_SETTLE));

        let (ready, next) = resizes.take_ready_at(t0 + Duration::from_millis(270));
        assert!(ready.is_empty());
        assert_eq!(next, Some(t0 + SIDEBAR_TOGGLE_RESIZE_SETTLE));

        // Exactly ONE settled resize flushes when the 300ms sidebar resize hold elapses.
        let (ready, next) = resizes.take_ready_at(t0 + SIDEBAR_TOGGLE_RESIZE_SETTLE);
        assert_eq!(ready, vec![(PaneId(1), final_settled)]);
        assert_eq!(next, None);

        // Even a late tail frame arriving near the ~270ms settle boundary stays coalesced inside
        // the 300ms hold so no second mid-tail SIGWINCH fires.
        let t1 = t0 + SIDEBAR_TOGGLE_RESIZE_SETTLE + Duration::from_millis(10);
        resizes.extend_settle_at(SIDEBAR_TOGGLE_RESIZE_SETTLE, t1);
        resizes.record_at(PaneId(1), frame_1, false, t1 + Duration::from_millis(40));
        resizes.record_at(PaneId(1), frame_2, false, t1 + Duration::from_millis(140));
        let (ready, next) = resizes.take_ready_at(t1 + Duration::from_millis(240));
        assert!(ready.is_empty());
        assert_eq!(next, Some(t1 + SIDEBAR_TOGGLE_RESIZE_SETTLE));

        let tail_at = t1 + Duration::from_millis(265);
        resizes.record_at(PaneId(1), final_settled, false, tail_at);
        let (ready, next) = resizes.take_ready_at(t1 + Duration::from_millis(270));
        assert!(ready.is_empty());
        assert_eq!(next, Some(tail_at + RESIZE_DEBOUNCE));
        let (ready, next) = resizes.take_ready_at(t1 + SIDEBAR_TOGGLE_RESIZE_SETTLE);
        assert!(ready.is_empty());
        assert_eq!(next, Some(tail_at + RESIZE_DEBOUNCE));
        let (ready, next) = resizes.take_ready_at(tail_at + RESIZE_DEBOUNCE);
        assert_eq!(ready, vec![(PaneId(1), final_settled)]);
        assert_eq!(next, None);

        // Oversized hold requests clamp safely to MAX_RESIZE_HOLD without Instant overflow.
        let t2 = tail_at + RESIZE_DEBOUNCE + Duration::from_millis(10);
        resizes.extend_settle_at(Duration::MAX, t2);
        resizes.record_at(
            PaneId(3),
            final_settled,
            false,
            t2 + Duration::from_millis(10),
        );
        let (ready, next) = resizes.take_ready_at(t2 + MAX_RESIZE_HOLD - Duration::from_millis(1));
        assert!(ready.is_empty());
        assert_eq!(next, Some(t2 + MAX_RESIZE_HOLD));
        let (ready, next) = resizes.take_ready_at(t2 + MAX_RESIZE_HOLD);
        assert_eq!(ready, vec![(PaneId(3), final_settled)]);
        assert_eq!(next, None);
    }

    #[test]
    fn sanitize_bounded_reason_redacts_before_truncation_and_fails_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let redactor = Redactor::new()?;
        let synthetic_key = ["AKIA", "0123456789ABCDEF"].concat();
        let prefix = format!("{} ", "a".repeat(MAX_CONTROL_PLANE_REASON_BYTES - 11));
        let raw = format!("{prefix}{synthetic_key}");

        let sanitized = sanitize_bounded_reason(Some(&redactor), &raw);
        let key_prefix = synthetic_key.get(..10).ok_or("missing synthetic prefix")?;
        assert!(sanitized.len() <= MAX_CONTROL_PLANE_REASON_BYTES);
        assert!(!sanitized.contains(&synthetic_key));
        assert!(!sanitized.contains(key_prefix));
        assert!(sanitized.contains("[REDACTED:"));

        let fail_closed = sanitize_bounded_reason(None, &raw);
        assert_eq!(fail_closed, REDACTOR_UNAVAILABLE_REASON);
        assert!(!fail_closed.contains(&synthetic_key));

        let remote_err = DaemonError::Remote {
            code: "internal".to_owned(),
            message: format!("failed with {synthetic_key}"),
        };
        assert_eq!(safe_daemon_error_kind(&remote_err), "remote");
        let timeout_err = DaemonError::Io(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        assert_eq!(safe_daemon_error_kind(&timeout_err), "timeout");

        Ok(())
    }

    #[test]
    fn debug_redacts_error_connection_status_allowlists_remote_code_and_preserves_refresh_masks() {
        use termoth_protocol::PaneStatus;

        let canary_err = "canary-rpc-error-body-8e2f";
        let canary_conn = "canary-conn-fail-path-4a1c";
        let canary_title = "canary-pane-title-9b3d";
        let canary_cwd = "canary-pane-cwd-6d5a";

        let err_debug = format!(
            "{:?}",
            DaemonUiEvent::Error {
                context: "spawn_pane",
                message: canary_err.to_owned(),
                reason: None,
                asker: None,
            }
        );
        let conn_debug = format!(
            "{:?}",
            DaemonUiEvent::ConnectionFailed {
                connection_generation: 2,
                message: canary_conn.to_owned(),
                retry: false,
            }
        );
        let status_debug = format!(
            "{:?}",
            DaemonUiEvent::PaneStatusUpdate {
                connection_generation: 1,
                update: PaneStatusUpdate {
                    pane_id: PaneId(3),
                    status: PaneStatus::Working,
                    title: Some(canary_title.to_owned()),
                    cwd: Some(canary_cwd.to_owned()),
                    last_exit_code: None,
                }
            }
        );

        assert!(!err_debug.contains(canary_err));
        assert!(err_debug.contains("message_len:"));
        assert!(!conn_debug.contains(canary_conn));
        assert!(conn_debug.contains("connection_generation: 2"));
        assert!(conn_debug.contains("message_len:"));
        assert!(!status_debug.contains(canary_title));
        assert!(!status_debug.contains(canary_cwd));
        assert!(status_debug.contains("has_title: true"));
        assert!(status_debug.contains("has_cwd: true"));

        // Allowlist passes through known daemon codes and maps unknown/secret-like strings to "unknown".
        for allowed in [
            "approval_not_applied",
            "approval_not_found",
            "approval_already_resolved",
            "approval_digest_mismatch",
            "approval_expired",
            "approval_cas_conflict",
            "digest_mismatch",
            "store_error",
            "invalid_request",
            "capacity_exceeded",
            "rate_limited",
            "timeout",
            "internal",
            "unauthorized",
            "unsupported",
            "pane_not_found",
            "pane_closed",
        ] {
            assert_eq!(safe_remote_error_code(allowed), allowed);
        }
        let synthetic_key = ["AKIA", "0123456789ABCDEF"].concat();
        assert_eq!(safe_remote_error_code(&synthetic_key), "unknown");
        assert_eq!(safe_remote_error_code("custom_unexpected_code"), "unknown");

        // Initial hydration merges pending explicit requests instead of wiping them, and idle
        // periodic read avoids concurrent double mthop refreshes.
        let refresh = ControlPlaneRefreshState::default();
        refresh.request_hook_events(Some(50), false);
        refresh.request_initial_hydration();
        let hydrated = refresh.take_pending();
        assert!(hydrated.mask.asks);
        assert!(hydrated.mask.peers);
        assert!(hydrated.mask.timeline);
        assert!(hydrated.mask.hooks);

        assert_eq!(
            PeriodicRead::mask(false),
            ControlPlaneRefreshMask::ASKS_ONLY
        );
    }

    #[test]
    fn other_requests_do_not_put_off_the_periodic_read() {
        let start = tokio::time::Instant::now();
        let mut periodic = PeriodicRead { read_at: start };
        let refresh = ControlPlaneRefreshState::default();
        let mut read_after = Vec::new();
        for seconds in (5..=45).step_by(5) {
            let now = start + Duration::from_secs(seconds);
            refresh.request_for_hook_notice();
            let mut req = refresh.take_pending();
            periodic.add_if_due(&mut req, now);
            if req.mask.asks {
                read_after.push(seconds);
            }
            periodic.refreshed(&req, now);
        }
        assert_eq!(read_after, [15, 30, 45]);
    }
}
