#![forbid(unsafe_code)]

//! Redacted per-pane and workspace activity timeline aggregation, incremental byte-offset
//! JSONL log tailing, and race-free compare-and-swap (CAS) approval brokerage for Termoth.
//!
//! Architectural invariants:
//! - **Redaction first**: Every timeline event, diff preview, and approval prompt passes through
//!   [`termoth_redact::Redactor`] BEFORE UTF-8 boundary truncation, and structs holding free-form
//!   text or SHA-256 digests expose custom redacted [`std::fmt::Debug`] implementations.
//! - **Bounded I/O and memory**: [`JsonlTailer`] caps per-line length, per-poll line count, and
//!   per-poll read bytes, refuses symlinks/reparse points and non-regular files, and recovers
//!   cleanly from partial trailing writes, rotation, truncation, and hostile oversized lines.
//! - **Race-free CAS approvals**: [`ApprovalBrokerState`] enforces constant-time SHA-256 digest
//!   matching, monotonic risk escalation via [`termoth_redact::RiskClassifier`], single-resolution
//!   immutability, PTY supersession, and deterministic deadline expiration.

mod approval_fsm;
mod model;
mod tailer;

pub use approval_fsm::{
    ApprovalBrokerState, ApprovalResolution, ApprovalState, CasRejectReason,
    DEFAULT_MAX_RESOLVED_HISTORY, MAX_PENDING_APPROVALS, PendingApproval, PreparedApproval,
    compute_payload_sha256, decode_payload_sha256_hex, encode_payload_sha256_hex,
};
pub use model::{
    MAX_DIFF_HUNK_PREVIEW_BYTES, MAX_DIFF_PATH_BYTES, MAX_EVENT_BODY_BYTES, MAX_EVENT_ID_BYTES,
    MAX_EVENT_TITLE_BYTES, MAX_EVENTS_PER_SCOPE, RawTimelineDiff, RawTimelineEvent, TimelineDiff,
    TimelineEvent, TimelineEventKind, TimelineRing, redact_event_text, truncate_utf8,
};
pub use tailer::{
    FileIdentity, JsonlTailer, MAX_BATCH_LINES, MAX_LINE_BYTES, MAX_READ_BYTES_PER_POLL, TailBatch,
    TailDiagnostic, TailLine, TailerConfig,
};

/// Errors produced by `termoth-timeline` tailing, redaction, or approval state operations.
///
/// Error displays never embed raw file paths, matched secrets, or unredacted user text.
#[derive(Debug, thiserror::Error)]
pub enum TimelineError {
    #[error("timeline I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("redaction engine error: {0}")]
    Redact(#[from] termoth_redact::RedactError),
    #[error("refused unsafe file target: {reason}")]
    UnsafeFile { reason: &'static str },
    #[error("maximum pending approval capacity reached ({max})")]
    PendingApprovalsFull { max: usize },
    #[error("approval identifier space exhausted")]
    ApprovalIdExhausted,
    #[error("invalid SHA-256 hexadecimal digest")]
    InvalidSha256Hex,
}
