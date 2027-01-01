use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::env;
use std::ffi::OsString;
use std::fmt;
use std::hash::BuildHasher;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TrySendError};
use std::sync::{Arc, LazyLock};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use termoth_protocol::{
    ApprovalRiskLevel, MAX_MTHOP_PEERS, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES,
    MAX_PROTOCOL_TEXT_BYTES, MthopBusState, MthopPeerStatus, MthopPeerSummary, PendingAskPriority,
    PendingAskSource, PendingAskSummary,
};
use termoth_redact::Redactor;
use tracing::warn;

#[cfg(unix)]
use crate::fs_guard::{UnixFileIdentity, unix_file_identity};
use crate::fs_guard::{
    open_verified_regular_file, redact_single_line, redact_text_bounded,
    validate_absolute_local_dir_path, validate_absolute_local_path, validate_real_dir_not_symlink,
    validate_regular_file_not_symlink,
};
use crate::{AdapterError, format_notify_error_kind};

/// Exact `mthop@0.1.7` SQLite `PRAGMA user_version` supported by [`MthopBridge`].
pub const MTHOP_SCHEMA_VERSION: i32 = 5;

const BUSY_TIMEOUT_MS: i64 = 5_000;
const MAX_AGGREGATE_RECIPIENT_ROWS: i64 = 1024;
/// Same slack as `mthop` gives the clock before a row counts as older than the boot.
const REBOOT_TOLERANCE_MS: u64 = 60_000;
const FORGOTTEN_SUFFIX: &str = " (forgotten)";
const RESERVED_NAMES: [&str; 3] = ["cli", "mthop", "all"];
/// Seeded once per process, so a key cannot be turned back into the name it stands for.
static SESSION_KEY_SEED: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// The one choice and order of the sessions listed, so a snapshot and
/// [`MthopBridge::listed_sessions`] cannot differ. Takes the row limit as `?1`.
macro_rules! select_listed_sessions {
    ($columns:expr) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM sessions \
             WHERE LOWER(name) NOT LIKE '% (forgotten)' \
               AND name NOT IN ('cli', 'mthop', 'all') \
             ORDER BY name ASC \
             LIMIT ?1"
        )
    };
}

/// Whether someone replied to the question `m`: a notice from `mthop` itself answers nothing.
macro_rules! question_answered {
    () => {
        "EXISTS (SELECT 1 FROM messages AS r WHERE r.reply_to = m.id AND r.sender <> 'mthop')"
    };
}

/// Whether the question `m`, put to the session `s`, is between sessions that are listed.
macro_rules! question_listed {
    () => {
        "LOWER(s.name) NOT LIKE '% (forgotten)' \
         AND s.name NOT IN ('cli', 'mthop', 'all') \
         AND LOWER(m.sender) NOT LIKE '% (forgotten)'"
    };
}

/// The open questions `m` put to the listed sessions `s`, shared by the count and the list so that
/// they cannot disagree. The rule is `mthop`'s: a question carries `reply_by` until it is closed
/// without an answer.
macro_rules! from_open_questions {
    () => {
        concat!(
            "FROM messages AS m \
             INNER JOIN sessions AS s ON s.name = m.recipient \
             WHERE m.needs_reply = 1 \
               AND m.reply_by IS NOT NULL \
               AND NOT ",
            question_answered!(),
            " AND ",
            question_listed!()
        )
    };
}

/// The columns of a [`MthopSessionRow`].
macro_rules! session_row_columns {
    () => {
        "name, pid, used_at, \
         (SELECT COUNT(*) FROM messages \
          WHERE recipient = sessions.name AND delivered_at IS NULL)"
    };
}

/// What the daemon needs about one peer beyond its public summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopSession {
    /// Opaque hash of the session's name: the same while the name and this process are. A rename
    /// changes it.
    pub key: u64,
    /// The launcher's process id; `None` when the session is closed.
    pub pid: Option<u32>,
}

/// One listed session with its real name, for handing back to `mthop`. Never shown or logged.
#[derive(Clone, PartialEq, Eq)]
pub struct MthopSessionRow {
    /// [`MthopSession::key`] of the same row.
    pub key: u64,
    pub name: String,
    pub used_at_ms: u64,
    /// Messages not delivered to it yet.
    pub pending_messages: u32,
    pub open: bool,
}

const ASK_ID_PREFIX: &str = "mthop-msg-";

/// The message id an `ask_id` of the pending list stands for; `None` for any other ask, and for
/// any other spelling of the id, which also bounds its length.
pub fn mthop_question_id(ask_id: &str) -> Option<i64> {
    let digits = ask_id.strip_prefix(ASK_ID_PREFIX)?;
    let id: i64 = digits.parse().ok()?;
    (id > 0 && id.to_string() == digits).then_some(id)
}

fn question_title(sender: &str, recipient: &str, redactor: &Redactor) -> String {
    let sender = redact_single_line(sender, redactor, MAX_PROTOCOL_TAG_BYTES);
    let recipient = redact_single_line(recipient, redactor, MAX_PROTOCOL_TAG_BYTES);
    let title = format!("{sender} -> {recipient}");
    redact_single_line(&title, redactor, MAX_PROTOCOL_TEXT_BYTES)
}

/// One question as it is now, whether or not it is still open. Never its text.
#[derive(Clone, PartialEq, Eq)]
pub struct MthopQuestion {
    /// [`PendingAskSummary::title`] of the same question.
    pub title: String,
    pub sent_at_ms: u64,
    /// A sender other than `mthop` itself replied.
    pub answered: bool,
    /// No reply is expected any more.
    pub closed: bool,
    /// Its sessions are ones the pending list shows questions of.
    pub listed: bool,
}

impl fmt::Debug for MthopQuestion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopQuestion")
            .field("answered", &self.answered)
            .field("closed", &self.closed)
            .field("listed", &self.listed)
            .finish_non_exhaustive()
    }
}

/// The longest session folder that is read.
const MAX_FOLDER_BYTES: i64 = 8 * 1024;

/// What resuming a listed session needs to know, with its real name and folder. Never shown or
/// logged.
#[derive(Clone, PartialEq, Eq)]
pub struct MthopResumeRow {
    pub session: MthopSessionRow,
    /// The folder the session ran in.
    pub folder: String,
    pub has_conversation: bool,
    /// The account it was last started or resumed on; empty when the bus holds no usable text.
    pub account: String,
}

impl fmt::Debug for MthopResumeRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopResumeRow")
            .field("session", &self.session)
            .field("has_conversation", &self.has_conversation)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for MthopSessionRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopSessionRow")
            .field("key", &self.key)
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

/// Resolves the default `mthop` bus SQLite path without creating or mutating any files.
///
/// Honors `MTHOP_HOME` when set and non-empty (`<MTHOP_HOME>/bus.db`), otherwise resolves
/// `$HOME/.mthop/bus.db` (or `%USERPROFILE%\.mthop\bus.db` on Windows). Rejects relative
/// or non-local paths fail-closed.
pub fn default_mthop_db_path() -> Result<PathBuf, AdapterError> {
    if let Some(mthop_home) = non_empty_env_os("MTHOP_HOME") {
        let dir = PathBuf::from(mthop_home);
        validate_absolute_local_dir_path(&dir)?;
        return Ok(dir.join("bus.db"));
    }

    #[cfg(windows)]
    {
        if let Some(home) = non_empty_env_os("HOME").or_else(|| non_empty_env_os("USERPROFILE")) {
            let dir = PathBuf::from(home);
            validate_absolute_local_dir_path(&dir)?;
            return Ok(dir.join(".mthop").join("bus.db"));
        }
        Err(AdapterError::MissingHomeDirectory)
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = non_empty_env_os("HOME") {
            let dir = PathBuf::from(home);
            validate_absolute_local_dir_path(&dir)?;
            return Ok(dir.join(".mthop").join("bus.db"));
        }
        Err(AdapterError::MissingHomeDirectory)
    }
}

/// 0 when the OS cannot tell, which leaves every row newer than the boot.
fn booted_at_ms() -> u64 {
    sysinfo::System::boot_time().saturating_mul(1_000)
}

fn non_empty_env_os(name: &str) -> Option<OsString> {
    env::var_os(name).filter(|val| !val.is_empty())
}

/// Point-in-time read-only snapshot of discovered `mthop` peers and open questions.
///
/// Uses a compact summary [`fmt::Debug`] implementation so structured logs never leak
/// peer names or message excerpts.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MthopSnapshot {
    pub captured_at_ms: u64,
    pub peers: Vec<MthopPeerSummary>,
    /// One per entry of `peers`, in the same order.
    pub sessions: Vec<MthopSession>,
    pub pending_asks: Vec<PendingAskSummary>,
}

impl fmt::Debug for MthopSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopSnapshot")
            .field("captured_at_ms", &self.captured_at_ms)
            .field("peer_count", &self.peers.len())
            .field("pending_ask_count", &self.pending_asks.len())
            .finish()
    }
}

/// Strictly read-only, zero-breakage bridge for an `mthop` v5 (`bus.db`) mailbox.
///
/// Invariants:
/// - Opens SQLite with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, `busy_timeout = 5000`,
///   `PRAGMA query_only = ON`, and `PRAGMA trusted_schema = OFF`.
/// - Never executes migrations, `PRAGMA user_version = ...`, `PRAGMA journal_mode = ...`,
///   or any write against `sessions` or `messages`.
/// - Never modifies `bus.db` (SQLite WAL read-only mode may map `-shm` read-marks) and
///   rejects any `PRAGMA user_version != 5` with [`AdapterError::UnsupportedSchemaVersion`].
pub struct MthopBridge {
    conn: Connection,
    db_path: PathBuf,
    #[cfg(unix)]
    opened_identity: UnixFileIdentity,
}

impl fmt::Debug for MthopBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopBridge")
            .field("expected_schema_version", &MTHOP_SCHEMA_VERSION)
            .field("read_only", &true)
            .finish_non_exhaustive()
    }
}

impl MthopBridge {
    /// Opens an existing `mthop` v5 `bus.db` strictly read-only.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AdapterError> {
        let path = path.as_ref();
        validate_absolute_local_path(path)?;
        validate_parent_and_sidecars(path)?;

        let (pre_file, pre_meta) = open_verified_regular_file(path)?;
        #[cfg(unix)]
        let expected_id = unix_file_identity(&pre_meta);
        #[cfg(not(unix))]
        let _ = pre_meta;

        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.pragma_update(None, "busy_timeout", BUSY_TIMEOUT_MS)?;
        conn.pragma_update(None, "query_only", "ON")?;
        conn.pragma_update(None, "trusted_schema", "OFF")?;

        let post_meta = validate_regular_file_not_symlink(path)?;
        #[cfg(unix)]
        if unix_file_identity(&post_meta) != expected_id {
            return Err(AdapterError::UnsafePath {
                reason: "database file changed concurrently while opening",
            });
        }
        #[cfg(not(unix))]
        let _ = post_meta;

        // Keep `pre_file` alive across `verify_schema_version` so SQLite's initial file/WAL
        // access runs while the original inode is pinned, then re-verify non-symlink invariants.
        verify_schema_version(&conn)?;

        validate_parent_and_sidecars(path)?;
        let verified_meta = validate_regular_file_not_symlink(path)?;
        #[cfg(unix)]
        if unix_file_identity(&verified_meta) != expected_id {
            return Err(AdapterError::UnsafePath {
                reason: "database file changed concurrently while verifying schema",
            });
        }
        #[cfg(not(unix))]
        let _ = verified_meta;
        drop(pre_file);

        Ok(Self {
            conn,
            db_path: path.to_path_buf(),
            #[cfg(unix)]
            opened_identity: expected_id,
        })
    }

    fn verify_opened_identity(&self) -> Result<(), AdapterError> {
        let db_meta = validate_regular_file_not_symlink(&self.db_path)?;
        #[cfg(unix)]
        if unix_file_identity(&db_meta) != self.opened_identity {
            return Err(AdapterError::UnsafePath {
                reason: "database file was replaced after opening",
            });
        }
        #[cfg(not(unix))]
        let _ = db_meta;
        Ok(())
    }

    /// Reads the current `PRAGMA user_version` without modifying the database.
    pub fn schema_version(&self) -> Result<i32, AdapterError> {
        validate_parent_and_sidecars(&self.db_path)?;
        self.verify_opened_identity()?;
        Ok(self.conn.pragma_query_one(None, "user_version")?)
    }

    /// Captures a redacted read-only snapshot of active `mthop` peers and open questions. A session runs when its process exists and the machine has not
    /// restarted since the row was used, as `mthop` itself decides.
    pub fn snapshot(
        &self,
        now_ms: u64,
        redactor: &Redactor,
    ) -> Result<MthopSnapshot, AdapterError> {
        self.snapshot_with_liveness(
            now_ms,
            redactor,
            booted_at_ms(),
            termoth_pty::process_exists,
        )
    }

    /// The sessions a snapshot lists, with their real names.
    pub fn listed_sessions(&self) -> Result<Vec<MthopSessionRow>, AdapterError> {
        let limit = i64::try_from(MAX_MTHOP_PEERS).unwrap_or(256);
        self.session_rows(select_listed_sessions!(session_row_columns!()), [limit])
    }

    /// The listed sessions with what resuming them needs.
    pub fn resume_rows(&self) -> Result<Vec<MthopResumeRow>, AdapterError> {
        validate_parent_and_sidecars(&self.db_path)?;
        self.verify_opened_identity()?;
        // One transaction, so every session is read as listed.
        let tx = ReadTransactionGuard::begin_deferred(&self.conn)?;
        verify_schema_version(&self.conn)?;
        let sessions = self.listed_sessions()?;
        // A folder or account that is no text, or too long to be one, is left unread.
        let mut stmt = self.conn.prepare(
            "SELECT CASE WHEN typeof(cwd) = 'text' AND length(CAST(cwd AS BLOB)) <= ?2 \
             THEN cwd END, conversation IS NOT NULL AND conversation <> '', \
             CASE WHEN typeof(account) = 'text' AND length(CAST(account AS BLOB)) <= ?3 \
             THEN account END \
             FROM sessions WHERE name = ?1",
        )?;
        let mut rows = Vec::with_capacity(sessions.len());
        for session in sessions {
            let max_account = i64::try_from(MAX_PROTOCOL_TAG_BYTES).unwrap_or(128);
            let (folder, has_conversation, account) =
                stmt.query_row((&session.name, MAX_FOLDER_BYTES, max_account), |row| {
                    let text = |column| {
                        let value = row.get_ref(column)?;
                        Ok::<_, rusqlite::Error>(value.as_str().unwrap_or_default().to_owned())
                    };
                    Ok((text(0)?, row.get::<_, bool>(1)?, text(2)?))
                })?;
            rows.push(MthopResumeRow {
                session,
                folder,
                has_conversation,
                account,
            });
        }
        drop(stmt);
        tx.finish()?;
        Ok(rows)
    }

    /// The session with exactly this name, listed or not.
    pub fn session_named(&self, name: &str) -> Result<Option<MthopSessionRow>, AdapterError> {
        let rows = self.session_rows(
            concat!(
                "SELECT ",
                session_row_columns!(),
                " FROM sessions WHERE name = ?1"
            ),
            [name],
        )?;
        Ok(rows.into_iter().next())
    }

    /// The question with this message id; `None` when no message with it asks for a reply.
    pub fn question(
        &self,
        id: i64,
        redactor: &Redactor,
    ) -> Result<Option<MthopQuestion>, AdapterError> {
        validate_parent_and_sidecars(&self.db_path)?;
        self.verify_opened_identity()?;
        let mut stmt = self.conn.prepare(concat!(
            "SELECT m.sender, m.recipient, m.sent_at, m.reply_by IS NULL, ",
            question_answered!(),
            ", EXISTS (SELECT 1 FROM sessions AS s WHERE s.name = m.recipient AND ",
            question_listed!(),
            ") FROM messages AS m WHERE m.id = ?1 AND m.needs_reply = 1"
        ))?;
        let mut rows = stmt.query_map([id], |row| {
            let sender: String = row.get(0)?;
            let recipient: String = row.get(1)?;
            Ok(MthopQuestion {
                title: question_title(&sender, &recipient, redactor),
                sent_at_ms: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                closed: row.get(3)?,
                answered: row.get(4)?,
                listed: row.get(5)?,
            })
        })?;
        Ok(rows.next().transpose()?)
    }

    fn session_rows(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<MthopSessionRow>, AdapterError> {
        validate_parent_and_sidecars(&self.db_path)?;
        self.verify_opened_identity()?;
        let booted_at_ms = booted_at_ms();
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params, |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        let mut sessions = Vec::new();
        for row in rows {
            let (name, pid, used_at, pending) = row?;
            let status = derive_peer_status(
                pid,
                None,
                used_at,
                None,
                booted_at_ms,
                &termoth_pty::process_exists,
            );
            sessions.push(MthopSessionRow {
                key: SESSION_KEY_SEED.hash_one(&name),
                used_at_ms: u64::try_from(used_at).unwrap_or(0),
                pending_messages: u32::try_from(pending).unwrap_or(u32::MAX),
                open: status != MthopPeerStatus::Offline,
                name,
            });
        }
        Ok(sessions)
    }

    /// Captures a redacted read-only snapshot using a caller-provided boot time and OS process
    /// liveness predicate for `sessions.pid` and `sessions.listener_pid`.
    pub fn snapshot_with_liveness<F>(
        &self,
        now_ms: u64,
        redactor: &Redactor,
        booted_at_ms: u64,
        is_pid_alive: F,
    ) -> Result<MthopSnapshot, AdapterError>
    where
        F: Fn(u32) -> bool,
    {
        validate_parent_and_sidecars(&self.db_path)?;
        self.verify_opened_identity()?;

        let tx = ReadTransactionGuard::begin_deferred(&self.conn)?;
        verify_schema_version(&self.conn)?;

        let pending_counts = query_pending_counts(&self.conn)?;
        let needs_reply_counts = query_open_reply_counts(&self.conn)?;
        let (peers, sessions) = query_peers(
            &self.conn,
            redactor,
            &pending_counts,
            &needs_reply_counts,
            booted_at_ms,
            &is_pid_alive,
        )?;
        let pending_asks = query_open_reply_asks(&self.conn, now_ms, redactor)?;
        tx.finish()?;

        Ok(MthopSnapshot {
            captured_at_ms: now_ms,
            peers,
            sessions,
            pending_asks,
        })
    }
}

struct ReadTransactionGuard<'conn> {
    conn: &'conn Connection,
    active: bool,
}

impl<'conn> ReadTransactionGuard<'conn> {
    fn begin_deferred(conn: &'conn Connection) -> Result<Self, AdapterError> {
        conn.execute_batch("BEGIN DEFERRED")?;
        Ok(Self { conn, active: true })
    }

    fn finish(mut self) -> Result<(), AdapterError> {
        self.active = false;
        self.conn.execute_batch("ROLLBACK")?;
        Ok(())
    }
}

impl Drop for ReadTransactionGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

fn validate_parent_and_sidecars(path: &Path) -> Result<(), AdapterError> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(AdapterError::UnsafePath {
            reason: "database path must have a parent directory",
        });
    };
    let _parent_meta = validate_real_dir_not_symlink(parent)?;

    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = sidecar_path(path, suffix);
        match validate_regular_file_not_symlink(&sidecar) {
            Ok(_) => {}
            Err(AdapterError::Io(err)) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// The bus state a failed open or snapshot stands for; carries no path or error text.
pub fn mthop_bus_state(err: &AdapterError) -> MthopBusState {
    match err {
        AdapterError::Io(err) if err.kind() == ErrorKind::NotFound => MthopBusState::NotFound,
        &AdapterError::UnsupportedSchemaVersion { found, expected } => {
            MthopBusState::UnsupportedVersion { found, expected }
        }
        _ => MthopBusState::Unreadable,
    }
}

fn verify_schema_version(conn: &Connection) -> Result<(), AdapterError> {
    let found: i32 = conn.pragma_query_one(None, "user_version")?;
    if found != MTHOP_SCHEMA_VERSION {
        return Err(AdapterError::UnsupportedSchemaVersion {
            found,
            expected: MTHOP_SCHEMA_VERSION,
        });
    }
    Ok(())
}

fn ends_with_ignore_ascii_case(haystack: &str, suffix: &str) -> bool {
    haystack
        .len()
        .checked_sub(suffix.len())
        .and_then(|start| haystack.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

fn is_skipped_peer_name(name: &str) -> bool {
    ends_with_ignore_ascii_case(name, FORGOTTEN_SUFFIX) || RESERVED_NAMES.contains(&name)
}

fn derive_peer_status<F>(
    pid: i64,
    listener_pid: Option<i64>,
    used_at: i64,
    limit_text: Option<&str>,
    booted_at_ms: u64,
    is_pid_alive: &F,
) -> MthopPeerStatus
where
    F: Fn(u32) -> bool,
{
    let alive = u32::try_from(pid)
        .ok()
        .is_some_and(|p| p > 0 && is_pid_alive(p));
    // A pid noted before a restart may belong to anything by now.
    let since_boot = u64::try_from(used_at)
        .is_ok_and(|used| used > 0 && used >= booted_at_ms.saturating_sub(REBOOT_TOLERANCE_MS));
    if !alive || !since_boot {
        return MthopPeerStatus::Offline;
    }
    if limit_text.is_some_and(|text| !text.trim().is_empty()) {
        return MthopPeerStatus::Limited;
    }
    let listening = listener_pid
        .and_then(|lp| u32::try_from(lp).ok())
        .is_some_and(|lp| lp > 0 && is_pid_alive(lp));
    if listening {
        MthopPeerStatus::Listening
    } else {
        MthopPeerStatus::Online
    }
}

fn query_pending_counts(conn: &Connection) -> Result<HashMap<String, u32>, AdapterError> {
    let mut stmt = conn.prepare(
        "SELECT m.recipient, COUNT(*) AS total \
         FROM messages AS m \
         INNER JOIN sessions AS s ON s.name = m.recipient \
         WHERE m.delivered_at IS NULL \
           AND LOWER(s.name) NOT LIKE '% (forgotten)' \
           AND s.name NOT IN ('cli', 'mthop', 'all') \
         GROUP BY m.recipient \
         ORDER BY m.recipient ASC \
         LIMIT ?1",
    )?;
    let rows = stmt.query_map([MAX_AGGREGATE_RECIPIENT_ROWS], |row| {
        let recipient: String = row.get(0)?;
        let total: i64 = row.get(1)?;
        Ok((recipient, u32::try_from(total).unwrap_or(u32::MAX)))
    })?;

    let mut counts = HashMap::new();
    for entry in rows {
        let (recipient, total) = entry?;
        counts.insert(recipient, total);
    }
    Ok(counts)
}

fn query_open_reply_counts(conn: &Connection) -> Result<HashMap<String, u32>, AdapterError> {
    let mut stmt = conn.prepare(concat!(
        "SELECT m.recipient, COUNT(*) AS total ",
        from_open_questions!(),
        " GROUP BY m.recipient \
         ORDER BY m.recipient ASC \
         LIMIT ?1"
    ))?;
    let rows = stmt.query_map([MAX_AGGREGATE_RECIPIENT_ROWS], |row| {
        let recipient: String = row.get(0)?;
        let total: i64 = row.get(1)?;
        Ok((recipient, u32::try_from(total).unwrap_or(u32::MAX)))
    })?;

    let mut counts = HashMap::new();
    for entry in rows {
        let (recipient, total) = entry?;
        counts.insert(recipient, total);
    }
    Ok(counts)
}

fn query_peers<F>(
    conn: &Connection,
    redactor: &Redactor,
    pending_counts: &HashMap<String, u32>,
    needs_reply_counts: &HashMap<String, u32>,
    booted_at_ms: u64,
    is_pid_alive: &F,
) -> Result<(Vec<MthopPeerSummary>, Vec<MthopSession>), AdapterError>
where
    F: Fn(u32) -> bool,
{
    let limit = i64::try_from(MAX_MTHOP_PEERS).unwrap_or(256);
    let mut stmt = conn.prepare(select_listed_sessions!(
        "name, agent, pid, listener_pid, used_at, limit_text"
    ))?;
    let rows = stmt.query_map([limit], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    })?;

    let mut peers = Vec::new();
    let mut sessions = Vec::new();
    for entry in rows {
        if peers.len() >= MAX_MTHOP_PEERS {
            break;
        }
        let (raw_name, raw_agent, pid, listener_pid, used_at, limit_text) = entry?;
        if is_skipped_peer_name(&raw_name) {
            continue;
        }

        let status = derive_peer_status(
            pid,
            listener_pid,
            used_at,
            limit_text.as_deref(),
            booted_at_ms,
            is_pid_alive,
        );
        let pending_messages = pending_counts.get(&raw_name).copied().unwrap_or(0);
        let needs_reply_count = needs_reply_counts.get(&raw_name).copied().unwrap_or(0);
        let last_used_at_ms = u64::try_from(used_at).unwrap_or(0);

        let name = redact_single_line(&raw_name, redactor, MAX_PROTOCOL_TAG_BYTES);
        let agent = raw_agent
            .as_deref()
            .map(|value| redact_single_line(value, redactor, MAX_PROTOCOL_TAG_BYTES))
            .filter(|value| !value.is_empty());

        sessions.push(MthopSession {
            key: SESSION_KEY_SEED.hash_one(&raw_name),
            pid: u32::try_from(pid)
                .ok()
                .filter(|_| status != MthopPeerStatus::Offline),
        });
        peers.push(MthopPeerSummary {
            name,
            agent,
            status,
            pending_messages,
            needs_reply_count,
            last_used_at_ms,
        });
    }

    Ok((peers, sessions))
}

fn query_open_reply_asks(
    conn: &Connection,
    now_ms: u64,
    redactor: &Redactor,
) -> Result<Vec<PendingAskSummary>, AdapterError> {
    let now_i64 = i64::try_from(now_ms).unwrap_or(i64::MAX);
    let limit = i64::try_from(MAX_PENDING_ASKS).unwrap_or(256);
    // The earliest `reply_by` first, which puts the overdue questions at the top.
    let mut stmt = conn.prepare(concat!(
        "SELECT m.id, m.sender, m.recipient, m.body, m.sent_at, m.reply_by ",
        from_open_questions!(),
        " ORDER BY m.reply_by ASC, m.sent_at ASC, m.id ASC \
         LIMIT ?1"
    ))?;
    let rows = stmt.query_map([limit], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;

    let mut asks = Vec::new();
    for entry in rows {
        let (id, raw_sender, raw_recipient, raw_body, sent_at, reply_by) = entry?;
        let title = question_title(&raw_sender, &raw_recipient, redactor);
        let detail = redact_text_bounded(&raw_body, redactor, MAX_PROTOCOL_TEXT_BYTES);

        let risk_level = if reply_by < now_i64 {
            ApprovalRiskLevel::Elevated
        } else {
            ApprovalRiskLevel::Normal
        };

        asks.push(PendingAskSummary {
            ask_id: format!("{ASK_ID_PREFIX}{id}"),
            priority: PendingAskPriority::P2Reply,
            source: PendingAskSource::MthopMessage,
            pane_id: None,
            approval_id: None,
            payload_sha256: None,
            title,
            detail,
            risk_level,
            created_at_ms: u64::try_from(sent_at).unwrap_or(0),
        });
    }

    Ok(asks)
}

/// Coalesced wakeup signal emitted by [`MthopWalWatcher`] when `bus.db` or `bus.db-wal` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MthopWatchSignal {
    Changed,
    RescanNeeded,
}

/// Lightweight coalesced filesystem watcher for `bus.db` and its SQLite WAL sidecars.
///
/// Uses a bounded capacity-1 signal channel directly inside the OS watcher callback so
/// bursts of WAL writes coalesce without spawning extra background threads. Dropping
/// [`MthopWalWatcher`] tears down the OS watcher and releases all handles cleanly.
pub struct MthopWalWatcher {
    watcher: Option<RecommendedWatcher>,
    shutdown: Arc<AtomicBool>,
}

impl fmt::Debug for MthopWalWatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MthopWalWatcher")
            .field("active", &self.watcher.is_some())
            .finish_non_exhaustive()
    }
}

impl MthopWalWatcher {
    /// Starts watching the parent directory of `db_path` (non-recursively) for changes to
    /// `bus.db` and its SQLite WAL/SHM/journal sidecar files.
    pub fn watch(
        db_path: impl AsRef<Path>,
    ) -> Result<(Self, Receiver<MthopWatchSignal>), AdapterError> {
        let db_path = db_path.as_ref();
        validate_absolute_local_path(db_path)?;
        let Some(parent) = db_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(AdapterError::UnsafePath {
                reason: "database path must have a parent directory",
            });
        };
        let _parent_meta = validate_real_dir_not_symlink(parent)?;

        let Some(base_name) = db_path.file_name() else {
            return Err(AdapterError::UnsafePath {
                reason: "database path must include a file name",
            });
        };
        let watched_names = build_watched_filenames(base_name);

        let (tx, rx) = mpsc::sync_channel::<MthopWatchSignal>(1);
        let shutdown = Arc::new(AtomicBool::new(false));
        let cb_shutdown = Arc::clone(&shutdown);

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if cb_shutdown.load(Ordering::Acquire) {
                return;
            }
            let signal = match res {
                Ok(event) => {
                    if matches!(event.kind, EventKind::Access(_)) {
                        return;
                    }
                    if event.paths.is_empty() {
                        MthopWatchSignal::RescanNeeded
                    } else if event.paths.iter().any(|path| {
                        path.file_name()
                            .is_some_and(|name| watched_names.iter().any(|w| w.as_os_str() == name))
                    }) {
                        MthopWatchSignal::Changed
                    } else {
                        return;
                    }
                }
                Err(err) => {
                    let error_kind = format_notify_error_kind(&err.kind);
                    warn!(error_kind = %error_kind, "mthop WAL filesystem watcher error");
                    MthopWatchSignal::RescanNeeded
                }
            };
            match tx.try_send(signal) {
                Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
            }
        })?;

        watcher.watch(parent, RecursiveMode::NonRecursive)?;

        Ok((
            Self {
                watcher: Some(watcher),
                shutdown,
            },
            rx,
        ))
    }
}

impl Drop for MthopWalWatcher {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.watcher.take();
    }
}

fn build_watched_filenames(base_name: &std::ffi::OsStr) -> [OsString; 4] {
    let mut wal = base_name.to_os_string();
    wal.push("-wal");
    let mut shm = base_name.to_os_string();
    shm.push("-shm");
    let mut journal = base_name.to_os_string();
    journal.push("-journal");
    [base_name.to_os_string(), wal, shm, journal]
}
