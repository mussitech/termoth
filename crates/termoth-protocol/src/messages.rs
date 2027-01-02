use core::fmt;

use serde::{Deserialize, Serialize};

use crate::{
    ApprovalDecisionRecord, ApprovalLevel, ApprovalPolicyRequest, DaemonSettings, ExactCommand,
    FindOutcome, FindStep, HookHistory, HookHistoryQuery, Lane,
};

/// Maximum byte length for short protocol identifier/tag strings (agent kinds, hook events, IDs, peer names).
///
/// Enforced by `termothd`, adapters, and hook clients; wire framing independently enforces
/// [`crate::MAX_FRAME_BYTES`] before payload allocation.
pub const MAX_PROTOCOL_TAG_BYTES: usize = 128;

/// Maximum byte length for redacted human-readable text fields (summaries, commands, reasons, titles, details).
///
/// Enforced by `termothd`, adapters, and hook clients; wire framing independently enforces
/// [`crate::MAX_FRAME_BYTES`] before payload allocation.
pub const MAX_PROTOCOL_TEXT_BYTES: usize = 8 * 1024;

/// Exact byte length of a lowercase hex-encoded SHA-256 digest (64 ASCII hex characters).
pub const SHA256_HEX_LEN: usize = 64;

/// Hard upper bound on [`SubmitApprovalRequest::timeout_ms`] (30 minutes).
///
/// Enforced by `termothd`, adapters, and hook clients; wire framing independently enforces
/// [`crate::MAX_FRAME_BYTES`] before payload allocation.
pub const MAX_APPROVAL_TIMEOUT_MS: u64 = 30 * 60 * 1000;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::DaemonInfo`].
///
/// An older daemon cannot decode that variant and drops the connection, so clients must check the
/// minor version from [`ClientMessage::Ping`] before sending it.
pub const DAEMON_INFO_MIN_MINOR: u16 = 4;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ListPacks`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const LIST_PACKS_MIN_MINOR: u16 = 5;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::MthopBusState`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const MTHOP_BUS_STATE_MIN_MINOR: u16 = 7;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ListMthopPeerLocations`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const MTHOP_PEER_LOCATIONS_MIN_MINOR: u16 = 9;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ForgetMthopSessions`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const MTHOP_FORGET_MIN_MINOR: u16 = 10;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ListMthopResumable`] and [`ClientMessage::ResumeMthopSession`]. Same rule as
/// [`DAEMON_INFO_MIN_MINOR`].
pub const MTHOP_RESUME_MIN_MINOR: u16 = 11;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ReadMthopQuota`] and [`ClientMessage::ResumeMthopSessionOn`]. Same rule as
/// [`DAEMON_INFO_MIN_MINOR`].
pub const MTHOP_QUOTA_MIN_MINOR: u16 = 12;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ReadMthopDismissSupport`] and [`ClientMessage::DismissMthopQuestions`]. Same
/// rule as [`DAEMON_INFO_MIN_MINOR`].
pub const MTHOP_DISMISS_MIN_MINOR: u16 = 13;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ScrollPane`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const SCROLL_MIN_MINOR: u16 = 14;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ClearPane`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const CLEAR_PANE_MIN_MINOR: u16 = 24;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::AcceptClipboardWrites`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const CLIPBOARD_WRITE_MIN_MINOR: u16 = 24;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ReadPaneText`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const PANE_TEXT_MIN_MINOR: u16 = 24;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ReadForegroundProgram`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const FOREGROUND_PROGRAM_MIN_MINOR: u16 = 24;

/// Most text one [`DaemonMessage::PaneText`] holds; older history is left out.
pub const MAX_PANE_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// Largest text a program may put on the clipboard.
pub const MAX_CLIPBOARD_WRITE_BYTES: usize = 256 * 1024;

/// Where to move a pane's viewport. The daemon clamps every value to the retained history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollTo {
    /// By this many rows; negative is up, into the history.
    Rows(i32),
    /// To the oldest retained row.
    Top,
    /// To the newest row, following the output again.
    Bottom,
    /// So the first visible row is this one, counted from the oldest retained row.
    Row(u32),
}

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that takes
/// [`ClientMessage::MouseInput`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const MOUSE_MIN_MINOR: u16 = 15;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::SpawnPaneTagged`] and [`ClientMessage::ListPaneTags`]. Same rule as
/// [`DAEMON_INFO_MIN_MINOR`].
pub const PANE_TAGS_MIN_MINOR: u16 = 16;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ReadAgentReports`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const AGENT_REPORTS_MIN_MINOR: u16 = 17;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ListMthopSessionAccounts`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const MTHOP_SESSION_ACCOUNTS_MIN_MINOR: u16 = 18;

/// First [`DaemonMessage::Pong`] `proto_minor` of a daemon that answers
/// [`ClientMessage::ReadAgentStates`]. Same rule as [`DAEMON_INFO_MIN_MINOR`].
pub const PANE_WAITS_MIN_MINOR: u16 = 21;

/// Minimum daemon protocol minor version that understands [`ClientMessage::AppPresence`]. Same
/// rule as [`DAEMON_INFO_MIN_MINOR`].
pub const APP_PRESENCE_MIN_MINOR: u16 = 22;

/// What an app tells the daemon about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppPresence {
    /// This connection is an app, which shows the terminals.
    Join,
    /// Only asks how many other apps there are.
    Look,
    /// Shut down if no other app is connected. Decided by the daemon in one step.
    ShutdownIfLast,
}

/// What the program in a terminal last said about its own turn, over OSC 7501. The moments are
/// the daemon's wall clock in Unix milliseconds, which counts the time the machine sleeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentActivity {
    /// A turn is running, and began then.
    Working { since_ms: u64 },
    /// The turn waits for the person or failed, since then: the same for as long as it does. A
    /// daemon before [`PANE_WAITS_MIN_MINOR`] may give when it was last said.
    Waiting { at_ms: u64 },
    /// The turn ended, as last said then.
    Idle { at_ms: u64 },
}

/// [`AgentActivity`] of one pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReport {
    pub pane_id: PaneId,
    pub activity: AgentActivity,
}

/// A pane that waits for the person, for its program or for a task inside it, and since when by
/// the daemon's wall clock in Unix milliseconds: the same for as long as it waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneWait {
    pub pane_id: PaneId,
    pub since_ms: u64,
}

/// A place on a pane's grid, in whole numbers so that none of it can be malformed. The daemon
/// clamps the cell to the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MousePosition {
    pub col: u16,
    pub row: u16,
    /// How far into the cell, in 256ths of its width.
    pub x: u8,
    /// The same of its height.
    pub y: u8,
}

/// A button with a press and a release. The wheel is [`MouseInput::Wheel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

/// What the person did with the mouse over a pane. It names no bytes: the daemon decides from the
/// pane's own state whether the program gets it, and in which format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseInput {
    Press {
        button: MouseButton,
        at: MousePosition,
        mods: KeyModifiers,
    },
    Release {
        button: MouseButton,
        at: MousePosition,
        mods: KeyModifiers,
    },
    /// The pointer moved, with or without a button held. Only the latest one counts.
    Move {
        at: MousePosition,
        mods: KeyModifiers,
    },
    /// Whole steps of the wheel, positive up.
    Wheel {
        rows: i32,
        at: MousePosition,
        mods: KeyModifiers,
    },
}

/// Whether the daemon can have `mthop` close questions.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopDismissSupport {
    Available,
    NotInstalled,
    /// `mthop` is older than 0.2.1.
    TooOld,
    /// A short fixed reason.
    Failed(String),
}

impl fmt::Debug for MthopDismissSupport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Available => f.write_str("Available"),
            Self::NotInstalled => f.write_str("NotInstalled"),
            Self::TooOld => f.write_str("TooOld"),
            Self::Failed(reason) => f
                .debug_struct("Failed")
                .field("reason_len", &reason.len())
                .finish(),
        }
    }
}

/// One open question to close, as the person saw it: these three fields of its
/// [`PendingAskSummary`], unchanged.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopDismissRequest {
    pub ask_id: String,
    /// Who asked whom.
    pub title: String,
    pub created_at_ms: u64,
}

impl fmt::Debug for MthopDismissRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopDismissRequest")
            .field("ask_id_len", &self.ask_id.len())
            .field("title_len", &self.title.len())
            .field("created_at_ms", &self.created_at_ms)
            .finish()
    }
}

/// Why the daemon would not close a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopDismissRefusal {
    /// The bus lists no question with this id.
    Gone,
    Answered,
    /// No reply was expected any more.
    AlreadyClosed,
    /// Who asked whom, or when, is not what was shown, as after a rename.
    Changed,
}

/// What happened to one question of [`ClientMessage::DismissMthopQuestions`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopDismissOutcome {
    /// It was open, `mthop` was run, and the bus no longer expects a reply.
    Closed,
    Refused(MthopDismissRefusal),
    /// A short fixed reason.
    Failed(String),
}

impl fmt::Debug for MthopDismissOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("Closed"),
            Self::Refused(why) => f.debug_tuple("Refused").field(why).finish(),
            Self::Failed(reason) => f
                .debug_struct("Failed")
                .field("reason_len", &reason.len())
                .finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopDismissResult {
    pub ask_id: String,
    pub outcome: MthopDismissOutcome,
}

impl fmt::Debug for MthopDismissResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopDismissResult")
            .field("ask_id_len", &self.ask_id.len())
            .field("outcome", &self.outcome)
            .finish()
    }
}

/// What happened to [`ClientMessage::DismissMthopQuestions`] as a whole.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopDismissReply {
    /// One result per question, in the order asked.
    Done(Vec<MthopDismissResult>),
    NotInstalled,
    /// `mthop` is older than 0.2.1.
    TooOld,
    /// Another dismissal is running.
    Busy,
    /// Nothing was sent to `mthop`. A short fixed reason.
    Failed(String),
}

impl fmt::Debug for MthopDismissReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Done(results) => f
                .debug_struct("Done")
                .field("results_len", &results.len())
                .finish(),
            Self::NotInstalled => f.write_str("NotInstalled"),
            Self::TooOld => f.write_str("TooOld"),
            Self::Busy => f.write_str("Busy"),
            Self::Failed(reason) => f
                .debug_struct("Failed")
                .field("reason_len", &reason.len())
                .finish(),
        }
    }
}

/// Which of a plan's limits an entry is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopQuotaWindow {
    FiveHours,
    Week,
    /// A limit this version has no name for.
    Other,
}

/// One limit of one account, or an account or group with none known.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopQuotaEntry {
    pub account: String,
    /// The account can be given to [`ClientMessage::ResumeMthopSessionOn`].
    pub selectable: bool,
    /// `claude` or `agy`, empty when unknown. On an account of another tool than the session's,
    /// `mthop` asks in the pane first and then starts a new conversation from a brief of this one.
    pub tool: String,
    /// Empty when the tool has only one group of limits.
    pub group: String,
    /// `None` when no limit is known.
    pub window: Option<MthopQuotaWindow>,
    /// 0 to 100; `None` is unknown, never empty or full.
    pub percent_left: Option<u8>,
    /// When it is full again, in epoch milliseconds.
    pub resets_at_ms: Option<u64>,
    /// The same in the tool's words, possibly empty.
    pub resets: String,
    /// Why nothing is known, in `mthop`'s words.
    pub error: Option<String>,
}

/// Neither the account nor what is left of it.
impl fmt::Debug for MthopQuotaEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopQuotaEntry").finish_non_exhaustive()
    }
}

/// What is left of each account's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopQuota {
    Read {
        /// When `mthop` answered, in epoch milliseconds.
        read_at_ms: u64,
        entries: Vec<MthopQuotaEntry>,
    },
    /// `mthop` is not in the user's `PATH`.
    NotInstalled,
    /// This `mthop` has no `usage --json`.
    TooOld,
    /// A short reason of the daemon's own.
    Failed(String),
}

/// One closed session to resume, as the person saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopResumeRequest {
    /// [`MthopPeerLocated::key`].
    pub key: u64,
    /// `last_used_at_ms` of the summary shown. A session used since, also a new one under the same
    /// name, is not resumed.
    pub last_used_at_ms: u64,
}

/// Why a session is not resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopResumeRefusal {
    StillOpen,
    /// Its name is not one that can be given to `mthop`.
    InvalidName,
    /// No listed session has this key.
    Gone,
    /// It was used since it was shown.
    Changed,
    /// `mthop` kept no conversation to go back to.
    NoConversation,
    /// `mthop` opens a conversation only in its own folder.
    FolderMissing,
    /// A pane is being opened for it (`None`), or one was and is still there.
    AlreadyResuming(Option<PaneId>),
    /// `mthop` did not report this account to this daemon; read the quota again.
    UnknownAccount,
}

/// Whether one closed session can be resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopResumable {
    /// [`MthopPeerLocated::key`].
    pub key: u64,
    /// `None` when it can, as far as the bus tells.
    pub blocked: Option<MthopResumeRefusal>,
}

/// The account `mthop` last started or resumed one closed session on.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopSessionAccount {
    /// [`MthopPeerLocated::key`].
    pub key: u64,
    /// As `mthop` names it, and only one that can be given back to it.
    pub account: String,
}

/// Not the account's name, which stays out of logs.
impl fmt::Debug for MthopSessionAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopSessionAccount")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

/// What happened to [`ClientMessage::ResumeMthopSession`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopResumeOutcome {
    /// A new pane runs `mthop resume`. What `mthop` then does shows in the pane.
    Started(PaneId),
    Refused(MthopResumeRefusal),
    /// A short reason with no text from the bus.
    Failed(String),
}

impl fmt::Debug for MthopResumeOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started(pane_id) => f.debug_tuple("Started").field(pane_id).finish(),
            Self::Refused(why) => f.debug_tuple("Refused").field(why).finish(),
            Self::Failed(reason) => f
                .debug_struct("Failed")
                .field("reason_len", &reason.len())
                .finish(),
        }
    }
}

/// One session to forget, as the person saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopForgetRequest {
    /// [`MthopPeerLocated::key`].
    pub key: u64,
    /// `last_used_at_ms` of the summary shown. A session that the daemon's last read, made before
    /// it runs `mthop`, finds used since, also a new one under the same name, is not forgotten. One
    /// used after that read can still be.
    pub last_used_at_ms: u64,
    /// `pending_messages` of the summary shown. A session that the same read finds with more is not
    /// forgotten. A message that arrives after that read can be dropped with the session.
    pub pending_messages: u32,
}

/// Why the daemon would not forget a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopForgetRefusal {
    /// Its process still runs.
    StillOpen,
    /// Its name is not one that can be given to `mthop`.
    InvalidName,
    /// No listed session has this key, or its name left the bus while a command for it failed, as
    /// with a rename. Keys also change when the daemon restarts.
    Gone,
    /// It was used, or got more messages, since it was shown.
    Changed,
}

/// What happened to one session of [`ClientMessage::ForgetMthopSessions`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopForgetOutcome {
    /// `mthop` succeeded and the bus no longer has it.
    Forgotten,
    Refused(MthopForgetRefusal),
    /// A short redacted reason.
    Failed(String),
}

impl fmt::Debug for MthopForgetOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forgotten => f.write_str("Forgotten"),
            Self::Refused(why) => f.debug_tuple("Refused").field(why).finish(),
            Self::Failed(reason) => f
                .debug_struct("Failed")
                .field("reason_len", &reason.len())
                .finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopForgetResult {
    pub key: u64,
    pub outcome: MthopForgetOutcome,
}

/// Where an `mthop` session appears to run. The session's process id and last use are what the
/// `mthop` bus declares; the daemon verifies only that process's ancestry. Good enough to focus a
/// pane, never proof of who the session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopPeerLocation {
    InPane(PaneId),
    /// Running, but not found under one of this daemon's panes, or in doubt.
    Outside,
    Closed,
}

/// One peer with its location, read from one snapshot so equal names cannot be mixed up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopPeerLocated {
    /// Opaque hash of the session's name: the same while the name and the daemon are. A rename
    /// changes it, and a later session under an old name gets that name's key.
    pub key: u64,
    pub peer: MthopPeerSummary,
    pub location: MthopPeerLocation,
}

/// Whether the read-only `mthop` bus could be read, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MthopBusState {
    Ready,
    NotFound,
    UnsupportedVersion { found: i32, expected: i32 },
    Unreadable,
}

/// Maximum number of [`PendingAskSummary`] entries returned in a single [`DaemonMessage::PendingAsksList`].
///
/// Enforced by `termothd`, adapters, and hook clients; wire framing independently enforces
/// [`crate::MAX_FRAME_BYTES`] before payload allocation.
pub const MAX_PENDING_ASKS: usize = 256;

/// Maximum number of questions in one [`ClientMessage::DismissMthopQuestions`]: all a list holds.
pub const MAX_MTHOP_DISMISS: usize = MAX_PENDING_ASKS;

/// Maximum number of [`MthopPeerSummary`] entries returned in a single [`DaemonMessage::MthopPeersList`].
///
/// Enforced by `termothd`, adapters, and hook clients; wire framing independently enforces
/// [`crate::MAX_FRAME_BYTES`] before payload allocation.
pub const MAX_MTHOP_PEERS: usize = 256;

/// Maximum number of [`TimelineEventSummary`] entries requested or returned in a single [`DaemonMessage::TimelineList`].
///
/// Enforced by `termothd`, adapters, and hook clients; wire framing independently enforces
/// [`crate::MAX_FRAME_BYTES`] before payload allocation.
pub const MAX_TIMELINE_EVENTS: usize = 1000;

/// Maximum number of [`HookEventSummary`] entries requested or returned in a single [`DaemonMessage::HookEventsList`].
///
/// Enforced by `termothd`, adapters, and hook clients; wire framing independently enforces
/// [`crate::MAX_FRAME_BYTES`] before payload allocation.
pub const MAX_HOOK_EVENTS: usize = 5_000;

const fn encode_hex_nibble(nibble: u8) -> char {
    match nibble & 0x0f {
        n @ 0..=9 => (b'0' + n) as char,
        n => (b'a' + (n - 10)) as char,
    }
}

const fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Formats a 32-byte SHA-256 digest as a 64-character lowercase hexadecimal string.
#[must_use]
pub fn encode_sha256_hex(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(SHA256_HEX_LEN);
    for &byte in digest {
        out.push(encode_hex_nibble(byte >> 4));
        out.push(encode_hex_nibble(byte));
    }
    out
}

/// Strictly parses a 64-character hexadecimal SHA-256 digest into `[u8; 32]` without panicking.
pub fn decode_sha256_hex(hex_str: &str) -> Result<[u8; 32], crate::ProtocolError> {
    let bytes = hex_str.as_bytes();
    if bytes.len() != SHA256_HEX_LEN {
        return Err(crate::ProtocolError::InvalidSha256Hex);
    }
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(crate::ProtocolError::InvalidSha256Hex);
    }
    let mut out = [0u8; 32];
    for (dst, &[hi_byte, lo_byte]) in out.iter_mut().zip(pairs.iter()) {
        let (Some(hi), Some(lo)) = (decode_hex_nibble(hi_byte), decode_hex_nibble(lo_byte)) else {
            return Err(crate::ProtocolError::InvalidSha256Hex);
        };
        *dst = (hi << 4) | lo;
    }
    Ok(out)
}

/// Opaque unique identifier for a daemon-managed terminal pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PaneId(pub u64);

impl fmt::Display for PaneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pane-{}", self.0)
    }
}

/// Opaque unique identifier for an interactive approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ApprovalId(pub u64);

impl fmt::Display for ApprovalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "approval-{}", self.0)
    }
}

/// Terminal grid dimensions in cells and optional logical pixel dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

/// Keyboard modifier bitmap accompanying a structured key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct KeyModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

/// Structured key press/release event forwarded over the control lane.
///
/// The raw `key` payload is redacted in [`fmt::Debug`] output (printing only `key_len`)
/// so structured logs never leak typed keystrokes or passwords.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEvent {
    pub key: String,
    pub modifiers: KeyModifiers,
    pub repeat: bool,
    pub pressed: bool,
}

impl fmt::Debug for KeyEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyEvent")
            .field("key_len", &self.key.len())
            .field("modifiers", &self.modifiers)
            .field("repeat", &self.repeat)
            .field("pressed", &self.pressed)
            .finish()
    }
}

/// Semantic pane attention/lifecycle state aligned with Termoth cursor states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PaneStatus {
    Working,
    NeedsYou,
    Idle,
    Stuck,
    Exited { code: i32 },
}

/// User decision for a pending approval prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApprovalDecision {
    Approve,
    Deny,
}

/// Typed risk severity carried on an interactive approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ApprovalRiskLevel {
    Normal,
    Elevated,
    Critical,
}

struct RedactedEnv<'a>(&'a [(String, String)]);

impl fmt::Debug for RedactedEnv<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        for (key, _value) in self.0 {
            list.entry(&(key.as_str(), "<redacted>"));
        }
        list.finish()
    }
}

/// Parameters for spawning a new daemon-managed PTY pane.
///
/// Environment variable values are redacted in [`fmt::Debug`] output so structured
/// logs never leak secrets passed into child processes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnPaneRequest {
    pub cwd: Option<String>,
    pub shell: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub size: TerminalSize,
}

impl fmt::Debug for SpawnPaneRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpawnPaneRequest")
            .field("cwd", &self.cwd)
            .field("shell", &self.shell)
            .field("args", &self.args)
            .field("env", &RedactedEnv(&self.env))
            .field("size", &self.size)
            .finish()
    }
}

/// Summary of an active pane returned by control listing queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSummary {
    pub pane_id: PaneId,
    pub status: PaneStatus,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub size: TerminalSize,
}

/// Lightweight mapping from a daemon-managed pane to its spawned shell OS process ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanePidInfo {
    pub pane_id: PaneId,
    pub shell_pid: Option<u32>,
}

/// Incremental rendered grid delta emitted by the daemon for an attached pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderDeltaPayload {
    pub pane_id: PaneId,
    pub seq: u64,
    pub dirty_rows: Vec<u16>,
    pub encoded_cells: Vec<u8>,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
}

/// Pane status, title, working directory, or exit code transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneStatusUpdate {
    pub pane_id: PaneId,
    pub status: PaneStatus,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub last_exit_code: Option<i32>,
}

/// Pending high-risk action awaiting explicit user approval.
///
/// The `payload_sha256` digest binds the displayed redacted preview to the exact
/// underlying payload so [`ClientMessage::ResolveApproval`] can enforce compare-and-swap.
/// Free-text and digest fields are redacted in [`fmt::Debug`] output (printing byte lengths
/// only) so structured logs never leak prompt text or digests.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub approval_id: ApprovalId,
    pub pane_id: PaneId,
    pub summary: String,
    pub redacted_command: String,
    pub payload_sha256: [u8; 32],
    pub risk_level: ApprovalRiskLevel,
    pub reason: String,
}

impl fmt::Debug for ApprovalRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalRequest")
            .field("approval_id", &self.approval_id)
            .field("pane_id", &self.pane_id)
            .field("summary_len", &self.summary.len())
            .field("redacted_command_len", &self.redacted_command.len())
            .field("payload_sha256_len", &self.payload_sha256.len())
            .field("risk_level", &self.risk_level)
            .field("reason_len", &self.reason.len())
            .finish()
    }
}

/// External or shell-integration hook event emitted into a pane timeline.
///
/// One with an empty `hook_name` and `detail` only says that the hook history changed; its
/// `pane_id` is zero when no pane is involved.
///
/// Free-text fields (`hook_name`, `detail`) are redacted in [`fmt::Debug`] output (printing
/// byte lengths only) so structured logs never leak hook payloads.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEventNotice {
    pub pane_id: PaneId,
    pub hook_name: String,
    pub detail: String,
    pub timestamp_ms: u64,
}

impl fmt::Debug for HookEventNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookEventNotice")
            .field("pane_id", &self.pane_id)
            .field("hook_name_len", &self.hook_name.len())
            .field("detail_len", &self.detail.len())
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}

/// Redacted summary of a persisted external or shell hook execution event returned by
/// [`DaemonMessage::HookEventsList`].
///
/// Free-text fields (`hook_name`, `agent_kind`, `detail`, `outcome`) are redacted in
/// [`fmt::Debug`] output (printing byte lengths only) so structured logs never leak hook text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookEventSummary {
    pub hook_event_id: u64,
    pub pane_id: Option<PaneId>,
    pub hook_name: String,
    pub agent_kind: String,
    pub detail: String,
    pub outcome: Option<String>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub created_at_ms: u64,
}

impl fmt::Debug for HookEventSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookEventSummary")
            .field("hook_event_id", &self.hook_event_id)
            .field("pane_id", &self.pane_id)
            .field("hook_name_len", &self.hook_name.len())
            .field("agent_kind_len", &self.agent_kind.len())
            .field("detail_len", &self.detail.len())
            .field("outcome_len", &self.outcome.as_ref().map(String::len))
            .field("exit_code", &self.exit_code)
            .field("duration_ms", &self.duration_ms)
            .field("created_at_ms", &self.created_at_ms)
            .finish()
    }
}

/// Terminal resolution state for an interactive approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApprovalOutcome {
    Approved,
    Denied,
    Superseded,
    TimedOut,
}

/// Origin category of an interactive approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApprovalSource {
    Hook,
    Mthop,
    Manual,
}

/// Request submitted by an external hook (e.g. `termoth-hook`) to prompt the user for
/// CAS-verified approval and await resolution.
///
/// Free-text and digest fields are redacted in [`fmt::Debug`] output so structured logs
/// never leak prompt summaries, commands, or reasons.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitApprovalRequest {
    pub pane_id: Option<PaneId>,
    pub agent_kind: String,
    pub hook_event: String,
    pub summary: String,
    pub redacted_command: String,
    pub payload_sha256: [u8; 32],
    pub risk_level: ApprovalRiskLevel,
    pub reason: String,
    pub timeout_ms: u64,
}

impl fmt::Debug for SubmitApprovalRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubmitApprovalRequest")
            .field("pane_id", &self.pane_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_event_len", &self.hook_event.len())
            .field("summary_len", &self.summary.len())
            .field("redacted_command_len", &self.redacted_command.len())
            .field("payload_sha256_len", &self.payload_sha256.len())
            .field("risk_level", &self.risk_level)
            .field("reason_len", &self.reason.len())
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

/// Urgency tier for pending user-attention asks, ordered strictly `P0 < P1 < P2 < P3` so sorting
/// places the highest-urgency items first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PendingAskPriority {
    P0Critical,
    P1Approval,
    P2Reply,
    P3Decision,
}

/// Source subsystem that raised a pending user-attention ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PendingAskSource {
    HookApproval,
    MthopMessage,
    DecisionFile,
    SystemAlert,
}

/// Unified summary of a pending user-attention item surfaced by the daemon control plane.
///
/// Identifier, digest, and free-text fields are redacted in [`fmt::Debug`] output so structured
/// logs never leak prompt titles, details, or digest bytes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAskSummary {
    pub ask_id: String,
    pub priority: PendingAskPriority,
    pub source: PendingAskSource,
    pub pane_id: Option<PaneId>,
    pub approval_id: Option<ApprovalId>,
    pub payload_sha256: Option<[u8; 32]>,
    pub title: String,
    pub detail: String,
    pub risk_level: ApprovalRiskLevel,
    pub created_at_ms: u64,
}

impl fmt::Debug for PendingAskSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAskSummary")
            .field("ask_id_len", &self.ask_id.len())
            .field("priority", &self.priority)
            .field("source", &self.source)
            .field("pane_id", &self.pane_id)
            .field("approval_id", &self.approval_id)
            .field("has_payload_sha256", &self.payload_sha256.is_some())
            .field("title_len", &self.title.len())
            .field("detail_len", &self.detail.len())
            .field("risk_level", &self.risk_level)
            .field("created_at_ms", &self.created_at_ms)
            .finish()
    }
}

/// Whether a workflow pack file loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PackStatus {
    Loaded,
    Invalid,
}

/// One file of the user's workflow packs directory. Every string is redacted and sanitized by
/// the daemon.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackSummary {
    /// Empty when the packs directory itself could not be loaded.
    pub file_name: String,
    pub status: PackStatus,
    /// Empty when [`PackStatus::Invalid`], like `name` and `version`.
    pub id: String,
    pub name: String,
    pub version: String,
    /// Why the file is invalid, or why a watch file of a loaded pack is not read.
    pub detail: String,
    /// Advisory caps: shown and warned about, never enforced.
    pub day_limit: Option<u16>,
    pub night_limit: Option<u16>,
}

impl fmt::Debug for PackSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PackSummary")
            .field("status", &self.status)
            .field("id_len", &self.id.len())
            .field("detail_len", &self.detail.len())
            .field("day_limit", &self.day_limit)
            .field("night_limit", &self.night_limit)
            .finish_non_exhaustive()
    }
}

/// Actor identity attributed to a timeline activity event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TimelineActor {
    User,
    Claude,
    Codex,
    Agy,
    Subagent,
    Hook,
    System,
}

/// Provenance of a code diff attached to a timeline activity event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TimelineDiffOrigin {
    ToolExact,
    WorktreeDelta,
}

/// Redacted summary of a single activity event in a pane or workspace timeline.
///
/// Identifier, kind, and summary strings are redacted in [`fmt::Debug`] output so structured
/// logs never leak timeline text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineEventSummary {
    pub event_id: String,
    pub pane_id: Option<PaneId>,
    pub actor: TimelineActor,
    pub kind: String,
    pub summary: String,
    pub diff_origin: Option<TimelineDiffOrigin>,
    pub timestamp_ms: u64,
}

impl fmt::Debug for TimelineEventSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimelineEventSummary")
            .field("event_id_len", &self.event_id.len())
            .field("pane_id", &self.pane_id)
            .field("actor", &self.actor)
            .field("kind_len", &self.kind.len())
            .field("summary_len", &self.summary.len())
            .field("diff_origin", &self.diff_origin)
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}

/// Availability status of a discovered `mthop` peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MthopPeerStatus {
    Online,
    Listening,
    Limited,
    Offline,
}

/// Summary of a discovered `mthop` peer and its unread/reply counters.
///
/// Peer name and agent identifiers are redacted in [`fmt::Debug`] output so structured logs
/// never leak workspace or peer names.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopPeerSummary {
    pub name: String,
    pub agent: Option<String>,
    pub status: MthopPeerStatus,
    pub pending_messages: u32,
    pub needs_reply_count: u32,
    pub last_used_at_ms: u64,
}

impl fmt::Debug for MthopPeerSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopPeerSummary")
            .field("name_len", &self.name.len())
            .field("agent_len", &self.agent.as_ref().map(String::len))
            .field("status", &self.status)
            .field("pending_messages", &self.pending_messages)
            .field("needs_reply_count", &self.needs_reply_count)
            .field("last_used_at_ms", &self.last_used_at_ms)
            .finish()
    }
}

/// Messages sent from a GUI/TUI client to the local Termoth daemon.
///
/// Sensitive variants (`InputBytes`, `KeyEvent`, `SpawnPane`, `SubmitApproval`) redact raw input
/// bytes, keystrokes, environment values, and approval text in [`fmt::Debug`] output so tracing
/// never leaks typed passwords or secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMessage {
    SpawnPane(SpawnPaneRequest),
    AttachPane {
        pane_id: PaneId,
        size: TerminalSize,
    },
    DetachPane {
        pane_id: PaneId,
    },
    ResizePane {
        pane_id: PaneId,
        size: TerminalSize,
    },
    ClosePane {
        pane_id: PaneId,
        force: bool,
    },
    InputBytes {
        pane_id: PaneId,
        bytes: Vec<u8>,
    },
    KeyEvent {
        pane_id: PaneId,
        event: KeyEvent,
    },
    FrameAck {
        pane_id: PaneId,
        seq: u64,
    },
    /// Compare-and-swap approval resolution requiring the exact SHA-256 digest of the approved payload.
    ResolveApproval {
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
    },
    /// Liveness and protocol version probe.
    Ping,
    /// Query summaries of all live daemon-managed panes.
    ListPanes,
    /// Request graceful daemon shutdown (closing all panes via Drain-on-Close).
    Shutdown,
    /// Spawn a pane with an optional initial title (additive over [`Self::SpawnPane`]).
    SpawnPaneWithTitle {
        request: SpawnPaneRequest,
        title: Option<String>,
    },
    /// Update a pane's display title (redacted by the daemon before broadcast or persistence).
    SetPaneTitle {
        pane_id: PaneId,
        title: String,
    },
    /// Forward an external or shell-integration hook event into a pane timeline.
    EmitHookEvent(HookEventNotice),
    /// Query the daemon PID and spawned shell PIDs of all live daemon-managed panes.
    ListPanePids,
    /// Submit a redacted external hook approval request and await its CAS-verified outcome.
    SubmitApproval(SubmitApprovalRequest),
    /// Query all pending user-attention asks ordered by priority.
    ListPendingAsks,
    /// Query discovered `mthop` peers and unread/reply counters.
    ListMthopPeers,
    /// Query recent redacted timeline events (optionally filtered to a single pane).
    ListTimeline {
        pane_id: Option<PaneId>,
        limit: u32,
    },
    /// Compare-and-swap approval resolution carrying an optional redacted user reason
    /// (additive over [`Self::ResolveApproval`]).
    ResolveApprovalWithReason {
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
        reason: Option<String>,
    },
    /// Query recent redacted hook execution events from `hook_events` (newest first).
    ListHookEvents {
        limit: Option<u32>,
    },
    /// Query the daemon's build version and instance id. Send only when the daemon's `Pong` reports at least
    /// [`DAEMON_INFO_MIN_MINOR`].
    DaemonInfo,
    /// Query the workflow packs and their load status. Send only when the daemon's `Pong` reports
    /// at least [`LIST_PACKS_MIN_MINOR`].
    ListPacks,
    /// Query hook events with their tool, risk and detail kind. Send only when the daemon's
    /// `Pong` reports at least [`crate::HOOK_HISTORY_MIN_MINOR`].
    ListHookHistory(HookHistoryQuery),
    /// Query why the `mthop` peer list may be empty. Send only when the daemon's `Pong` reports
    /// at least [`MTHOP_BUS_STATE_MIN_MINOR`].
    MthopBusState,
    /// Ask for the exact command of one open approval. Any client that may resolve approvals may
    /// ask: the daemon checks the peer's user only, so it cannot tell the app from a process
    /// inside a pane. Send only when the daemon's `Pong` reports at least
    /// [`crate::EXACT_COMMAND_MIN_MINOR`].
    GetExactCommand {
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
    },
    /// Query the `mthop` peers with the pane each one runs in. Send only when the daemon's
    /// `Pong` reports at least [`MTHOP_PEER_LOCATIONS_MIN_MINOR`].
    ListMthopPeerLocations,
    /// Have `mthop` forget closed sessions, at most [`MAX_MTHOP_PEERS`]. The daemon finds each name
    /// in the bus itself. Any process of the same user can ask. Send only when the daemon's `Pong`
    /// reports at least [`MTHOP_FORGET_MIN_MINOR`].
    ForgetMthopSessions {
        sessions: Vec<MthopForgetRequest>,
    },
    /// Which closed sessions can be resumed, answered with
    /// [`DaemonMessage::MthopResumableSessions`]. Send only when the daemon's `Pong` reports at
    /// least [`MTHOP_RESUME_MIN_MINOR`].
    ListMthopResumable,
    /// Opens a pane that runs `mthop resume` for a closed session, answered with
    /// [`DaemonMessage::MthopSessionResumed`]. The daemon reads the name from the bus itself and
    /// opens at most one pane per session. Same version rule.
    ResumeMthopSession {
        session: MthopResumeRequest,
        size: TerminalSize,
    },
    /// What is left of each account's plan, answered with [`DaemonMessage::MthopQuota`]. The
    /// daemon keeps the answer a few minutes; `refresh` asks again, if the last one is not too
    /// new. The reply can take the better part of a minute. Send only when the daemon's `Pong`
    /// reports at least [`MTHOP_QUOTA_MIN_MINOR`].
    ReadMthopQuota {
        refresh: bool,
    },
    /// [`ClientMessage::ResumeMthopSession`] on an account of [`MthopQuota::Read`]. Same version
    /// rule as [`ClientMessage::ReadMthopQuota`].
    ResumeMthopSessionOn {
        session: MthopResumeRequest,
        size: TerminalSize,
        account: String,
    },
    /// Whether questions can be closed, answered with [`DaemonMessage::MthopDismissSupport`].
    /// Runs `mthop --version`, so the reply can take some seconds. Send only when the daemon's
    /// `Pong` reports at least [`MTHOP_DISMISS_MIN_MINOR`].
    ReadMthopDismissSupport,
    /// Have `mthop` stop waiting for a reply to open questions, at most [`MAX_MTHOP_DISMISS`],
    /// answered with [`DaemonMessage::MthopQuestionsDismissed`]. The daemon checks each against
    /// the bus first; each session that asked is told by `mthop`. Same version rule as
    /// [`ClientMessage::ReadMthopDismissSupport`].
    DismissMthopQuestions {
        questions: Vec<MthopDismissRequest>,
    },
    /// Moves the pane's one viewport, which every attached client sees. The position comes back
    /// in the render frames. Input to the pane returns it to the bottom. Send only when the
    /// daemon's `Pong` reports at least [`SCROLL_MIN_MINOR`].
    ScrollPane {
        pane_id: PaneId,
        to: ScrollTo,
    },
    /// The mouse over a pane this client is attached to. Dropped when the pane's program did not
    /// ask for it. Send only when the daemon's `Pong` reports at least [`MOUSE_MIN_MINOR`].
    MouseInput {
        pane_id: PaneId,
        input: MouseInput,
    },
    /// [`ClientMessage::SpawnPane`] with a number the client picked, so that it can recognise the
    /// pane later even when it never read the reply. The daemon neither reads nor logs it and
    /// keeps it only as long as the pane. Send only when the daemon's `Pong` reports at least
    /// [`PANE_TAGS_MIN_MINOR`].
    ///
    /// A tag has one live pane at most: while it lives or is starting, another request with the
    /// tag is answered with it, and what that request asks for is not applied.
    SpawnPaneTagged {
        request: SpawnPaneRequest,
        tag: u64,
    },
    /// Which live panes were opened by [`ClientMessage::SpawnPaneTagged`], answered with
    /// [`DaemonMessage::PaneTags`]. Same version rule.
    ListPaneTags,
    /// What each pane's program says it is doing, answered with [`DaemonMessage::AgentReports`].
    /// Send only when the daemon's `Pong` reports at least [`AGENT_REPORTS_MIN_MINOR`].
    ReadAgentReports,
    /// Which account each closed session is on, answered with
    /// [`DaemonMessage::MthopSessionAccounts`]. Send only when the daemon's `Pong` reports at
    /// least [`MTHOP_SESSION_ACCOUNTS_MIN_MINOR`].
    ListMthopSessionAccounts,
    /// Searches the whole history of a pane this client is attached to, and scrolls to the selected
    /// match. Answered with [`DaemonMessage::FindResult`] once the history is read. An empty query
    /// closes the search. Send only when the daemon's `Pong` reports at least
    /// [`crate::FIND_MIN_MINOR`].
    FindInPane {
        pane_id: PaneId,
        query: String,
        case_sensitive: bool,
        step: FindStep,
    },
    /// Sets the settings it carries, leaving the absent ones as they are; answered with
    /// [`DaemonMessage::Ack`]. Send only when the daemon's `Pong` reports at least
    /// [`crate::DAEMON_SETTINGS_MIN_MINOR`].
    SetDaemonSettings(DaemonSettings),
    /// Asks what was set, answered with [`DaemonMessage::DaemonSettings`]. Same minor as
    /// [`ClientMessage::SetDaemonSettings`].
    GetDaemonSettings,
    /// [`ClientMessage::ReadAgentReports`] with each pane's wait, answered with
    /// [`DaemonMessage::AgentStates`]. Send only when the daemon's `Pong` reports at least
    /// [`PANE_WAITS_MIN_MINOR`].
    ReadAgentStates,
    /// What an app says about itself, answered with [`DaemonMessage::AppPresence`]. Command line
    /// and hook connections never send it, so they are not counted. Send only when the daemon's
    /// `Pong` reports at least [`APP_PRESENCE_MIN_MINOR`].
    AppPresence(AppPresence),
    /// Reads or sets the approval policy. Send only when the daemon's `Pong` reports at least
    /// [`crate::APPROVAL_POLICY_MIN_MINOR`].
    ApprovalPolicy(ApprovalPolicyRequest),
    /// The person's own answer, from the app: [`ClientMessage::ResolveApproval`] is what every
    /// other caller sends. Refused for an approval from a process inside a terminal, or one the
    /// daemon cannot identify. Same minor as [`ClientMessage::ApprovalPolicy`].
    ResolveApprovalAsPerson {
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
        reason: Option<String>,
    },
    /// Forgets a pane's history and the screen above its cursor. Nothing on the alternate
    /// screen. Send only when the daemon's `Pong` reports at least [`CLEAR_PANE_MIN_MINOR`].
    ClearPane {
        pane_id: PaneId,
    },
    /// This connection takes [`DaemonMessage::ClipboardWrite`] for the panes it is attached to.
    /// Send only when the daemon's `Pong` reports at least [`CLIPBOARD_WRITE_MIN_MINOR`].
    AcceptClipboardWrites,
    /// Asks an attached pane for its history and screen as text, answered by
    /// [`DaemonMessage::PaneText`]. Send only when the daemon's `Pong` reports at least
    /// [`PANE_TEXT_MIN_MINOR`].
    ReadPaneText {
        pane_id: PaneId,
    },
    /// Asks which program reads what is typed into a pane now, answered by
    /// [`DaemonMessage::ForegroundProgram`]. Send only when the daemon's `Pong` reports at least
    /// [`FOREGROUND_PROGRAM_MIN_MINOR`].
    ReadForegroundProgram {
        pane_id: PaneId,
    },
}

impl fmt::Debug for ClientMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SpawnPane(req) => f.debug_tuple("SpawnPane").field(req).finish(),
            Self::AttachPane { pane_id, size } => f
                .debug_struct("AttachPane")
                .field("pane_id", pane_id)
                .field("size", size)
                .finish(),
            Self::DetachPane { pane_id } => f
                .debug_struct("DetachPane")
                .field("pane_id", pane_id)
                .finish(),
            Self::ResizePane { pane_id, size } => f
                .debug_struct("ResizePane")
                .field("pane_id", pane_id)
                .field("size", size)
                .finish(),
            Self::MouseInput { pane_id, input } => f
                .debug_struct("MouseInput")
                .field("pane_id", pane_id)
                .field("input", input)
                .finish(),
            Self::FindInPane { pane_id, query, .. } => f
                .debug_struct("FindInPane")
                .field("pane_id", pane_id)
                .field("query_len", &query.len())
                .finish_non_exhaustive(),
            Self::ScrollPane { pane_id, to } => f
                .debug_struct("ScrollPane")
                .field("pane_id", pane_id)
                .field("to", to)
                .finish(),
            Self::ClosePane { pane_id, force } => f
                .debug_struct("ClosePane")
                .field("pane_id", pane_id)
                .field("force", force)
                .finish(),
            Self::InputBytes { pane_id, bytes } => f
                .debug_struct("InputBytes")
                .field("pane_id", pane_id)
                .field("bytes_len", &bytes.len())
                .finish(),
            Self::KeyEvent { pane_id, event } => f
                .debug_struct("KeyEvent")
                .field("pane_id", pane_id)
                .field("event", event)
                .finish(),
            Self::FrameAck { pane_id, seq } => f
                .debug_struct("FrameAck")
                .field("pane_id", pane_id)
                .field("seq", seq)
                .finish(),
            Self::ResolveApproval {
                approval_id,
                expected_payload_sha256,
                decision,
            } => f
                .debug_struct("ResolveApproval")
                .field("approval_id", approval_id)
                .field(
                    "expected_payload_sha256_len",
                    &expected_payload_sha256.len(),
                )
                .field("decision", decision)
                .finish(),
            Self::Ping => f.write_str("Ping"),
            Self::ListPanes => f.write_str("ListPanes"),
            Self::Shutdown => f.write_str("Shutdown"),
            Self::DaemonInfo => f.write_str("DaemonInfo"),
            Self::ListPacks => f.write_str("ListPacks"),
            Self::MthopBusState => f.write_str("MthopBusState"),
            Self::ListMthopPeerLocations => f.write_str("ListMthopPeerLocations"),
            Self::ListMthopResumable => f.write_str("ListMthopResumable"),
            Self::ResumeMthopSession { session, .. } => f
                .debug_struct("ResumeMthopSession")
                .field("session", session)
                .finish(),
            Self::ReadMthopQuota { refresh } => f
                .debug_struct("ReadMthopQuota")
                .field("refresh", refresh)
                .finish(),
            Self::ResumeMthopSessionOn { session, .. } => f
                .debug_struct("ResumeMthopSessionOn")
                .field("session", session)
                .finish_non_exhaustive(),
            Self::ReadMthopDismissSupport => f.write_str("ReadMthopDismissSupport"),
            Self::ReadAgentReports => f.write_str("ReadAgentReports"),
            Self::ReadAgentStates => f.write_str("ReadAgentStates"),
            Self::AppPresence(ask) => f.debug_tuple("AppPresence").field(ask).finish(),
            Self::ApprovalPolicy(request) => {
                f.debug_tuple("ApprovalPolicy").field(request).finish()
            }
            Self::ResolveApprovalAsPerson {
                approval_id,
                decision,
                reason,
                ..
            } => f
                .debug_struct("ResolveApprovalAsPerson")
                .field("approval_id", approval_id)
                .field("decision", decision)
                .field("reason_len", &reason.as_ref().map(String::len))
                .finish(),
            Self::AcceptClipboardWrites => f.write_str("AcceptClipboardWrites"),
            Self::ReadPaneText { pane_id } => f
                .debug_struct("ReadPaneText")
                .field("pane_id", pane_id)
                .finish(),
            Self::ReadForegroundProgram { pane_id } => f
                .debug_struct("ReadForegroundProgram")
                .field("pane_id", pane_id)
                .finish(),
            Self::ClearPane { pane_id } => f
                .debug_struct("ClearPane")
                .field("pane_id", pane_id)
                .finish(),
            Self::ListMthopSessionAccounts => f.write_str("ListMthopSessionAccounts"),
            Self::SetDaemonSettings(settings) => {
                f.debug_tuple("SetDaemonSettings").field(settings).finish()
            }
            Self::GetDaemonSettings => f.write_str("GetDaemonSettings"),
            Self::DismissMthopQuestions { questions } => f
                .debug_struct("DismissMthopQuestions")
                .field("questions_len", &questions.len())
                .finish(),
            Self::ForgetMthopSessions { sessions } => f
                .debug_struct("ForgetMthopSessions")
                .field("sessions_len", &sessions.len())
                .finish(),
            Self::SpawnPaneTagged { request, .. } => f
                .debug_struct("SpawnPaneTagged")
                .field("request", request)
                .finish_non_exhaustive(),
            Self::ListPaneTags => f.write_str("ListPaneTags"),
            Self::SpawnPaneWithTitle { request, title } => f
                .debug_struct("SpawnPaneWithTitle")
                .field("request", request)
                .field("title_len", &title.as_ref().map(String::len))
                .finish(),
            Self::SetPaneTitle { pane_id, title } => f
                .debug_struct("SetPaneTitle")
                .field("pane_id", pane_id)
                .field("title_len", &title.len())
                .finish(),
            Self::EmitHookEvent(notice) => f
                .debug_struct("EmitHookEvent")
                .field("pane_id", &notice.pane_id)
                .field("hook_name_len", &notice.hook_name.len())
                .field("detail_len", &notice.detail.len())
                .field("timestamp_ms", &notice.timestamp_ms)
                .finish(),
            Self::ListPanePids => f.write_str("ListPanePids"),
            Self::SubmitApproval(req) => f.debug_tuple("SubmitApproval").field(req).finish(),
            Self::ListPendingAsks => f.write_str("ListPendingAsks"),
            Self::ListMthopPeers => f.write_str("ListMthopPeers"),
            Self::ListTimeline { pane_id, limit } => f
                .debug_struct("ListTimeline")
                .field("pane_id", pane_id)
                .field("limit", limit)
                .finish(),
            Self::ResolveApprovalWithReason {
                approval_id,
                expected_payload_sha256,
                decision,
                reason,
            } => f
                .debug_struct("ResolveApprovalWithReason")
                .field("approval_id", approval_id)
                .field(
                    "expected_payload_sha256_len",
                    &expected_payload_sha256.len(),
                )
                .field("decision", decision)
                .field("reason_len", &reason.as_ref().map(String::len))
                .finish(),
            Self::ListHookHistory(query) => f.debug_tuple("ListHookHistory").field(query).finish(),
            Self::GetExactCommand { approval_id, .. } => f
                .debug_struct("GetExactCommand")
                .field("approval_id", approval_id)
                .finish_non_exhaustive(),
            Self::ListHookEvents { limit } => f
                .debug_struct("ListHookEvents")
                .field("limit", limit)
                .finish(),
        }
    }
}

impl ClientMessage {
    /// Returns the recommended IPC [`Lane`] for this client message.
    pub const fn default_lane(&self) -> Lane {
        match self {
            Self::FrameAck { .. } => Lane::RenderDelta,
            Self::ResolveApproval { .. }
            | Self::ResolveApprovalWithReason { .. }
            | Self::ResolveApprovalAsPerson { .. }
            | Self::ApprovalPolicy(_)
            | Self::EmitHookEvent(_)
            | Self::SubmitApproval(_)
            | Self::ListHookEvents { .. }
            | Self::ListHookHistory(_)
            | Self::GetExactCommand { .. } => Lane::EventsHooks,
            Self::SpawnPane(_)
            | Self::SpawnPaneWithTitle { .. }
            | Self::SpawnPaneTagged { .. }
            | Self::ListPaneTags
            | Self::AttachPane { .. }
            | Self::DetachPane { .. }
            | Self::ResizePane { .. }
            | Self::ScrollPane { .. }
            | Self::FindInPane { .. }
            | Self::MouseInput { .. }
            | Self::ClosePane { .. }
            | Self::InputBytes { .. }
            | Self::KeyEvent { .. }
            | Self::Ping
            | Self::ListPanes
            | Self::ListPanePids
            | Self::ListPendingAsks
            | Self::ListMthopPeers
            | Self::ListTimeline { .. }
            | Self::Shutdown
            | Self::DaemonInfo
            | Self::ListPacks
            | Self::MthopBusState
            | Self::ListMthopPeerLocations
            | Self::ForgetMthopSessions { .. }
            | Self::ListMthopResumable
            | Self::ResumeMthopSession { .. }
            | Self::ReadMthopQuota { .. }
            | Self::ResumeMthopSessionOn { .. }
            | Self::ReadMthopDismissSupport
            | Self::DismissMthopQuestions { .. }
            | Self::ReadAgentReports
            | Self::ReadAgentStates
            | Self::AppPresence(_)
            | Self::ClearPane { .. }
            | Self::AcceptClipboardWrites
            | Self::ReadPaneText { .. }
            | Self::ReadForegroundProgram { .. }
            | Self::ListMthopSessionAccounts
            | Self::SetDaemonSettings(_)
            | Self::GetDaemonSettings
            | Self::SetPaneTitle { .. } => Lane::ControlInput,
        }
    }
}

/// Messages emitted from the local Termoth daemon to a connected client.
///
/// Free-text, byte-buffer, and digest fields are redacted in [`fmt::Debug`] output (printing
/// byte or item lengths only) so structured logs never leak terminal output, approval payloads,
/// hook details, or error messages.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DaemonMessage {
    PaneSpawned {
        pane_id: PaneId,
    },
    PaneAttached {
        pane_id: PaneId,
        snapshot: Vec<u8>,
        seq: u64,
    },
    PaneDetached {
        pane_id: PaneId,
    },
    PaneClosed {
        pane_id: PaneId,
        exit_code: Option<i32>,
    },
    RenderDelta(RenderDeltaPayload),
    PaneStatusUpdate(PaneStatusUpdate),
    ApprovalRequest(ApprovalRequest),
    ApprovalResolved {
        approval_id: ApprovalId,
        applied: bool,
        reason: Option<String>,
    },
    HookEventNotice(HookEventNotice),
    Error {
        code: String,
        message: String,
    },
    /// Reply to [`ClientMessage::Ping`].
    Pong {
        proto_major: u16,
        proto_minor: u16,
    },
    /// Reply to [`ClientMessage::ListPanes`].
    PaneList {
        panes: Vec<PaneSummary>,
    },
    /// Generic success acknowledgment for control commands (`InputBytes`, `ResizePane`, etc.).
    Ack,
    /// Serialized `KeyModeState` update so attached clients can keep 0-RTT key encoders in sync.
    KeyModeChanged {
        pane_id: PaneId,
        encoded_key_mode: Vec<u8>,
    },
    /// Acknowledgment emitted before the daemon begins graceful shutdown.
    ShutdownAck,
    /// Reply to [`ClientMessage::ListPanePids`].
    PanePids {
        daemon_pid: u32,
        panes: Vec<PanePidInfo>,
    },
    /// Terminal outcome returned to the caller of [`ClientMessage::SubmitApproval`].
    ApprovalSubmissionOutcome {
        approval_id: ApprovalId,
        outcome: ApprovalOutcome,
        reason: Option<String>,
    },
    /// Reply to [`ClientMessage::ListPendingAsks`].
    PendingAsksList {
        asks: Vec<PendingAskSummary>,
    },
    /// Reply to [`ClientMessage::ListMthopPeers`].
    MthopPeersList {
        peers: Vec<MthopPeerSummary>,
    },
    /// Reply to [`ClientMessage::ListTimeline`].
    TimelineList {
        events: Vec<TimelineEventSummary>,
    },
    /// Reply to [`ClientMessage::ListHookEvents`].
    HookEventsList {
        events: Vec<HookEventSummary>,
    },
    /// Reply to [`ClientMessage::DaemonInfo`].
    DaemonInfo {
        version: String,
        /// Random per daemon start. Tells whether saved pane ids still belong to this daemon;
        /// never used for trust.
        instance_id: u64,
    },
    /// Reply to [`ClientMessage::ListPacks`], in filename order.
    PacksList {
        packs: Vec<PackSummary>,
    },
    /// Reply to [`ClientMessage::ListHookHistory`].
    HookHistoryList(HookHistory),
    /// Reply to [`ClientMessage::MthopBusState`].
    MthopBusState {
        state: MthopBusState,
    },
    /// Reply to [`ClientMessage::GetExactCommand`], naming the approval it belongs to. Never
    /// broadcast. `command` is `None` when it is not available.
    ExactCommand {
        approval_id: ApprovalId,
        payload_sha256: [u8; 32],
        command: Option<ExactCommand>,
    },
    /// Reply to [`ClientMessage::ListMthopPeerLocations`], at most [`MAX_MTHOP_PEERS`] entries in
    /// the order of [`DaemonMessage::MthopPeersList`].
    MthopPeerLocations {
        peers: Vec<MthopPeerLocated>,
    },
    /// Reply to [`ClientMessage::ForgetMthopSessions`], one result per session in its order.
    MthopSessionsForgotten {
        results: Vec<MthopForgetResult>,
    },
    /// Reply to [`ClientMessage::ListMthopResumable`]: one entry per closed listed session.
    MthopResumableSessions {
        sessions: Vec<MthopResumable>,
    },
    /// Reply to [`ClientMessage::ResumeMthopSession`].
    MthopSessionResumed {
        outcome: MthopResumeOutcome,
    },
    /// Reply to [`ClientMessage::ReadMthopQuota`].
    MthopQuota {
        quota: MthopQuota,
    },
    /// Reply to [`ClientMessage::ReadMthopDismissSupport`].
    MthopDismissSupport {
        support: MthopDismissSupport,
    },
    /// Reply to [`ClientMessage::DismissMthopQuestions`].
    MthopQuestionsDismissed {
        reply: MthopDismissReply,
    },
    /// Reply to [`ClientMessage::ListPaneTags`].
    PaneTags {
        tags: Vec<(PaneId, u64)>,
    },
    /// Reply to [`ClientMessage::ReadAgentReports`]: only the panes whose program has said.
    AgentReports {
        reports: Vec<AgentReport>,
    },
    /// Reply to [`ClientMessage::ListMthopSessionAccounts`]: only the closed listed sessions
    /// whose account can be named.
    MthopSessionAccounts {
        sessions: Vec<MthopSessionAccount>,
    },
    /// Reply to [`ClientMessage::FindInPane`].
    FindResult {
        pane_id: PaneId,
        outcome: FindOutcome,
    },
    /// Reply to [`ClientMessage::GetDaemonSettings`].
    DaemonSettings(DaemonSettings),
    /// Reply to [`ClientMessage::ReadAgentStates`]: the panes whose program has said, and the
    /// panes that wait.
    AgentStates {
        reports: Vec<AgentReport>,
        waits: Vec<PaneWait>,
    },
    /// Reply to [`ClientMessage::AppPresence`].
    AppPresence {
        /// The other apps connected now.
        others: u32,
        /// The daemon is shutting down because its last app asked.
        shutting_down: bool,
    },
    /// Reply to [`crate::ApprovalPolicyRequest::SetLevel`]: the level now in force.
    ApprovalLevelSet(ApprovalLevel),
    /// Reply to [`crate::ApprovalPolicyRequest::ListDecisions`], newest first.
    ApprovalDecisions(Vec<ApprovalDecisionRecord>),
    /// Unsolicited: the level in force, once a connection of at least
    /// [`crate::APPROVAL_POLICY_MIN_MINOR`] sends its first request, and again on each change.
    ApprovalLevelChanged(ApprovalLevel),
    /// A program asked to put `text` on the clipboard (OSC 52). Sent only after
    /// [`ClientMessage::AcceptClipboardWrites`]; whether it is written is the receiver's choice.
    ClipboardWrite {
        pane_id: PaneId,
        text: String,
    },
    /// Reply to [`ClientMessage::ReadPaneText`].
    PaneText {
        pane_id: PaneId,
        text: String,
        /// The oldest of the history did not fit in [`MAX_PANE_TEXT_BYTES`].
        truncated: bool,
    },
    /// Reply to [`ClientMessage::ReadForegroundProgram`]: the program's file name, never its
    /// arguments. `None` when it is not certain.
    ForegroundProgram {
        pane_id: PaneId,
        name: Option<String>,
    },
}

impl fmt::Debug for DaemonMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The text is the program's and may be a secret.
            Self::ClipboardWrite { pane_id, text } => f
                .debug_struct("ClipboardWrite")
                .field("pane_id", pane_id)
                .field("bytes", &text.len())
                .finish(),
            Self::PaneText {
                pane_id,
                text,
                truncated,
            } => f
                .debug_struct("PaneText")
                .field("pane_id", pane_id)
                .field("bytes", &text.len())
                .field("truncated", truncated)
                .finish(),
            Self::ForegroundProgram { pane_id, name } => f
                .debug_struct("ForegroundProgram")
                .field("pane_id", pane_id)
                .field("name", name)
                .finish(),
            Self::FindResult { pane_id, .. } => f
                .debug_struct("FindResult")
                .field("pane_id", pane_id)
                .finish_non_exhaustive(),
            Self::PaneSpawned { pane_id } => f
                .debug_struct("PaneSpawned")
                .field("pane_id", pane_id)
                .finish(),
            Self::PaneAttached {
                pane_id,
                snapshot,
                seq,
            } => f
                .debug_struct("PaneAttached")
                .field("pane_id", pane_id)
                .field("snapshot_len", &snapshot.len())
                .field("seq", seq)
                .finish(),
            Self::PaneDetached { pane_id } => f
                .debug_struct("PaneDetached")
                .field("pane_id", pane_id)
                .finish(),
            Self::PaneClosed { pane_id, exit_code } => f
                .debug_struct("PaneClosed")
                .field("pane_id", pane_id)
                .field("exit_code", exit_code)
                .finish(),
            Self::RenderDelta(delta) => f
                .debug_struct("RenderDelta")
                .field("pane_id", &delta.pane_id)
                .field("seq", &delta.seq)
                .field("dirty_rows_len", &delta.dirty_rows.len())
                .field("encoded_cells_len", &delta.encoded_cells.len())
                .finish(),
            Self::PaneStatusUpdate(update) => f
                .debug_struct("PaneStatusUpdate")
                .field("pane_id", &update.pane_id)
                .field("status", &update.status)
                .field("title_len", &update.title.as_ref().map(String::len))
                .field("cwd_len", &update.cwd.as_ref().map(String::len))
                .field("last_exit_code", &update.last_exit_code)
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
            Self::Pong {
                proto_major,
                proto_minor,
            } => f
                .debug_struct("Pong")
                .field("proto_major", proto_major)
                .field("proto_minor", proto_minor)
                .finish(),
            Self::PaneList { panes } => f
                .debug_struct("PaneList")
                .field("panes_len", &panes.len())
                .finish(),
            Self::Ack => f.write_str("Ack"),
            Self::KeyModeChanged {
                pane_id,
                encoded_key_mode,
            } => f
                .debug_struct("KeyModeChanged")
                .field("pane_id", pane_id)
                .field("encoded_key_mode_len", &encoded_key_mode.len())
                .finish(),
            Self::ShutdownAck => f.write_str("ShutdownAck"),
            Self::AppPresence {
                others,
                shutting_down,
            } => f
                .debug_struct("AppPresence")
                .field("others", others)
                .field("shutting_down", shutting_down)
                .finish(),
            Self::PanePids { daemon_pid, panes } => f
                .debug_struct("PanePids")
                .field("daemon_pid", daemon_pid)
                .field("panes_len", &panes.len())
                .finish(),
            Self::ApprovalSubmissionOutcome {
                approval_id,
                outcome,
                reason,
            } => f
                .debug_struct("ApprovalSubmissionOutcome")
                .field("approval_id", approval_id)
                .field("outcome", outcome)
                .field("reason_len", &reason.as_ref().map(String::len))
                .finish(),
            Self::PendingAsksList { asks } => f
                .debug_struct("PendingAsksList")
                .field("asks_len", &asks.len())
                .finish(),
            Self::MthopPeersList { peers } => f
                .debug_struct("MthopPeersList")
                .field("peers_len", &peers.len())
                .finish(),
            Self::TimelineList { events } => f
                .debug_struct("TimelineList")
                .field("events_len", &events.len())
                .finish(),
            Self::HookHistoryList(history) => {
                f.debug_tuple("HookHistoryList").field(history).finish()
            }
            Self::ExactCommand {
                approval_id,
                command,
                ..
            } => f
                .debug_struct("ExactCommand")
                .field("approval_id", approval_id)
                .field("command", command)
                .finish_non_exhaustive(),
            Self::HookEventsList { events } => f
                .debug_struct("HookEventsList")
                .field("events_len", &events.len())
                .finish(),
            Self::DaemonInfo { version, .. } => f
                .debug_struct("DaemonInfo")
                .field("version_len", &version.len())
                .finish(),
            Self::MthopBusState { state } => f
                .debug_struct("MthopBusState")
                .field("state", state)
                .finish(),
            Self::MthopPeerLocations { peers } => f
                .debug_struct("MthopPeerLocations")
                .field("peers_len", &peers.len())
                .finish(),
            Self::MthopResumableSessions { sessions } => f
                .debug_struct("MthopResumableSessions")
                .field("sessions_len", &sessions.len())
                .finish(),
            Self::MthopSessionResumed { outcome } => f
                .debug_struct("MthopSessionResumed")
                .field("outcome", outcome)
                .finish(),
            Self::MthopQuota { .. } => f.debug_struct("MthopQuota").finish_non_exhaustive(),
            Self::MthopDismissSupport { support } => f
                .debug_struct("MthopDismissSupport")
                .field("support", support)
                .finish(),
            Self::PaneTags { tags } => f
                .debug_struct("PaneTags")
                .field("tags_len", &tags.len())
                .finish(),
            Self::MthopQuestionsDismissed { reply } => f
                .debug_struct("MthopQuestionsDismissed")
                .field("reply", reply)
                .finish(),
            Self::MthopSessionsForgotten { results } => f
                .debug_struct("MthopSessionsForgotten")
                .field("results_len", &results.len())
                .finish(),
            Self::ApprovalLevelSet(level) => {
                f.debug_tuple("ApprovalLevelSet").field(level).finish()
            }
            Self::ApprovalLevelChanged(level) => {
                f.debug_tuple("ApprovalLevelChanged").field(level).finish()
            }
            Self::ApprovalDecisions(decisions) => f
                .debug_struct("ApprovalDecisions")
                .field("len", &decisions.len())
                .finish(),
            Self::DaemonSettings(settings) => {
                f.debug_tuple("DaemonSettings").field(settings).finish()
            }
            Self::MthopSessionAccounts { sessions } => f
                .debug_struct("MthopSessionAccounts")
                .field("sessions_len", &sessions.len())
                .finish(),
            Self::AgentReports { reports } => f
                .debug_struct("AgentReports")
                .field("reports_len", &reports.len())
                .finish(),
            Self::AgentStates { reports, waits } => f
                .debug_struct("AgentStates")
                .field("reports_len", &reports.len())
                .field("waits_len", &waits.len())
                .finish(),
            Self::PacksList { packs } => f
                .debug_struct("PacksList")
                .field("packs_len", &packs.len())
                .finish(),
        }
    }
}

impl DaemonMessage {
    /// Returns the recommended IPC [`Lane`] for this daemon message.
    pub const fn default_lane(&self) -> Lane {
        match self {
            // Clipboard text too: it must not go ahead of control messages nor fill their queue.
            Self::PaneAttached { .. }
            | Self::TimelineList { .. }
            | Self::ClipboardWrite { .. }
            | Self::PaneText { .. } => Lane::Snapshot,
            Self::RenderDelta(_) => Lane::RenderDelta,
            Self::PaneStatusUpdate(_)
            | Self::ApprovalRequest(_)
            | Self::ApprovalResolved { .. }
            | Self::ApprovalSubmissionOutcome { .. }
            | Self::HookEventNotice(_)
            | Self::HookEventsList { .. }
            | Self::HookHistoryList(_)
            | Self::ExactCommand { .. }
            | Self::KeyModeChanged { .. } => Lane::EventsHooks,
            Self::PaneSpawned { .. }
            | Self::PaneDetached { .. }
            | Self::PaneClosed { .. }
            | Self::Error { .. }
            | Self::Pong { .. }
            | Self::PaneList { .. }
            | Self::PanePids { .. }
            | Self::PendingAsksList { .. }
            | Self::MthopPeersList { .. }
            | Self::Ack
            | Self::DaemonInfo { .. }
            | Self::PacksList { .. }
            | Self::MthopBusState { .. }
            | Self::MthopPeerLocations { .. }
            | Self::MthopSessionsForgotten { .. }
            | Self::MthopResumableSessions { .. }
            | Self::MthopSessionResumed { .. }
            | Self::MthopQuota { .. }
            | Self::MthopDismissSupport { .. }
            | Self::MthopQuestionsDismissed { .. }
            | Self::PaneTags { .. }
            | Self::AgentReports { .. }
            | Self::AgentStates { .. }
            | Self::AppPresence { .. }
            | Self::DaemonSettings(_)
            | Self::ApprovalLevelSet(_)
            | Self::ApprovalLevelChanged(_)
            | Self::ApprovalDecisions(_)
            | Self::MthopSessionAccounts { .. }
            | Self::FindResult { .. }
            | Self::ForegroundProgram { .. }
            | Self::ShutdownAck => Lane::ControlInput,
        }
    }
}

/// CLI control requests sent by `termothctl` or automation tooling to the local daemon.
///
/// Sensitive variants (`SendInput`, `SpawnPane`) redact raw input bytes and environment
/// values in [`fmt::Debug`] output so tracing never leaks typed passwords or secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CtlRequest {
    Ping,
    ListPanes,
    SpawnPane(SpawnPaneRequest),
    SendInput {
        pane_id: PaneId,
        bytes: Vec<u8>,
    },
    ResizePane {
        pane_id: PaneId,
        size: TerminalSize,
    },
    ClosePane {
        pane_id: PaneId,
        force: bool,
    },
    ResolveApproval {
        approval_id: ApprovalId,
        expected_payload_sha256: [u8; 32],
        decision: ApprovalDecision,
    },
    EmitHookEvent(HookEventNotice),
    Shutdown,
}

impl fmt::Debug for CtlRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ping => f.write_str("Ping"),
            Self::ListPanes => f.write_str("ListPanes"),
            Self::SpawnPane(req) => f.debug_tuple("SpawnPane").field(req).finish(),
            Self::SendInput { pane_id, bytes } => f
                .debug_struct("SendInput")
                .field("pane_id", pane_id)
                .field("bytes_len", &bytes.len())
                .finish(),
            Self::ResizePane { pane_id, size } => f
                .debug_struct("ResizePane")
                .field("pane_id", pane_id)
                .field("size", size)
                .finish(),
            Self::ClosePane { pane_id, force } => f
                .debug_struct("ClosePane")
                .field("pane_id", pane_id)
                .field("force", force)
                .finish(),
            Self::ResolveApproval {
                approval_id,
                expected_payload_sha256,
                decision,
            } => f
                .debug_struct("ResolveApproval")
                .field("approval_id", approval_id)
                .field(
                    "expected_payload_sha256_len",
                    &expected_payload_sha256.len(),
                )
                .field("decision", decision)
                .finish(),
            Self::EmitHookEvent(notice) => f
                .debug_struct("EmitHookEvent")
                .field("pane_id", &notice.pane_id)
                .field("hook_name_len", &notice.hook_name.len())
                .field("detail_len", &notice.detail.len())
                .field("timestamp_ms", &notice.timestamp_ms)
                .finish(),
            Self::Shutdown => f.write_str("Shutdown"),
        }
    }
}

/// CLI control responses returned by the local daemon to `termothctl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CtlResponse {
    Pong {
        proto_major: u16,
        proto_minor: u16,
    },
    PaneList {
        panes: Vec<PaneSummary>,
    },
    PaneSpawned {
        pane_id: PaneId,
    },
    Ok,
    ApprovalResolved {
        approval_id: ApprovalId,
        applied: bool,
        reason: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}
