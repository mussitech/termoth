#![forbid(unsafe_code)]

//! External coding-agent transcript/hook adapters, read-only `mthop` v5 bridge,
//! generic work-state & pending-decisions markdown reader, and external TOML
//! workflow pack loader for Termoth.
//!
//! Security and zero-breakage invariants:
//! - Pure safe Rust (`#![forbid(unsafe_code)]`) with bounded memory caps on every file
//!   and transcript line parsed.
//! - Every extracted string passes through [`termoth_redact::Redactor`] before
//!   truncation or return, and sensitive structs implement redacted [`std::fmt::Debug`].
//! - [`MthopBridge`] opens `bus.db` strictly read-only (`SQLITE_OPEN_READ_ONLY`,
//!   `PRAGMA query_only = ON`), validates `PRAGMA user_version == 5`, and never executes
//!   migrations or writes a single byte to `bus.db`.
//! - [`WorkflowPack`] manifests are strictly validated TOML descriptors and never execute
//!   commands during loading.

mod fs_guard;

pub mod agents;
pub mod mthop;
pub mod pack_watch;
pub mod packs;
pub mod traits;
pub mod work_state;

pub use agents::{AgyAdapter, ClaudeAdapter, CodexAdapter, MAX_JSONL_LINE_BYTES, builtin_adapters};
pub use fs_guard::validate_real_directory;
pub use mthop::{
    MTHOP_SCHEMA_VERSION, MthopBridge, MthopQuestion, MthopResumeRow, MthopSession,
    MthopSessionRow, MthopSnapshot, MthopWalWatcher, MthopWatchSignal, default_mthop_db_path,
    mthop_bus_state, mthop_question_id,
};
pub use pack_watch::{
    MAX_PACK_ASKS, MAX_PACK_SCAN_BYTES, MAX_PACK_SCAN_LOOKUPS, PackAsk, PackScan, counted,
    notice_ask, scan_packs,
};
pub use packs::{
    AgentCaps, DEFAULT_HOOK_TIMEOUT_MS, LoadedPack, MAX_HOOK_TIMEOUT_MS, MAX_PACK_BYTES,
    MAX_PACK_HOOKS, MAX_PACK_WATCH_FILES, MAX_PACKS_PER_DIR, PackDirectory, PackFileError,
    PackHook, PackMetadata, PackWatchFile, WatchFileKind, WorkflowPack, default_packs_dir,
    load_packs_from_dir, load_workflow_pack_file, parse_workflow_pack,
};
pub use traits::{
    AdapterSignalCapability, AgentKind, AgentTranscriptAdapter, NormalizedHookPayload,
    NormalizedTranscriptRecord,
};
pub use work_state::{
    DecisionEntry, MAX_MARKDOWN_BYTES, MAX_WORK_STATE_ITEMS_PER_SECTION, WorkStateSummary,
    parse_decision_entries, parse_decisions_markdown, parse_work_state_markdown,
    read_decisions_file, read_work_state_file,
};

/// Errors returned by external agent, `mthop`, work-state, and workflow-pack adapters.
#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("unsupported mthop schema version: found {found}, expected {expected}")]
    UnsupportedSchemaVersion { found: i32, expected: i32 },
    #[error("could not determine user home or configuration directory")]
    MissingHomeDirectory,
    #[error("unsafe adapter path: {reason}")]
    UnsafePath { reason: &'static str },
    #[error("file exceeds maximum allowed size ({actual} bytes > {max} bytes)")]
    FileTooLarge { actual: u64, max: usize },
    #[error("invalid hook payload: {reason}")]
    InvalidHookPayload { reason: &'static str },
    #[error("invalid workflow pack: {reason}")]
    InvalidPack { reason: String },
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLite error: {message}")]
    Sqlite { message: String },
    #[error("filesystem watcher error: {kind}")]
    Watch { kind: String },
    #[error("TOML parse error: {message}")]
    TomlParse { message: String },
    #[error("secret redactor error: {0}")]
    Redact(#[from] termoth_redact::RedactError),
}

impl From<rusqlite::Error> for AdapterError {
    fn from(err: rusqlite::Error) -> Self {
        let message = match err {
            rusqlite::Error::SqliteFailure(ffi_err, _) => ffi_err.to_string(),
            rusqlite::Error::InvalidPath(_) => "invalid sqlite database path".to_owned(),
            rusqlite::Error::QueryReturnedNoRows => "sqlite query returned no rows".to_owned(),
            rusqlite::Error::QueryReturnedMoreThanOneRow => {
                "sqlite query returned more than one row".to_owned()
            }
            rusqlite::Error::FromSqlConversionFailure(..)
            | rusqlite::Error::IntegralValueOutOfRange(..)
            | rusqlite::Error::Utf8Error(..)
            | rusqlite::Error::InvalidColumnType(..) => "sqlite column type mismatch".to_owned(),
            rusqlite::Error::ToSqlConversionFailure(_)
            | rusqlite::Error::NulError(_)
            | rusqlite::Error::InvalidParameterName(_)
            | rusqlite::Error::InvalidParameterCount(..) => {
                "sqlite parameter conversion failed".to_owned()
            }
            rusqlite::Error::SqlInputError { error, .. } => error.to_string(),
            rusqlite::Error::InvalidQuery => "sqlite query is not read-only".to_owned(),
            _ => "sqlite operation failed".to_owned(),
        };
        Self::Sqlite { message }
    }
}

impl From<notify::Error> for AdapterError {
    fn from(err: notify::Error) -> Self {
        Self::Watch {
            kind: format_notify_error_kind(&err.kind),
        }
    }
}

/// Formats only the sanitized category of a `notify::ErrorKind` without ever exposing
/// local filesystem paths attached to `notify::Error::paths` or raw backend messages.
pub(crate) fn format_notify_error_kind(kind: &notify::ErrorKind) -> String {
    match kind {
        notify::ErrorKind::PathNotFound => "path not found".to_owned(),
        notify::ErrorKind::WatchNotFound => "watch not found".to_owned(),
        notify::ErrorKind::InvalidConfig(_) => "invalid watcher configuration".to_owned(),
        notify::ErrorKind::Io(err) => format!("io error ({:?})", err.kind()),
        notify::ErrorKind::MaxFilesWatch => "OS file watch limit reached".to_owned(),
        notify::ErrorKind::WatchStartFailed => "failed to start watching".to_owned(),
        notify::ErrorKind::Generic(_) => "generic watcher error".to_owned(),
        _ => "unknown watcher error".to_owned(),
    }
}
