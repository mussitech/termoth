#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::json;
use termoth_adapters::{
    AdapterError, AdapterSignalCapability, AgentKind, AgentTranscriptAdapter, AgyAdapter,
    ClaudeAdapter, CodexAdapter, MAX_HOOK_TIMEOUT_MS, MAX_JSONL_LINE_BYTES, MAX_MARKDOWN_BYTES,
    MAX_PACK_ASKS, MAX_PACK_BYTES, MTHOP_SCHEMA_VERSION, MthopBridge, MthopWalWatcher,
    WatchFileKind, load_packs_from_dir, load_workflow_pack_file, mthop_bus_state,
    parse_decision_entries, parse_decisions_markdown, parse_work_state_markdown,
    parse_workflow_pack, read_decisions_file, read_work_state_file, scan_packs,
};
use termoth_protocol::{
    ApprovalRiskLevel, MAX_PROTOCOL_TEXT_BYTES, MthopBusState, MthopPeerStatus, PendingAskPriority,
    PendingAskSource, TimelineActor, TimelineDiffOrigin,
};
use termoth_redact::{CustomRule, Redactor};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "termoth-adapters-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Exact `mthop@0.1.7` (`user_version = 5`) DDL migrations.
const MTHOP_V5_DDL: &str = r#"
CREATE TABLE sessions (
    name TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    cwd TEXT NOT NULL,
    pid INTEGER NOT NULL,
    listener_pid INTEGER
) STRICT;
CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sender TEXT NOT NULL,
    recipient TEXT NOT NULL,
    body TEXT NOT NULL,
    sent_at INTEGER NOT NULL,
    delivered_at INTEGER
) STRICT;
CREATE INDEX messages_pending ON messages (recipient) WHERE delivered_at IS NULL;
CREATE INDEX messages_sent ON messages (sent_at);

ALTER TABLE messages ADD COLUMN needs_reply INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN reply_to INTEGER;

ALTER TABLE sessions ADD COLUMN agent TEXT;
ALTER TABLE sessions ADD COLUMN conversation TEXT;
ALTER TABLE sessions ADD COLUMN transcript TEXT;
ALTER TABLE messages ADD COLUMN reply_by INTEGER;
CREATE INDEX messages_questions ON messages (sender) WHERE reply_by IS NOT NULL;
CREATE INDEX messages_replies ON messages (reply_to) WHERE reply_to IS NOT NULL;

ALTER TABLE sessions ADD COLUMN used_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN last_text TEXT;

ALTER TABLE sessions ADD COLUMN limit_text TEXT;
PRAGMA user_version = 5;
"#;

#[test]
fn mthop_session_runs_only_with_a_live_process_used_since_boot() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new("mthop-alive")?;
    let db_path = tmp.path().join("bus.db");
    let now_ms = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    let live = i64::from(std::process::id());
    // No OS hands out this id.
    let dead = i64::from(i32::MAX);
    {
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(MTHOP_V5_DDL)?;
        for (name, pid, used_at) in [
            ("dead", dead, now_ms),
            ("live", live, now_ms),
            ("rebooted", live, 1),
        ] {
            conn.execute(
                "INSERT INTO sessions (name, account, cwd, pid, used_at) \
                 VALUES (?1, 'acct', '/workspace', ?2, ?3)",
                rusqlite::params![name, pid, used_at],
            )?;
        }
    }

    let snapshot = MthopBridge::open(&db_path)?.snapshot(0, &Redactor::new()?)?;
    let statuses: Vec<MthopPeerStatus> = snapshot.peers.iter().map(|peer| peer.status).collect();
    assert_eq!(
        statuses,
        [
            MthopPeerStatus::Offline,
            MthopPeerStatus::Online,
            MthopPeerStatus::Offline,
        ]
    );
    Ok(())
}

#[test]
fn mthop_v5_read_only_zero_breakage_and_schema_guard_contract() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new("mthop")?;
    let db_path = tmp.path().join("bus.db");
    let redactor = Redactor::new()?;

    // Build synthetic token dynamically so no scanner confuses fixture data with live credentials.
    let synthetic_gh = ["gh", "p_", "0123456789abcdefghij0123456789abcdef"].concat();

    {
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(MTHOP_V5_DDL)?;

        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "alpha",
                "acct-a",
                "/workspace/a",
                1001_i64,
                Some(1002_i64),
                Some("claude"),
                1_767_158_400_000_i64,
                Option::<String>::None
            ],
        )?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "beta",
                "acct-b",
                "/workspace/b",
                1003_i64,
                Option::<i64>::None,
                Some("codex"),
                1_767_158_450_000_i64,
                Option::<String>::None
            ],
        )?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "gamma",
                "acct-c",
                "/workspace/c",
                1004_i64,
                Option::<i64>::None,
                Some("claude"),
                1_767_158_460_000_i64,
                Some("Usage limit reached")
            ],
        )?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "delta",
                "acct-d",
                "/workspace/d",
                0_i64,
                Option::<i64>::None,
                Some("agy"),
                1_767_158_410_000_i64,
                Option::<String>::None
            ],
        )?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "epsilon",
                "acct-e",
                "/workspace/e",
                1005_i64,
                Option::<i64>::None,
                Some("codex"),
                0_i64,
                Option::<String>::None
            ],
        )?;
        // Forgotten (including uppercase suffix) and reserved rows must be skipped cleanly.
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "old-peer (forgotten)",
                "acct-z",
                "/workspace/z",
                0_i64,
                Option::<i64>::None,
                Option::<String>::None,
                0_i64,
                Option::<String>::None
            ],
        )?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "older-peer (FORGOTTEN)",
                "acct-z2",
                "/workspace/z2",
                1007_i64,
                Option::<i64>::None,
                Some("claude"),
                1_767_158_400_000_i64,
                Option::<String>::None
            ],
        )?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                "cli",
                "acct-cli",
                "/workspace",
                1006_i64,
                Option::<i64>::None,
                Option::<String>::None,
                1_767_158_400_000_i64,
                Option::<String>::None
            ],
        )?;

        // Open unanswered needs_reply=1 message carrying a synthetic secret (overdue at now_ms).
        conn.execute(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES (?1, ?2, ?3, ?4, ?5, 1, NULL, ?6)",
            rusqlite::params![
                "alpha",
                "beta",
                format!("Please review token={synthetic_gh} before merge"),
                1_767_158_480_000_i64,
                Option::<i64>::None,
                Some(1_767_158_500_000_i64)
            ],
        )?;
        // Answered question: must NOT show up as an open P2Reply ask.
        conn.execute(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES ('beta', 'alpha', 'Ready to release?', 1767158470000, 1767158471000, 1, NULL, 1767158900000)",
            [],
        )?;
        conn.execute(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES ('alpha', 'beta', 'Yes, approved.', 1767158475000, 1767158476000, 0, 2, NULL)",
            [],
        )?;
        // Undelivered regular message without needs_reply.
        conn.execute(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES ('alpha', 'gamma', 'FYI update', 1767158490000, NULL, 0, NULL, NULL)",
            [],
        )?;
        // Unanswered asks targeting uppercase-forgotten or reserved recipients must be excluded.
        conn.execute(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES ('alpha', 'older-peer (FORGOTTEN)', 'Stale ask', 1767158491000, NULL, 1, NULL, 1767158900000)",
            [],
        )?;
        conn.execute(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES ('alpha', 'cli', 'Reserved ask', 1767158492000, NULL, 1, NULL, 1767158900000)",
            [],
        )?;
    }

    let bytes_before = fs::read(&db_path)?;
    let mtime_before = fs::metadata(&db_path)?.modified()?;

    let bridge = MthopBridge::open(&db_path)?;
    assert_eq!(bridge.schema_version()?, MTHOP_SCHEMA_VERSION);
    let bridge_dbg = format!("{bridge:?}");
    assert!(!bridge_dbg.contains("bus.db"));

    let snapshot = bridge.snapshot_with_liveness(1_767_158_600_000, &redactor, 0, |_| true)?;
    assert_eq!(snapshot.peers.len(), 5);

    let find_peer = |name: &str| {
        snapshot
            .peers
            .iter()
            .find(|p| p.name == name)
            .ok_or_else(|| format!("missing peer {name}"))
    };

    let alpha = find_peer("alpha")?;
    assert_eq!(alpha.status, MthopPeerStatus::Listening);
    assert_eq!(alpha.pending_messages, 0);
    assert_eq!(alpha.needs_reply_count, 0);

    let beta = find_peer("beta")?;
    assert_eq!(beta.status, MthopPeerStatus::Online);
    assert_eq!(beta.pending_messages, 1);
    assert_eq!(beta.needs_reply_count, 1);

    let gamma = find_peer("gamma")?;
    assert_eq!(gamma.status, MthopPeerStatus::Limited);
    assert_eq!(gamma.pending_messages, 1);
    assert_eq!(gamma.needs_reply_count, 0);

    let delta = find_peer("delta")?;
    assert_eq!(delta.status, MthopPeerStatus::Offline);

    let epsilon = find_peer("epsilon")?;
    assert_eq!(epsilon.status, MthopPeerStatus::Offline);

    // Caller-supplied liveness predicate marks dead PIDs offline.
    let liveness_snap =
        bridge.snapshot_with_liveness(1_767_158_600_000, &redactor, 0, |pid| pid != 1003)?;
    let beta_dead = liveness_snap
        .peers
        .iter()
        .find(|p| p.name == "beta")
        .ok_or("missing beta peer")?;
    assert_eq!(beta_dead.status, MthopPeerStatus::Offline);

    // Unanswered needs_reply=1 projected as P2Reply / MthopMessage with redaction.
    assert_eq!(snapshot.pending_asks.len(), 1);
    let ask = snapshot
        .pending_asks
        .first()
        .ok_or("expected one pending ask")?;
    assert_eq!(ask.ask_id, "mthop-msg-1");
    assert_eq!(ask.priority, PendingAskPriority::P2Reply);
    assert_eq!(ask.source, PendingAskSource::MthopMessage);
    assert_eq!(ask.risk_level, ApprovalRiskLevel::Elevated);
    assert!(ask.detail.contains("[REDACTED:"));
    assert!(!ask.detail.contains(&synthetic_gh));

    let snap_dbg = format!("{snapshot:?}");
    let ask_dbg = format!("{ask:?}");
    assert!(!snap_dbg.contains(&synthetic_gh));
    assert!(!ask_dbg.contains(&synthetic_gh));
    assert!(!ask_dbg.contains("Please review"));

    drop(bridge);

    // Zero-breakage proof: exact file bytes, mtime, and PRAGMA user_version are untouched.
    assert_eq!(fs::read(&db_path)?, bytes_before);
    assert_eq!(fs::metadata(&db_path)?.modified()?, mtime_before);
    let verify_conn = Connection::open(&db_path)?;
    let version_after: i32 = verify_conn.pragma_query_one(None, "user_version")?;
    assert_eq!(version_after, 5);
    drop(verify_conn);

    // WAL watcher starts and drops cleanly without leaking threads or handles.
    let (watcher, _rx) = MthopWalWatcher::watch(&db_path)?;
    let watcher_dbg = format!("{watcher:?}");
    assert!(!watcher_dbg.contains("bus.db"));
    drop(watcher);

    // Relative and traversal paths rejected fail-closed.
    assert!(matches!(
        MthopBridge::open(Path::new("relative/bus.db")),
        Err(AdapterError::UnsafePath { .. })
    ));
    let traversal_db = tmp.path().join("nested").join("..").join("bus.db");
    assert!(matches!(
        MthopBridge::open(&traversal_db),
        Err(AdapterError::UnsafePath { .. })
    ));

    // Watcher and SQLite error conversions strip attached local filesystem paths.
    let notify_err =
        notify::Error::path_not_found().add_path(PathBuf::from("/private-watch-dir/bus.db"));
    let watch_err = AdapterError::from(notify_err);
    assert!(!format!("{watch_err}").contains("private-watch-dir"));
    assert!(!format!("{watch_err:?}").contains("private-watch-dir"));

    let sqlite_err = AdapterError::from(rusqlite::Error::InvalidPath(PathBuf::from(
        "/private-db-dir/bus.db",
    )));
    assert!(!format!("{sqlite_err}").contains("private-db-dir"));
    assert!(!format!("{sqlite_err:?}").contains("private-db-dir"));

    let secret_token = ["AK", "IA", "0123456789ABCDEF"].concat();
    let sqlite_failure = AdapterError::from(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
        Some(format!(
            "unable to open /secret/path/bus.db with {secret_token}"
        )),
    ));
    assert!(!format!("{sqlite_failure}").contains("/secret/path"));
    assert!(!format!("{sqlite_failure}").contains(&secret_token));
    assert!(!format!("{sqlite_failure:?}").contains("/secret/path"));
    assert!(!format!("{sqlite_failure:?}").contains(&secret_token));

    let sqlite_input_err = AdapterError::from(rusqlite::Error::SqlInputError {
        error: rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
        msg: format!("near {secret_token}"),
        sql: format!("SELECT '{secret_token}' FROM /secret/path"),
        offset: 0,
    });
    assert!(!format!("{sqlite_input_err}").contains("/secret/path"));
    assert!(!format!("{sqlite_input_err}").contains(&secret_token));
    assert!(!format!("{sqlite_input_err:?}").contains("/secret/path"));
    assert!(!format!("{sqlite_input_err:?}").contains(&secret_token));

    // Newer (v6) and older (v4) schema versions fail cleanly with UnsupportedSchemaVersion and zero writes.
    for (label, version) in [("v6", 6_i32), ("v4", 4_i32)] {
        let other_path = tmp.path().join(format!("bus-{label}.db"));
        {
            let conn = Connection::open(&other_path)?;
            conn.pragma_update(None, "user_version", version)?;
        }
        let other_bytes_before = fs::read(&other_path)?;
        let other_mtime_before = fs::metadata(&other_path)?.modified()?;

        let err = MthopBridge::open(&other_path);
        assert!(matches!(
            err,
            Err(AdapterError::UnsupportedSchemaVersion { found, expected: 5 }) if found == version
        ));
        assert_eq!(
            err.as_ref().map_err(mthop_bus_state).err(),
            Some(MthopBusState::UnsupportedVersion {
                found: version,
                expected: 5
            })
        );
        assert_eq!(fs::read(&other_path)?, other_bytes_before);
        assert_eq!(fs::metadata(&other_path)?.modified()?, other_mtime_before);
    }

    #[cfg(unix)]
    {
        let link_path = tmp.path().join("bus-link.db");
        std::os::unix::fs::symlink(&db_path, &link_path)?;
        assert!(matches!(
            MthopBridge::open(&link_path),
            Err(AdapterError::UnsafePath { .. })
        ));
        assert_eq!(
            MthopBridge::open(&link_path)
                .map_err(|err| mthop_bus_state(&err))
                .err(),
            Some(MthopBusState::Unreadable)
        );
    }
    for missing in ["absent.db", "absent/bus.db"] {
        assert_eq!(
            MthopBridge::open(tmp.path().join(missing))
                .map_err(|err| mthop_bus_state(&err))
                .err(),
            Some(MthopBusState::NotFound)
        );
    }

    Ok(())
}

#[test]
fn mthop_wal_mode_reply_matching_and_sidecar_guards() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new("mthop-wal")?;
    let db_path = tmp.path().join("bus.db");
    let redactor = Redactor::new()?;

    let writer = Connection::open(&db_path)?;
    let journal_mode: String =
        writer.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    assert!(journal_mode.eq_ignore_ascii_case("wal"));
    writer.execute_batch(MTHOP_V5_DDL)?;

    for (name, pid) in [("alpha", 2001_i64), ("beta", 2002_i64), ("gamma", 2003_i64)] {
        writer.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES (?1, 'acct', '/workspace', ?2, NULL, 'claude', 1767158400000, NULL)",
            rusqlite::params![name, pid],
        )?;
    }

    // Ask 1: earlier sent_at, future reply_by, followed ONLY by a notice of the bus.
    writer.execute(
        "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
         VALUES ('alpha', 'beta', 'Needs beta reply', 1767158400000, NULL, 1, NULL, 1767158900000)",
        [],
    )?;
    writer.execute(
        "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
         VALUES ('mthop', 'alpha', 'Notice of the bus', 1767158410000, 1767158411000, 0, 1, NULL)",
        [],
    )?;
    // Ask 2: later sent_at, already overdue reply_by at now_ms -> must sort first.
    writer.execute(
        "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
         VALUES ('alpha', 'gamma', 'Overdue ask', 1767158450000, NULL, 1, NULL, 1767158500000)",
        [],
    )?;

    // Ask 4 is open, ask 5 was closed without an answer (no reply_by), ask 6 is answered by 7.
    writer.execute_batch(
        "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) VALUES \
         ('alpha', 'beta', 'Open ask', 1767158460000, NULL, 1, NULL, 1767158950000), \
         ('alpha', 'beta', 'Closed ask', 1767158461000, 1767158462000, 1, NULL, NULL), \
         ('alpha', 'beta', 'Answered ask', 1767158463000, 1767158464000, 1, NULL, 1767158960000), \
         ('beta', 'alpha', 'Answer', 1767158465000, 1767158466000, 0, 6, NULL)",
    )?;

    let bridge = MthopBridge::open(&db_path)?;
    let now_ms = 1_767_158_600_000_u64;
    let snap = bridge.snapshot(now_ms, &redactor)?;
    let listed: Vec<_> = snap
        .pending_asks
        .iter()
        .map(|ask| (ask.ask_id.as_str(), ask.risk_level))
        .collect();
    assert_eq!(
        listed,
        [
            ("mthop-msg-3", ApprovalRiskLevel::Elevated),
            ("mthop-msg-1", ApprovalRiskLevel::Normal),
            ("mthop-msg-4", ApprovalRiskLevel::Normal),
        ]
    );
    let counts: Vec<_> = snap
        .peers
        .iter()
        .map(|peer| (peer.name.as_str(), peer.needs_reply_count))
        .collect();
    assert_eq!(counts, [("alpha", 0), ("beta", 2), ("gamma", 1)]);

    // Once recipient `beta` itself replies, Ask 1 is answered and disappears on the next WAL snapshot.
    writer.execute(
        "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
         VALUES ('beta', 'alpha', 'Confirmed by beta', 1767158550000, 1767158551000, 0, 1, NULL)",
        [],
    )?;
    let after_reply = bridge.snapshot(now_ms, &redactor)?;
    assert_eq!(after_reply.pending_asks.len(), 2);
    assert_eq!(after_reply.pending_asks[0].ask_id, "mthop-msg-3");
    assert_eq!(after_reply.pending_asks[1].ask_id, "mthop-msg-4");
    let beta_after = after_reply
        .peers
        .iter()
        .find(|p| p.name == "beta")
        .ok_or("missing beta peer after reply")?;
    assert_eq!(beta_after.needs_reply_count, 1);

    drop(bridge);
    drop(writer);

    // >1024 departed recipients (not in sessions) must never starve live peers out of LIMIT 1024.
    let starve_db = tmp.path().join("bus-starve.db");
    {
        let conn = Connection::open(&starve_db)?;
        conn.execute_batch(MTHOP_V5_DDL)?;
        conn.execute_batch("BEGIN")?;
        conn.execute(
            "INSERT INTO sessions (name, account, cwd, pid, listener_pid, agent, used_at, limit_text) \
             VALUES ('zeta', 'acct', '/workspace', 3001, NULL, 'claude', 1767158400000, NULL)",
            [],
        )?;
        let mut stmt = conn.prepare(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES ('alpha', ?1, 'stale', 1767158400000, NULL, 1, NULL, 1767158900000)",
        )?;
        for idx in 0..1030_u32 {
            stmt.execute([format!("0000-departed-{idx:04}")])?;
        }
        drop(stmt);
        conn.execute(
            "INSERT INTO messages (sender, recipient, body, sent_at, delivered_at, needs_reply, reply_to, reply_by) \
             VALUES ('alpha', 'zeta', 'live ask', 1767158400000, NULL, 1, NULL, 1767158900000)",
            [],
        )?;
        conn.execute_batch("COMMIT")?;
    }
    let starve_bridge = MthopBridge::open(&starve_db)?;
    let starve_snap = starve_bridge.snapshot(now_ms, &redactor)?;
    let zeta = starve_snap
        .peers
        .iter()
        .find(|p| p.name == "zeta")
        .ok_or("missing zeta peer")?;
    assert_eq!(zeta.pending_messages, 1);
    assert_eq!(zeta.needs_reply_count, 1);
    assert_eq!(starve_snap.pending_asks.len(), 1);
    assert_eq!(starve_snap.pending_asks[0].title, "alpha -> zeta");

    #[cfg(unix)]
    {
        // Atomic rename replacement of bus.db after open must fail closed on schema_version and snapshot.
        let replacement_db = tmp.path().join("bus-replacement.db");
        {
            let conn = Connection::open(&replacement_db)?;
            conn.execute_batch(MTHOP_V5_DDL)?;
        }
        fs::rename(&replacement_db, &starve_db)?;
        assert!(matches!(
            starve_bridge.schema_version(),
            Err(AdapterError::UnsafePath { .. })
        ));
        assert!(matches!(
            starve_bridge.snapshot(now_ms, &redactor),
            Err(AdapterError::UnsafePath { .. })
        ));

        let sidecar_db = tmp.path().join("bus-sidecar.db");
        {
            let conn = Connection::open(&sidecar_db)?;
            conn.execute_batch(MTHOP_V5_DDL)?;
        }
        let target = tmp.path().join("outside-wal");
        fs::write(&target, b"decoy")?;
        let bad_wal = tmp.path().join("bus-sidecar.db-wal");

        // Open before sidecar appears, then verify schema_version and snapshot re-check sidecars.
        let opened_before_wal = MthopBridge::open(&sidecar_db)?;
        std::os::unix::fs::symlink(&target, &bad_wal)?;
        assert!(matches!(
            opened_before_wal.schema_version(),
            Err(AdapterError::UnsafePath { .. })
        ));
        assert!(matches!(
            opened_before_wal.snapshot(now_ms, &redactor),
            Err(AdapterError::UnsafePath { .. })
        ));
        drop(opened_before_wal);

        assert!(matches!(
            MthopBridge::open(&sidecar_db),
            Err(AdapterError::UnsafePath { .. })
        ));
    }
    drop(starve_bridge);

    Ok(())
}

#[test]
fn builtin_agent_adapters_parse_redact_and_handle_malformed_inputs() -> Result<(), Box<dyn Error>> {
    let redactor = Redactor::new()?;
    let aws_secret = ["AK", "IA", "0123456789ABCDEF"].concat();
    let anthropic_secret = ["sk-", "ant-", "api03-abcdefghijklmnopqrstuvwx"].concat();
    let bearer_secret = "opaqueAdapterBearerSecret99";

    // 1. ClaudeAdapter (FullHooks).
    let claude = ClaudeAdapter;
    assert_eq!(claude.kind(), AgentKind::Claude);
    assert_eq!(claude.capabilities(), AdapterSignalCapability::FullHooks);

    let claude_tool_line = serde_json::to_string(&json!({
        "type": "assistant",
        "uuid": "rec-claude-1",
        "timestamp": "2026-12-31T17:44:49.250Z",
        "message": {
            "content": [
                {
                    "type": "tool_use",
                    "name": "Edit",
                    "input": {
                        "file_path": "/workspace/src/main.rs",
                        "description": format!("Apply fix using {aws_secret}")
                    }
                }
            ]
        }
    }))?;
    let rec = claude
        .parse_jsonl_line(&claude_tool_line, &redactor)
        .ok_or("expected Claude tool_use record")?;
    assert_eq!(rec.actor, TimelineActor::Claude);
    assert_eq!(rec.kind, "tool_use");
    assert_eq!(rec.tool_name.as_deref(), Some("Edit"));
    assert_eq!(rec.file_path.as_deref(), Some("/workspace/src/main.rs"));
    assert_eq!(rec.diff_origin, Some(TimelineDiffOrigin::ToolExact));
    assert!(rec.timestamp_ms > 1_700_000_000_000);
    assert!(rec.summary.contains("[REDACTED:aws_key:"));
    assert!(!rec.summary.contains(&aws_secret));
    let rec_dbg = format!("{rec:?}");
    assert!(!rec_dbg.contains(&aws_secret));
    assert!(!rec_dbg.contains("/workspace/src/main.rs"));

    let claude_sidechain = serde_json::to_string(&json!({
        "type": "assistant",
        "isSidechain": true,
        "timestamp": 1_767_158_400_000_u64,
        "message": {
            "content": [{ "type": "text", "text": format!("Subagent key {anthropic_secret}") }]
        }
    }))?;
    let sub_rec = claude
        .parse_jsonl_line(&claude_sidechain, &redactor)
        .ok_or("expected Claude sidechain record")?;
    assert_eq!(sub_rec.actor, TimelineActor::Subagent);
    assert!(sub_rec.summary.contains("[REDACTED:anthropic_key:"));
    assert!(!sub_rec.summary.contains(&anthropic_secret));

    let claude_hook = claude.parse_hook_json(
        &json!({
            "hook_event_name": "PermissionRequest",
            "tool_name": "Bash",
            "tool_input": {
                "command": format!("curl -H 'Authorization: Bearer {bearer_secret}' https://example.com")
            }
        }),
        &redactor,
    )?;
    assert_eq!(claude_hook.agent_kind, "claude");
    assert_eq!(claude_hook.hook_event, "PermissionRequest");
    assert_eq!(claude_hook.tool_name.as_deref(), Some("Bash"));
    assert!(claude_hook.requires_approval);
    assert!(
        claude_hook
            .command_or_input
            .contains("[REDACTED:bearer_token:")
    );
    assert!(!claude_hook.command_or_input.contains(bearer_secret));
    assert!(!claude_hook.summary.contains(bearer_secret));
    let hook_dbg = format!("{claude_hook:?}");
    assert!(!hook_dbg.contains(bearer_secret));
    assert!(!hook_dbg.contains("curl"));

    // Control-char-split and BiDi-split secrets must be caught on the second redaction pass.
    let split_nul_aws = ["A\u{0000}K", "IA", "0123456789ABCDEF"].concat();
    let split_bidi_aws = ["A\u{202E}K", "IA", "FEDCBA9876543210"].concat();
    let clean_bidi_aws = ["AK", "IA", "FEDCBA9876543210"].concat();
    let split_line = serde_json::to_string(&json!({
        "type": "assistant",
        "timestamp": "2024-02-29T00:00:00Z",
        "message": {
            "content": [{ "type": "text", "text": format!("leaked {split_nul_aws} and {split_bidi_aws}") }]
        }
    }))?;
    let split_rec = claude
        .parse_jsonl_line(&split_line, &redactor)
        .ok_or("expected split-secret Claude record")?;
    assert!(split_rec.timestamp_ms > 0);
    assert!(split_rec.summary.contains("[REDACTED:aws_key:"));
    assert!(!split_rec.summary.contains(&aws_secret));
    assert!(!split_rec.summary.contains(&clean_bidi_aws));
    assert!(!split_rec.summary.contains('\u{202E}'));

    // Invalid calendar date and leading '+' timestamps are rejected to 0.
    for bad_ts in ["2026-02-29T00:00:00Z", "+026-01-01T00:00:00Z"] {
        let bad_ts_line = serde_json::to_string(&json!({
            "type": "assistant",
            "timestamp": bad_ts,
            "message": { "content": "ping" }
        }))?;
        let ts_rec = claude
            .parse_jsonl_line(&bad_ts_line, &redactor)
            .ok_or("expected bad-ts record")?;
        assert_eq!(ts_rec.timestamp_ms, 0, "expected 0 for invalid ts {bad_ts}");
    }

    // Sanitized hook_event_name prevents control-char and zero-width Cf bypass of
    // PermissionRequest approval, split secrets in command_or_input are redacted, and
    // oversized hook fields or tool_input fallbacks fail closed.
    let zwsp_aws_clean = ["AK", "IA", "1122334455667788"].concat();
    let split_zwsp_aws = ["A\u{200B}K", "IA", "1122334455667788"].concat();
    let bypass_hook = claude.parse_hook_json(
        &json!({
            "hook_event_name": "Permission\u{0000}\u{200B}Request",
            "tool_name": "Bash",
            "tool_input": { "command": format!("echo {split_nul_aws} {split_zwsp_aws}") }
        }),
        &redactor,
    )?;
    assert_eq!(bypass_hook.hook_event, "PermissionRequest");
    assert!(bypass_hook.requires_approval);
    assert!(bypass_hook.command_or_input.contains("[REDACTED:aws_key:"));
    assert!(!bypass_hook.command_or_input.contains(&aws_secret));
    assert!(!bypass_hook.command_or_input.contains(&zwsp_aws_clean));
    assert!(!bypass_hook.command_or_input.contains('\u{200B}'));

    // Deprecated/invisible Unicode Cf characters (U+206A, U+2062), bare CR, custom `\b` rules,
    // and truncated PEMs split across JSON content array items must all be caught cleanly.
    let cf_aws_clean = ["AK", "IA", "2233445566778899"].concat();
    let split_cf_aws = ["A\u{2062}K\u{206A}", "IA", "2233445566778899"].concat();
    let cf_hook = claude.parse_hook_json(
        &json!({
            "hook_event_name": "Permission\u{206A}Request",
            "tool_name": "Bash",
            "tool_input": { "command": format!("echo {split_cf_aws}") }
        }),
        &redactor,
    )?;
    assert_eq!(cf_hook.hook_event, "PermissionRequest");
    assert!(cf_hook.requires_approval);
    assert!(cf_hook.command_or_input.contains("[REDACTED:aws_key:"));
    assert!(!cf_hook.command_or_input.contains(&cf_aws_clean));
    assert!(!cf_hook.command_or_input.contains('\u{206A}'));
    assert!(!cf_hook.command_or_input.contains('\u{2062}'));

    let split_cr_aws = ["AK\r", "IA", "0123456789ABCDEF"].concat();
    let ec_hdr = ["-----BEGIN EC PRIVATE ", "KEY-----"].concat();
    let cr_pem_l1 = "MIIEcrlineonebase640123456789==";
    let cr_pem_l2 = "MIIEcrlinetwobase649876543210==";
    let cr_line = serde_json::to_string(&json!({
        "type": "assistant",
        "timestamp": 1_767_158_400_000_u64,
        "message": {
            "content": [{
                "type": "text",
                "text": format!("key={split_cr_aws} pem={ec_hdr}\r{cr_pem_l1}\r{cr_pem_l2}")
            }]
        }
    }))?;
    let cr_rec = claude
        .parse_jsonl_line(&cr_line, &redactor)
        .ok_or("expected bare-CR Claude record")?;
    assert!(cr_rec.summary.contains("[REDACTED:aws_key:"));
    assert!(cr_rec.summary.contains("[REDACTED:pem_private_key:"));
    assert!(!cr_rec.summary.contains(&aws_secret));
    assert!(!cr_rec.summary.contains(cr_pem_l1));
    assert!(!cr_rec.summary.contains(cr_pem_l2));
    assert!(!cr_rec.summary.contains('\r'));

    let zwsp_ec_hdr = ["-----BEG\u{200B}IN EC PRIVATE ", "KEY-----"].concat();
    let zwsp_pem_l1 = "MIIEzwspjsonlline1base6401234567==";
    let zwsp_pem_l2 = "MIIEzwspjsonlline2base6498765432==";
    let zwsp_pem_jsonl = serde_json::to_string(&json!({
        "type": "assistant",
        "timestamp": 1_767_158_400_000_u64,
        "message": {
            "content": [{
                "type": "text",
                "text": format!("{zwsp_ec_hdr}\n{zwsp_pem_l1}\n{zwsp_pem_l2}")
            }]
        }
    }))?;
    let zwsp_pem_rec = claude
        .parse_jsonl_line(&zwsp_pem_jsonl, &redactor)
        .ok_or("expected ZWSP-PEM Claude record")?;
    assert!(zwsp_pem_rec.summary.contains("[REDACTED:pem_private_key:"));
    assert!(!zwsp_pem_rec.summary.contains(zwsp_pem_l1));
    assert!(!zwsp_pem_rec.summary.contains(zwsp_pem_l2));
    assert!(!zwsp_pem_rec.summary.contains('\u{200B}'));

    let ls_aws_clean = ["AK", "IA", "3344556677889900"].concat();
    let ls_aws_split = ["AK\u{2028}", "IA", "3344556677889900"].concat();
    let ls_pem_l1 = "MIIElineseponebase640123456789==";
    let ls_pem_l2 = "MIIElineseptwobase649876543210==";
    let ls_jsonl = serde_json::to_string(&json!({
        "type": "assistant",
        "timestamp": 1_767_158_400_000_u64,
        "message": {
            "content": [{
                "type": "text",
                "text": format!("{ls_aws_split} {ec_hdr}\u{2028}{ls_pem_l1}\u{2028} {ls_pem_l2}")
            }]
        }
    }))?;
    let ls_rec = claude
        .parse_jsonl_line(&ls_jsonl, &redactor)
        .ok_or("expected U+2028 Claude record")?;
    assert!(ls_rec.summary.contains("[REDACTED:aws_key:"));
    assert!(ls_rec.summary.contains("[REDACTED:pem_private_key:"));
    assert!(!ls_rec.summary.contains(&ls_aws_clean));
    assert!(!ls_rec.summary.contains(ls_pem_l1));
    assert!(!ls_rec.summary.contains(ls_pem_l2));
    assert!(!ls_rec.summary.contains('\u{2028}'));

    // Non-mutating span-union regression cases: prefix-eating ZWSP/U+2028 tokens, mixed
    // `\n` + U+2028 PEM, ZWSP inside PEM line 2 / END footer, and bare `\r` + ZWSP + space PEM.
    let r5_suffix = "REALSECRETSUFFIX99";
    let r5_gh_prefix = ["gh", "p_", "01234567890123456789"].concat();
    let r5_gh_zwsp = [
        "gh\u{200B}",
        "p_",
        "01234567890123456789\u{2028}",
        r5_suffix,
    ]
    .concat();
    let r5_gh_ls = format!("{r5_gh_prefix}\u{2028}{r5_suffix}");
    let r5_rsa_hdr = ["-----BEGIN RSA PRIVATE ", "KEY-----"].concat();
    let r5_rsa_hdr_zwsp = ["-----BEGIN\u{200B} RSA PRIVATE ", "KEY-----"].concat();
    let r5_rsa_end_zwsp = ["-----EN\u{200B}D RSA PRIVATE ", "KEY-----"].concat();
    let r5_l1 = "MIIEline1base640123456789==";
    let r5_l2_tail = "line2base649876543210==";
    let r5_l2 = format!("MIIE{r5_l2_tail}");
    for (label, payload, expected_tag, forbidden) in [
        (
            "zwsp+u2028-gh",
            r5_gh_zwsp,
            "[REDACTED:github_token:",
            [r5_suffix, "\u{200B}", "\u{2028}"].as_slice(),
        ),
        (
            "u2028-gh",
            r5_gh_ls,
            "[REDACTED:github_token:",
            [r5_suffix, "\u{2028}"].as_slice(),
        ),
        (
            "mixed-lf-u2028-pem",
            format!("{r5_rsa_hdr}\n{r5_l1}\u{2028}{r5_l2}"),
            "[REDACTED:pem_private_key:",
            [r5_l1, r5_l2.as_str(), "\u{2028}"].as_slice(),
        ),
        (
            "zwsp-pem-line2",
            format!("{r5_rsa_hdr}\n{r5_l1}\nMIIE\u{200B}{r5_l2_tail}"),
            "[REDACTED:pem_private_key:",
            [r5_l1, r5_l2_tail, "\u{200B}"].as_slice(),
        ),
        (
            "zwsp-pem-end",
            format!("{r5_rsa_hdr}\n{r5_l1}\n{r5_l2}\n{r5_rsa_end_zwsp}"),
            "[REDACTED:pem_private_key:",
            [r5_l1, r5_l2.as_str(), "-----END", "\u{200B}"].as_slice(),
        ),
        (
            "cr-zwsp-space-pem",
            format!("{r5_rsa_hdr_zwsp}\r{r5_l1} \r{r5_l2}"),
            "[REDACTED:pem_private_key:",
            [r5_l1, r5_l2.as_str(), "\r", "\u{200B}"].as_slice(),
        ),
    ] {
        let jsonl = serde_json::to_string(&json!({
            "type": "assistant",
            "timestamp": 1_767_158_400_000_u64,
            "message": { "content": [{ "type": "text", "text": &payload }] }
        }))?;
        let rec = claude
            .parse_jsonl_line(&jsonl, &redactor)
            .ok_or_else(|| format!("expected Claude record for {label}"))?;
        let hook = claude.parse_hook_json(
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": &payload }
            }),
            &redactor,
        )?;
        assert!(
            rec.summary.starts_with(expected_tag) && rec.summary.ends_with(']'),
            "jsonl {label}: {}",
            rec.summary
        );
        assert!(
            hook.command_or_input.starts_with(expected_tag) && hook.command_or_input.ends_with(']'),
            "hook {label}: {}",
            hook.command_or_input
        );
        for &bad in forbidden {
            assert!(!rec.summary.contains(bad), "jsonl {label} leaked {bad:?}");
            assert!(
                !hook.command_or_input.contains(bad),
                "hook {label} leaked {bad:?}"
            );
        }
    }

    let custom_redactor =
        Redactor::with_custom_rules([CustomRule::new("custom_vault", r"\bVAULT_[A-Z0-9]{12}\b")
            .with_prefilter_hints(["VAULT_"])])?;
    let vault_secret = "VAULT_ABCDEF123456";
    let custom_line = serde_json::to_string(&json!({
        "type": "assistant",
        "timestamp": 1_767_158_400_000_u64,
        "message": {
            "content": [{ "type": "text", "text": "prefixVA\u{200B}ULT_ABCDEF123456" }]
        }
    }))?;
    let custom_rec = claude
        .parse_jsonl_line(&custom_line, &custom_redactor)
        .ok_or("expected custom-rule Claude record")?;
    assert!(custom_rec.summary.contains("[REDACTED:custom_vault:"));
    assert!(!custom_rec.summary.contains(vault_secret));
    assert!(!custom_rec.summary.contains('\u{200B}'));

    let split_pem_l1 = "MIIEarrayitemonebase640123456789==";
    let split_pem_l2 = "MIIEarrayitemtwobase649876543210==";
    let claude_array_pem = serde_json::to_string(&json!({
        "type": "assistant",
        "timestamp": 1_767_158_400_000_u64,
        "message": {
            "content": [
                { "type": "text", "text": ec_hdr },
                { "type": "text", "text": split_pem_l1 },
                { "type": "text", "text": split_pem_l2 }
            ]
        }
    }))?;
    let claude_array_rec = claude
        .parse_jsonl_line(&claude_array_pem, &redactor)
        .ok_or("expected split-PEM Claude record")?;
    assert!(
        claude_array_rec
            .summary
            .contains("[REDACTED:pem_private_key:")
    );
    assert!(!claude_array_rec.summary.contains(split_pem_l1));
    assert!(!claude_array_rec.summary.contains(split_pem_l2));

    let codex_array_pem = serde_json::to_string(&json!({
        "type": "response_item",
        "timestamp": 1_767_158_400_000_u64,
        "payload": {
            "type": "message",
            "role": "assistant",
            "content": [
                { "text": ec_hdr },
                { "text": split_pem_l1 },
                { "text": split_pem_l2 }
            ]
        }
    }))?;
    let codex_array_rec = CodexAdapter
        .parse_jsonl_line(&codex_array_pem, &redactor)
        .ok_or("expected split-PEM Codex record")?;
    assert!(
        codex_array_rec
            .summary
            .contains("[REDACTED:pem_private_key:")
    );
    assert!(!codex_array_rec.summary.contains(split_pem_l1));
    assert!(!codex_array_rec.summary.contains(split_pem_l2));

    assert!(matches!(
        claude.parse_hook_json(
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "CustomTool",
                "tool_input": { "blob": "z".repeat(200_000) }
            }),
            &redactor,
        ),
        Err(AdapterError::InvalidHookPayload { .. })
    ));

    // Regression: >64 KiB BiDi-padded DB secret inside a valid <=256 KiB JSONL line must be
    // redacted completely with zero pre-truncation, while parse_hook_json fails closed.
    let padded_db_secret = "s3cr3tDbPass!";
    let padded_db_url = format!(
        "postgres://admin:{}{padded_db_secret}\u{202E}@host/db",
        "\u{202E}".repeat(21_834)
    );
    let padded_jsonl = serde_json::to_string(&json!({
        "type": "assistant",
        "uuid": "rec-claude-padded-db",
        "timestamp": 1_767_158_400_000_u64,
        "message": {
            "content": [{
                "type": "tool_use",
                "name": "Bash",
                "input": { "command": format!("psql {padded_db_url}") }
            }]
        }
    }))?;
    let padded_rec = claude
        .parse_jsonl_line(&padded_jsonl, &redactor)
        .ok_or("expected padded-db Claude record")?;
    assert!(padded_rec.summary.contains("[REDACTED:db_password:"));
    assert!(!padded_rec.summary.contains(padded_db_secret));
    assert!(!padded_rec.summary.contains('\u{202E}'));
    assert!(padded_rec.summary.len() <= MAX_PROTOCOL_TEXT_BYTES);
    assert!(matches!(
        claude.parse_hook_json(
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": padded_db_url }
            }),
            &redactor,
        ),
        Err(AdapterError::InvalidHookPayload { .. })
    ));

    // Malformed & oversized JSONL lines never panic and return None.
    assert!(
        claude
            .parse_jsonl_line("{not valid json", &redactor)
            .is_none()
    );
    assert!(claude.parse_jsonl_line("", &redactor).is_none());
    let oversized = "x".repeat(MAX_JSONL_LINE_BYTES + 16);
    assert!(claude.parse_jsonl_line(&oversized, &redactor).is_none());
    assert!(matches!(
        claude.parse_hook_json(&json!("not-an-object"), &redactor),
        Err(AdapterError::InvalidHookPayload { .. })
    ));

    // 2. CodexAdapter (FullHooks).
    let codex = CodexAdapter;
    assert_eq!(codex.kind(), AgentKind::Codex);
    assert_eq!(codex.capabilities(), AdapterSignalCapability::FullHooks);

    let codex_call = serde_json::to_string(&json!({
        "type": "response_item",
        "timestamp": "2026-12-31T18:00:00Z",
        "payload": {
            "type": "function_call",
            "call_id": "call-codex-1",
            "name": "apply_patch",
            "arguments": serde_json::to_string(&json!({
                "path": "src/lib.rs",
                "patch": format!("+aws_ref {aws_secret}")
            }))?
        }
    }))?;
    let codex_rec = codex
        .parse_jsonl_line(&codex_call, &redactor)
        .ok_or("expected Codex response_item record")?;
    assert_eq!(codex_rec.actor, TimelineActor::Codex);
    assert_eq!(codex_rec.tool_name.as_deref(), Some("apply_patch"));
    assert_eq!(codex_rec.diff_origin, Some(TimelineDiffOrigin::ToolExact));
    assert!(codex_rec.summary.contains("[REDACTED:aws_key:"));
    assert!(!codex_rec.summary.contains(&aws_secret));
    assert!(!format!("{codex_rec:?}").contains("src/lib.rs"));

    let codex_hook = codex.parse_hook_json(
        &json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "shell",
            "tool_input": { "command": format!("echo {aws_secret}") }
        }),
        &redactor,
    )?;
    assert_eq!(codex_hook.agent_kind, "codex");
    assert!(!codex_hook.requires_approval);
    assert!(codex_hook.command_or_input.contains("[REDACTED:aws_key:"));
    assert!(!codex_hook.command_or_input.contains(&aws_secret));

    // 3. AgyAdapter (TranscriptOnly).
    let agy = AgyAdapter;
    assert_eq!(agy.kind(), AgentKind::Agy);
    assert_eq!(agy.capabilities(), AdapterSignalCapability::TranscriptOnly);

    let agy_line = serde_json::to_string(&json!({
        "id": "agy-1",
        "role": "assistant",
        "timestamp": 1_767_158_500_u64,
        "tool_calls": [{
            "id": "tc-1",
            "name": "write_file",
            "arguments": {
                "file_path": "docs/spec.md",
                "command": format!("Authorization: Bearer {bearer_secret}")
            }
        }]
    }))?;
    let agy_rec = agy
        .parse_jsonl_line(&agy_line, &redactor)
        .ok_or("expected Agy tool_calls record")?;
    assert_eq!(agy_rec.actor, TimelineActor::Agy);
    assert_eq!(agy_rec.diff_origin, Some(TimelineDiffOrigin::ToolExact));
    assert_eq!(agy_rec.timestamp_ms, 1_767_158_500_000);
    assert!(agy_rec.summary.contains("[REDACTED:bearer_token:"));
    assert!(!agy_rec.summary.contains(bearer_secret));
    assert!(!format!("{agy_rec:?}").contains("docs/spec.md"));

    let agy_hook = agy.parse_hook_json(
        &json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "run_command",
            "tool_input": { "command": format!("export TOKEN={anthropic_secret}") }
        }),
        &redactor,
    )?;
    assert_eq!(agy_hook.agent_kind, "agy");
    assert!(!agy_hook.requires_approval);
    assert!(agy_hook.command_or_input.contains("[REDACTED:"));
    assert!(!agy_hook.command_or_input.contains(&anthropic_secret));

    Ok(())
}

#[test]
fn work_state_decisions_and_workflow_pack_validation_contract() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new("packs")?;
    let redactor = Redactor::new()?;
    let aws_secret = ["AK", "IA", "FEDCBA9876543210"].concat();

    // 1. Work-state markdown reader + redaction + redacted Debug.
    let work_state_path = tmp.path().join("work-state.md");
    fs::write(
        &work_state_path,
        format!(
            "# Workspace Coordinator\n\
             ## Open Items\n\
             - Ship read-only adapter bridge\n\
             ## Running now\n\
             - Indexing secret fixture {aws_secret}\n\
             ## Decisions pending\n\
             - Choose default retention window\n\
             ## Done\n\
             - Merged protocol v1.3\n"
        ),
    )?;
    let ws = read_work_state_file(&work_state_path, &redactor)?;
    assert_eq!(ws.open_items, vec!["Ship read-only adapter bridge"]);
    assert_eq!(ws.running_now.len(), 1);
    assert!(ws.running_now[0].contains("[REDACTED:aws_key:"));
    assert!(!ws.running_now[0].contains(&aws_secret));
    assert_eq!(
        ws.decisions_pending,
        vec!["Choose default retention window"]
    );
    assert_eq!(ws.done, vec!["Merged protocol v1.3"]);
    let ws_dbg = format!("{ws:?}");
    assert!(!ws_dbg.contains("Ship read-only"));
    assert!(!ws_dbg.contains(&aws_secret));

    // 2. Pending decisions markdown -> P3Decision / DecisionFile asks.
    let decisions_path = tmp.path().join("pending-decisions.md");
    fs::write(
        &decisions_path,
        format!(
            "# Pending Decisions\n\
             - [ ] Enable strict mode? | Yes, No | Yes (with key {aws_secret})\n\
             - [x] Already resolved item | A, B | A\n\
             \n\
             | Question | Options | Recommendation |\n\
             | --- | --- | --- |\n\
             | Rollout channel | Canary, Stable | Canary |\n"
        ),
    )?;
    let asks = read_decisions_file(&decisions_path, 1_767_158_700_000, &redactor)?;
    assert_eq!(asks.len(), 2);
    assert_eq!(asks[0].priority, PendingAskPriority::P3Decision);
    assert_eq!(asks[0].source, PendingAskSource::DecisionFile);
    assert_eq!(asks[0].title, "Enable strict mode?");
    assert!(asks[0].detail.contains("[REDACTED:aws_key:"));
    assert!(!asks[0].detail.contains(&aws_secret));
    assert_eq!(asks[1].title, "Rollout channel");
    assert_eq!(
        asks[1].detail,
        "Options: Canary, Stable | Recommendation: Canary"
    );

    // Source tag containing a synthetic secret is redacted before becoming part of ask_id.
    let tagged_asks = parse_decisions_markdown(
        "- [ ] Ship v1? | Yes, No | Yes\n",
        &format!("decisions-{aws_secret}"),
        1_767_158_700_000,
        &redactor,
    );
    assert_eq!(tagged_asks.len(), 1);
    assert!(!tagged_asks[0].ask_id.contains(&aws_secret.to_lowercase()));

    // Regression: full markdown lines are redacted BEFORE pipe splitting so secrets containing
    // literal `|` never leak either half into WorkStateSummary or PendingAskSummary.
    let pipe_work_md = "\
## Open Items
- [ ] Update API_KEY=\"my|secret\" | Yes | Yes
| Fix postgres://admin:pa|ss@db.local/app | A | B |
";
    let pipe_ws = parse_work_state_markdown(pipe_work_md, &redactor);
    assert_eq!(pipe_ws.open_items.len(), 2);
    assert!(
        pipe_ws.open_items[0].starts_with("Update API_KEY=\"[REDACTED:env_secret:")
            && pipe_ws.open_items[0].ends_with("]\" | Yes | Yes")
    );
    assert!(!pipe_ws.open_items[0].contains("my|secret"));
    assert!(!pipe_ws.open_items[0].contains("\"my"));
    assert!(!pipe_ws.open_items[0].contains("secret\""));
    assert!(
        pipe_ws.open_items[1].starts_with("Fix postgres://admin:[REDACTED:db_password:")
            && pipe_ws.open_items[1].ends_with("]@db.local/app | A | B")
    );
    assert!(!pipe_ws.open_items[1].contains("pa|ss"));
    assert!(!pipe_ws.open_items[1].contains(":pa"));
    assert!(!pipe_ws.open_items[1].contains("ss@"));

    let pipe_decisions_md = "\
- [ ] Update API_KEY=\"my|secret\" | Yes | Yes
| Fix postgres://admin:pa|ss@db.local/app | A | B |
";
    let pipe_asks =
        parse_decisions_markdown(pipe_decisions_md, "decisions", 1_767_158_700_000, &redactor);
    assert_eq!(pipe_asks.len(), 2);
    assert!(
        pipe_asks[0]
            .title
            .starts_with("Update API_KEY=\"[REDACTED:env_secret:")
            && pipe_asks[0].title.ends_with("]\"")
    );
    assert_eq!(pipe_asks[0].detail, "Options: Yes | Recommendation: Yes");
    assert!(!pipe_asks[0].title.contains("\"my"));
    assert!(!pipe_asks[0].title.contains("secret\""));
    assert!(
        pipe_asks[1]
            .title
            .starts_with("Fix postgres://admin:[REDACTED:db_password:")
            && pipe_asks[1].title.ends_with("]@db.local/app")
    );
    assert_eq!(pipe_asks[1].detail, "Options: A | Recommendation: B");
    assert!(!pipe_asks[1].title.contains(":pa"));
    assert!(!pipe_asks[1].title.contains("ss@"));

    // Multi-line PEM blocks spanning markdown bullet/table rows are redacted before `.lines()`
    // splitting while preserving exact 1-based line numbers and skipping empty checkboxes.
    let pem_hdr = ["-----BEGIN RSA PRIVATE ", "KEY-----"].concat();
    let pem_end = ["-----END RSA PRIVATE ", "KEY-----"].concat();
    let pem_body_a = "MIIEmdtablebase64secret0123456789==";
    let pem_body_b = "MIIEmdbulletbase64secret9876543210==";
    let pem_work_md = format!(
        "## Open Items\n\
         - [ ]\n\
         - [x]\n\
         - {pem_hdr}\n\
         - {pem_body_b}\n\
         - {pem_end}\n\
         - After PEM work item\n"
    );
    let pem_ws = parse_work_state_markdown(&pem_work_md, &redactor);
    assert_eq!(pem_ws.open_items.len(), 2);
    assert!(pem_ws.open_items[0].starts_with("[REDACTED:pem_private_key:"));
    assert_eq!(pem_ws.open_items[1], "After PEM work item");
    assert!(
        !pem_ws
            .open_items
            .iter()
            .any(|item| item.contains(pem_body_b))
    );
    assert!(
        !pem_ws
            .open_items
            .iter()
            .any(|item| item == "[ ]" || item == "[x]")
    );

    let pem_decisions_md = format!(
        "| Question | Options | Recommendation |\n\
         | --- | --- | --- |\n\
         | {pem_hdr} | A | B |\n\
         | {pem_body_a} | C | D |\n\
         | {pem_end} | E | F |\n\
         - [ ]\n\
         | Real decision after PEM? | Yes, No | Yes |\n"
    );
    let pem_entries = parse_decision_entries(&pem_decisions_md, &redactor);
    assert!(!pem_entries.iter().any(|e| {
        e.question.contains(pem_body_a)
            || e.options.as_deref().is_some_and(|o| o.contains(pem_body_a))
            || e.recommendation
                .as_deref()
                .is_some_and(|r| r.contains(pem_body_a))
            || e.question == "[ ]"
    }));
    let after_pem = pem_entries
        .last()
        .ok_or("expected decision entry after PEM block")?;
    assert_eq!(after_pem.question, "Real decision after PEM?");
    assert_eq!(after_pem.options.as_deref(), Some("Yes, No"));
    assert_eq!(after_pem.recommendation.as_deref(), Some("Yes"));
    assert_eq!(after_pem.line_number, 7);

    let zwsp_ec_hdr = ["-----BEG\u{200B}IN EC PRIVATE ", "KEY-----"].concat();
    let zwsp_md_l1 = "MIIEzwspmdline1base640123456789==";
    let zwsp_md_l2 = "MIIEzwspmdline2base649876543210==";
    let zwsp_work_md = format!(
        "## Open Items\n\
         - {zwsp_ec_hdr}\n\
         {zwsp_md_l1}\n\
         {zwsp_md_l2}\n\
         - After ZWSP PEM work item\n"
    );
    let zwsp_ws = parse_work_state_markdown(&zwsp_work_md, &redactor);
    assert_eq!(zwsp_ws.open_items.len(), 2);
    assert!(zwsp_ws.open_items[0].starts_with("[REDACTED:pem_private_key:"));
    assert_eq!(zwsp_ws.open_items[1], "After ZWSP PEM work item");
    assert!(
        !zwsp_ws
            .open_items
            .iter()
            .any(|item| item.contains(zwsp_md_l1) || item.contains(zwsp_md_l2))
    );

    let zwsp_decisions_md = format!(
        "- [ ] {zwsp_ec_hdr}\n\
         {zwsp_md_l1}\n\
         {zwsp_md_l2}\n\
         - [ ] Real decision after ZWSP PEM? | Yes, No | Yes\n"
    );
    let zwsp_entries = parse_decision_entries(&zwsp_decisions_md, &redactor);
    assert!(!zwsp_entries.iter().any(|e| {
        e.question.contains(zwsp_md_l1)
            || e.question.contains(zwsp_md_l2)
            || e.options
                .as_deref()
                .is_some_and(|o| o.contains(zwsp_md_l1) || o.contains(zwsp_md_l2))
            || e.recommendation
                .as_deref()
                .is_some_and(|r| r.contains(zwsp_md_l1) || r.contains(zwsp_md_l2))
    }));
    let after_zwsp = zwsp_entries
        .last()
        .ok_or("expected decision entry after ZWSP PEM")?;
    assert_eq!(after_zwsp.question, "Real decision after ZWSP PEM?");
    assert_eq!(after_zwsp.line_number, 4);

    // Mixed `\n` + U+2028 PEM and ZWSP+U+2028 token redact completely while preserving
    // exact 1-based line numbers in both work-state and pending-decisions parsers.
    let mix_l1 = "MIIEmixmdline1base640123456789==";
    let mix_l2 = "MIIEmixmdline2base649876543210==";
    let mix_suffix = "REALSECRETSUFFIX99";
    let mix_gh = [
        "gh\u{200B}",
        "p_",
        "01234567890123456789\u{2028}",
        mix_suffix,
    ]
    .concat();
    let mix_work_md = format!(
        "## Open Items\n\
         - {pem_hdr}\n\
         {mix_l1}\u{2028}{mix_l2}\n\
         - Rotate {mix_gh}\n\
         - After mixed U+2028 PEM\n"
    );
    let mix_ws = parse_work_state_markdown(&mix_work_md, &redactor);
    assert_eq!(mix_ws.open_items.len(), 3);
    assert!(
        mix_ws.open_items[0].starts_with("[REDACTED:pem_private_key:")
            && mix_ws.open_items[0].ends_with(']')
    );
    assert!(
        mix_ws.open_items[1].starts_with("Rotate [REDACTED:github_token:")
            && mix_ws.open_items[1].ends_with(']')
    );
    assert_eq!(mix_ws.open_items[2], "After mixed U+2028 PEM");
    for bad in [mix_l1, mix_l2, mix_suffix, "\u{200B}", "\u{2028}"] {
        assert!(
            !mix_ws.open_items.iter().any(|item| item.contains(bad)),
            "work_state leaked {bad:?}"
        );
    }

    let mix_decisions_md = format!(
        "- [ ] {pem_hdr}\n\
         {mix_l1}\u{2028}{mix_l2}\n\
         - [ ] Rotate {mix_gh} | A | B\n\
         - [ ] Real decision after mixed U+2028 PEM? | Yes, No | Yes\n"
    );
    let mix_entries = parse_decision_entries(&mix_decisions_md, &redactor);
    assert_eq!(mix_entries.len(), 3);
    assert_eq!(mix_entries[1].line_number, 3);
    assert!(
        mix_entries[1]
            .question
            .starts_with("Rotate [REDACTED:github_token:")
            && mix_entries[1].question.ends_with(']')
    );
    assert_eq!(
        mix_entries[2].question,
        "Real decision after mixed U+2028 PEM?"
    );
    assert_eq!(mix_entries[2].line_number, 4);
    for bad in [mix_l1, mix_l2, mix_suffix, "\u{200B}", "\u{2028}"] {
        assert!(
            !mix_entries.iter().any(|e| {
                e.question.contains(bad)
                    || e.options.as_deref().is_some_and(|o| o.contains(bad))
                    || e.recommendation.as_deref().is_some_and(|r| r.contains(bad))
            }),
            "decision_entries leaked {bad:?}"
        );
    }

    // ANSI 7-bit CSI, 8-bit C1 CSI (`\u{009B}`), and OSC (`\x1b]...\x07`) split secrets
    // must be redacted cleanly with zero escape payload residue while keeping 1-based line numbers
    // exact (including stripping NEL `\u{0085}` without adding extra lines).
    let esc_aws_left = ["AK", "IA0123"].concat();
    let esc_aws_right = "456789ABCDEF";
    let esc_aws_full = format!("{esc_aws_left}{esc_aws_right}");
    let esc_csi7 = format!("{esc_aws_left}\x1b[31m{esc_aws_right}\x1b[0m");
    let esc_csi8 = format!("{esc_aws_left}\u{009B}31m{esc_aws_right}\u{009B}0m");
    let esc_osc = format!("{esc_aws_left}\x1b]0;x\x07{esc_aws_right}");
    let esc_work_md = format!(
        "## Open Items\n\
         - Rotate csi7={esc_csi7}\n\
         - Rotate csi8={esc_csi8}\n\
         - Rotate osc={esc_osc}\n\
         - After escape items\n"
    );
    let esc_ws = parse_work_state_markdown(&esc_work_md, &redactor);
    assert_eq!(esc_ws.open_items.len(), 4);
    for (idx, prefix) in [
        (0, "Rotate csi7=[REDACTED:aws_key:"),
        (1, "Rotate csi8=[REDACTED:aws_key:"),
        (2, "Rotate osc=[REDACTED:aws_key:"),
    ] {
        assert!(
            esc_ws.open_items[idx].starts_with(prefix) && esc_ws.open_items[idx].ends_with(']'),
            "work_state escape item {idx}: {}",
            esc_ws.open_items[idx]
        );
    }
    assert_eq!(esc_ws.open_items[3], "After escape items");
    for bad in [
        esc_aws_full.as_str(),
        esc_aws_left.as_str(),
        esc_aws_right,
        "[31m",
        "31m",
        "0;x",
        "\x1b",
        "\u{009B}",
        "\x07",
    ] {
        assert!(
            !esc_ws.open_items.iter().any(|item| item.contains(bad)),
            "work_state escape leaked {bad:?}"
        );
    }

    let esc_decisions_md = format!(
        "- [ ] Rotate {esc_csi7} | A | B\n\
         - [ ] Rotate {esc_csi8} | C | D\n\
         - [ ] Rotate {esc_osc}\u{0085}note | E | F\n\
         - [ ] Clean decision after escapes? | Yes, No | Yes\n"
    );
    let esc_entries = parse_decision_entries(&esc_decisions_md, &redactor);
    assert_eq!(esc_entries.len(), 4);
    assert_eq!(esc_entries[0].line_number, 1);
    assert_eq!(esc_entries[1].line_number, 2);
    assert_eq!(esc_entries[2].line_number, 3);
    assert_eq!(esc_entries[3].line_number, 4);
    assert_eq!(esc_entries[3].question, "Clean decision after escapes?");
    for (idx, entry) in esc_entries.iter().take(3).enumerate() {
        assert!(
            entry.question.contains("[REDACTED:aws_key:"),
            "decision escape item {idx}: {}",
            entry.question
        );
    }
    for bad in [
        esc_aws_full.as_str(),
        esc_aws_left.as_str(),
        esc_aws_right,
        "[31m",
        "31m",
        "0;x",
        "\x1b",
        "\u{009B}",
        "\x07",
        "\u{0085}",
    ] {
        assert!(
            !esc_entries.iter().any(|e| {
                e.question.contains(bad)
                    || e.options.as_deref().is_some_and(|o| o.contains(bad))
                    || e.recommendation.as_deref().is_some_and(|r| r.contains(bad))
            }),
            "decision_entries escape leaked {bad:?}"
        );
    }

    // 3. Valid external TOML workflow pack + directory loading.
    let packs_dir = tmp.path().join("packs");
    fs::create_dir_all(&packs_dir)?;
    let pack_path = packs_dir.join("default-workflow.toml");
    fs::write(
        &pack_path,
        r#"
[pack]
id = "oss-default"
name = "Generic Workspace Workflow"
version = "1.0.0"
description = "User-configured work-state and decision watchers"

[[hooks]]
name = "pre-tool-audit"
event = "PreToolUse"
command = "termoth-hook --check"
timeout_ms = 15000

[[watch_files]]
kind = "work_state"
path = "  docs/work-state.md  "

[[watch_files]]
kind = "decisions"
path = "docs/pending-decisions.md"

[agent_caps]
day_limit = 3
night_limit = 6
"#,
    )?;
    let pack = load_workflow_pack_file(&pack_path)?;
    assert_eq!(pack.pack.id, "oss-default");
    assert_eq!(pack.hooks.len(), 1);
    assert_eq!(pack.watch_files.len(), 2);
    assert_eq!(pack.watch_files[0].kind, WatchFileKind::WorkState);
    assert_eq!(pack.watch_files[0].path, "docs/work-state.md");
    assert_eq!(pack.watch_files[1].kind, WatchFileKind::Decisions);
    assert_eq!(pack.agent_caps.and_then(|c| c.day_limit), Some(3));
    assert_eq!(pack.agent_caps.and_then(|c| c.night_limit), Some(6));

    // Redacted Debug never prints commands, descriptions, or file paths.
    let pack_dbg = format!("{pack:?}");
    let meta_dbg = format!("{:?}", pack.pack);
    let hook_dbg = format!("{:?}", pack.hooks[0]);
    let watch_dbg = format!("{:?}", pack.watch_files[0]);
    assert!(!pack_dbg.contains("termoth-hook"));
    assert!(!meta_dbg.contains("User-configured work-state"));
    assert!(!hook_dbg.contains("termoth-hook"));
    assert!(!watch_dbg.contains("docs/work-state.md"));

    // A missing directory holds no packs. One bad file, symlink or reused id is
    // reported alone and never hides the good packs, which keep filename order.
    let missing = load_packs_from_dir(&tmp.path().join("no-such-packs"))?;
    assert!(missing.packs.is_empty() && missing.errors.is_empty());
    fs::write(
        packs_dir.join("second.toml"),
        "[pack]\nid = \"second\"\nname = \"Second\"\nversion = \"1\"\n",
    )?;
    fs::copy(&pack_path, packs_dir.join("z-copy.toml"))?;
    fs::write(packs_dir.join("broken.toml"), "[pack")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&pack_path, packs_dir.join("linked.toml"))?;
    let loaded = load_packs_from_dir(&packs_dir)?;
    let accepted: Vec<&str> = loaded.packs.iter().map(|p| p.file_name.as_str()).collect();
    assert_eq!(accepted, ["default-workflow.toml", "second.toml"]);
    assert_eq!(loaded.packs[0].pack, pack);
    let duplicate = loaded.errors.last().ok_or("missing duplicate id error")?;
    assert!(duplicate.reason.ends_with("default-workflow.toml"));
    let rejected: Vec<&str> = loaded.errors.iter().map(|e| e.file_name.as_str()).collect();
    #[cfg(unix)]
    assert_eq!(rejected, ["broken.toml", "linked.toml", "z-copy.toml"]);
    #[cfg(not(unix))]
    assert_eq!(rejected, ["broken.toml", "z-copy.toml"]);

    // 4. Reject oversized, malformed, unknown-field, path-traversal, empty-command, and control-byte packs.
    let oversized_pack_path = tmp.path().join("oversized.toml");
    fs::write(&oversized_pack_path, "a".repeat(MAX_PACK_BYTES + 1))?;
    assert!(matches!(
        load_workflow_pack_file(&oversized_pack_path),
        Err(AdapterError::FileTooLarge { .. })
    ));

    let oversized_md_path = tmp.path().join("oversized.md");
    fs::write(&oversized_md_path, "x".repeat(MAX_MARKDOWN_BYTES + 1))?;
    assert!(matches!(
        read_work_state_file(&oversized_md_path, &redactor),
        Err(AdapterError::FileTooLarge { .. })
    ));

    let traversal_toml = r#"
[pack]
id = "bad-traversal"
name = "Bad Traversal"
version = "0.1.0"

[[watch_files]]
kind = "decisions"
path = "../outside/decisions.md"
"#;
    assert!(matches!(
        parse_workflow_pack(traversal_toml),
        Err(AdapterError::InvalidPack { .. })
    ));

    let win_traversal_toml = r#"
[pack]
id = "bad-win-traversal"
name = "Bad Win Traversal"
version = "0.1.0"

[[watch_files]]
kind = "decisions"
path = 'docs\..\outside.md'
"#;
    assert!(matches!(
        parse_workflow_pack(win_traversal_toml),
        Err(AdapterError::InvalidPack { .. })
    ));

    for bad_watch_toml_value in [
        r#""/etc/passwd""#,
        r#""//server/share/state.md""#,
        r#"'\Windows\win.ini'"#,
        r#"'\\server\share\state.md'"#,
        r#"'C:\docs\state.md'"#,
        r#""docs/state.md:$DATA""#,
        r#""docs/\u202Estate.md""#,
        r#""docs/\u200Bstate.md""#,
        r#""docs/.. /state.md""#,
        r#""docs/.. ./state.md""#,
        r#""docs/.../state.md""#,
        r#""docs./state.md""#,
        r#""docs /state.md""#,
        r#""1/2/3/4/5/6/7/8/9/10/11/12/13/14/15/16/17.md""#,
        r#"".ssh/state.md""#,
        r#""docs/.hidden.md""#,
        r#""docs/state.txt""#,
    ] {
        let bad_watch_toml = format!(
            "[pack]\nid = \"bad-watch\"\nname = \"Bad Watch\"\nversion = \"0.1.0\"\n\n\
             [[watch_files]]\nkind = \"work_state\"\npath = {bad_watch_toml_value}\n"
        );
        assert!(
            matches!(
                parse_workflow_pack(&bad_watch_toml),
                Err(AdapterError::InvalidPack { .. })
            ),
            "expected InvalidPack for watch path {bad_watch_toml_value}"
        );
    }

    // One pack may use all a scan offers: every open item of four worktrees, and no notice.
    let lone = tmp.path().join("lone-packs");
    fs::create_dir_all(&lone)?;
    fs::write(
        lone.join("lone.toml"),
        "[pack]\nid = \"lone\"\nname = \"Lone\"\nversion = \"1\"\n\
         [[watch_files]]\nkind = \"decisions\"\npath = \"open.md\"\n",
    )?;
    let mut trees = Vec::new();
    for tree in 0..4 {
        let dir = tmp.path().join(format!("tree-{tree}"));
        fs::create_dir_all(&dir)?;
        let items: String = (0..5).map(|item| format!("- Open {item}\n")).collect();
        fs::write(dir.join("open.md"), items)?;
        trees.push(dir);
    }
    let scan = scan_packs(&lone, &trees, &[], 1, &redactor);
    assert_eq!(scan.asks.len(), 20, "{:?}", scan.asks);
    assert!(scan.asks.iter().all(|ask| !ask.roots.is_empty()));

    // Two packs sharing a file both get its asks, and what a limit hides is counted.
    let (packs_dir, ws) = (
        tmp.path().join("shared-packs"),
        tmp.path().join("shared-ws"),
    );
    fs::create_dir_all(&packs_dir)?;
    fs::create_dir_all(&ws)?;
    let items: String = (0..=MAX_PACK_ASKS / 2)
        .map(|index| format!("- Question {index}\n"))
        .collect();
    fs::write(
        ws.join("shared.md"),
        format!("## Decisions pending\n{items}"),
    )?;
    for (id, kind) in [("a", "decisions"), ("b", "work_state")] {
        fs::write(
            packs_dir.join(format!("{id}.toml")),
            format!(
                "[pack]\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1\"\n\
                 [[watch_files]]\nkind = \"{kind}\"\npath = \"shared.md\"\n"
            ),
        )?;
    }
    let scan = scan_packs(&packs_dir, std::slice::from_ref(&ws), &[], 1, &redactor);
    for prefix in ["[pack a] ", "[pack b] "] {
        let shown = scan
            .asks
            .iter()
            .filter(|ask| ask.summary.title.starts_with(prefix));
        assert_eq!(shown.count(), MAX_PACK_ASKS / 2);
    }
    assert_eq!(
        scan.asks[0].summary.title,
        "Workflow packs: 2 more not shown"
    );
    assert!(
        scan.packs
            .iter()
            .all(|pack| pack.detail == "asks not shown: 1")
    );

    // A busy first root starves no other root, and full packs starve no later pack.
    let busy = tmp.path().join("busy-ws");
    let quiet = tmp.path().join("quiet-ws");
    fs::create_dir_all(&busy)?;
    fs::create_dir_all(&quiet)?;
    // Almost the largest file, and more asks than a scan may show.
    let huge = format!("- Busy huge\n{}", " ".repeat(MAX_MARKDOWN_BYTES - 16));
    fs::write(busy.join("shared.md"), huge)?;
    let many = |root: &str| -> String {
        (0..=MAX_PACK_ASKS)
            .map(|index| format!("- {root} {index}\n"))
            .collect()
    };
    fs::write(busy.join("small.md"), many("Busy"))?;
    fs::write(quiet.join("shared.md"), many("Quiet"))?;
    // One huge file per pack is more than a scan may read.
    let ids = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
    for id in ids {
        fs::write(
            packs_dir.join(format!("{id}.toml")),
            format!(
                "[pack]\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1\"\n\
                 [[watch_files]]\nkind = \"decisions\"\npath = \"shared.md\"\n\
                 [[watch_files]]\nkind = \"decisions\"\npath = \"small.md\"\n"
            ),
        )?;
    }
    let scan = scan_packs(&packs_dir, &[busy, quiet], &[], 1, &redactor);
    let has = |title: String| scan.asks.iter().any(|ask| ask.summary.title == title);
    for id in ids {
        assert!(has(format!("[pack {id}] Quiet 0")));
        assert!(has(format!("[pack {id}] Busy 0")));
    }
    assert!(has(
        "Workflow packs: 2 watched files not read in 2 packs".to_owned()
    ));
    assert!(
        scan.asks
            .iter()
            .any(|ask| ask.summary.title.starts_with("Workflow packs: at least "))
    );

    // Spellings that differ only in case are one file or two, as the disk says.
    let (packs_dir, ws) = (tmp.path().join("case-packs"), tmp.path().join("case-ws"));
    fs::create_dir_all(&packs_dir)?;
    fs::create_dir_all(ws.join("docs"))?;
    fs::write(ws.join("PENDING-DECISIONS.md"), "- Upper question\n")?;
    fs::write(ws.join("docs").join("A.md"), "- Same question\n")?;
    fs::write(ws.join("docs").join("a.md"), "- Same question\n")?;
    fs::write(
        packs_dir.join("case.toml"),
        "[pack]\nid = \"case\"\nname = \"Case\"\nversion = \"1\"\n\
         [[watch_files]]\nkind = \"decisions\"\npath = \"PENDING-DECISIONS.md\"\n\
         [[watch_files]]\nkind = \"decisions\"\npath = \"docs/A.md\"\n\
         [[watch_files]]\nkind = \"decisions\"\npath = \"docs/a.md\"\n",
    )?;
    let builtin = "pending-decisions.md";
    let builtin_reads_it = ws.join(builtin).exists();
    let docs_files = fs::read_dir(ws.join("docs"))?.count();
    let scan = scan_packs(&packs_dir, &[ws], &[builtin], 1, &redactor);
    let listed = |question: &str| {
        scan.asks
            .iter()
            .filter(|ask| ask.summary.title.ends_with(question))
            .count()
    };
    assert_eq!(listed("Upper question"), usize::from(!builtin_reads_it));
    assert_eq!(listed("Same question"), docs_files);

    let empty_cmd_toml = r#"
[pack]
id = "bad-cmd"
name = "Bad Command"
version = "0.1.0"

[[hooks]]
name = "noop"
event = "PreToolUse"
command = "   "
"#;
    assert!(matches!(
        parse_workflow_pack(empty_cmd_toml),
        Err(AdapterError::InvalidPack { .. })
    ));

    let control_byte_toml = format!(
        "[pack]\nid = \"bad-ctrl\"\nname = \"Bad Ctrl\"\nversion = \"0.1.0\"\n\n\
         [[hooks]]\nname = \"ctrl\"\nevent = \"PreToolUse\"\ncommand = \"echo hi\\u0000there\"\n\
         timeout_ms = {}\n",
        1_000
    );
    assert!(matches!(
        parse_workflow_pack(&control_byte_toml),
        Err(AdapterError::InvalidPack { .. })
    ));

    let bad_timeout_toml = format!(
        "[pack]\nid = \"bad-timeout\"\nname = \"Bad Timeout\"\nversion = \"0.1.0\"\n\n\
         [[hooks]]\nname = \"t\"\nevent = \"PreToolUse\"\ncommand = \"termoth-hook\"\n\
         timeout_ms = {}\n",
        MAX_HOOK_TIMEOUT_MS + 1
    );
    assert!(matches!(
        parse_workflow_pack(&bad_timeout_toml),
        Err(AdapterError::InvalidPack { .. })
    ));

    let unknown_field_toml = format!(
        "[pack]\nid = \"unknown\"\nname = \"Unknown Field\"\nversion = \"0.1.0\"\n\
         leaked_secret_key = \"{aws_secret}\"\n"
    );
    let toml_err = match parse_workflow_pack(&unknown_field_toml) {
        Err(err @ AdapterError::TomlParse { .. }) => err,
        other => return Err(format!("expected TomlParse error, got {other:?}").into()),
    };
    assert!(!format!("{toml_err}").contains("leaked_secret_key"));
    assert!(!format!("{toml_err}").contains(&aws_secret));
    assert!(!format!("{toml_err:?}").contains("leaked_secret_key"));
    assert!(!format!("{toml_err:?}").contains(&aws_secret));

    #[cfg(unix)]
    {
        let symlink_pack = tmp.path().join("link-pack.toml");
        std::os::unix::fs::symlink(&pack_path, &symlink_pack)?;
        assert!(matches!(
            load_workflow_pack_file(&symlink_pack),
            Err(AdapterError::UnsafePath { .. })
        ));

        let symlink_md = tmp.path().join("link-decisions.md");
        std::os::unix::fs::symlink(&decisions_path, &symlink_md)?;
        assert!(matches!(
            read_decisions_file(&symlink_md, 1_767_158_700_000, &redactor),
            Err(AdapterError::UnsafePath { .. })
        ));
    }

    Ok(())
}

#[cfg(unix)]
#[test]
fn a_trailing_separator_does_not_pass_a_link_as_a_real_directory() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new("link-slash")?;
    let (real, link) = (tmp.path().join("real. "), tmp.path().join("link"));
    fs::create_dir_all(&real)?;
    std::os::unix::fs::symlink(&real, &link)?;
    for suffix in ["/", "//", "/."] {
        let spelled = |dir: &std::path::Path| {
            let mut path = dir.as_os_str().to_owned();
            path.push(suffix);
            std::path::PathBuf::from(path)
        };
        assert!(matches!(
            termoth_adapters::validate_real_directory(&spelled(&link)),
            Err(AdapterError::UnsafePath { .. })
        ));
        termoth_adapters::validate_real_directory(&spelled(&real))?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn pack_watch_paths_cannot_leave_their_root_through_links() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new("pack-escape")?;
    let base = tmp.path();
    let (packs, root, outside) = (base.join("packs"), base.join("ws"), base.join("outside"));
    for dir in [&packs, &root, &outside] {
        fs::create_dir_all(dir)?;
    }
    fs::write(outside.join("d.md"), "- Outside question\n")?;
    std::os::unix::fs::symlink(&outside, root.join("linked"))?;
    std::os::unix::fs::symlink(outside.join("d.md"), root.join("soft.md"))?;
    fs::hard_link(outside.join("d.md"), root.join("hard.md"))?;
    fs::write(root.join("own.md"), "- Own question\n")?;
    // A root may itself be a link, and names the same directory as its target.
    let alias = base.join("alias");
    std::os::unix::fs::symlink(&root, &alias)?;
    for (id, path) in [
        ("a", "linked/d.md"),
        ("b", "soft.md"),
        ("c", "hard.md"),
        ("d", "own.md"),
    ] {
        fs::write(
            packs.join(format!("{id}.toml")),
            format!(
                "[pack]\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1\"\n\
                 [[watch_files]]\nkind = \"decisions\"\npath = \"{path}\"\n"
            ),
        )?;
    }

    let roots = [alias.clone(), root.clone(), base.join("missing")];
    let scan = scan_packs(&packs, &roots, &[], 1, &Redactor::new()?);

    // The own file, listed once for both names, and one notice. Nothing from outside.
    let listed: Vec<_> = scan
        .asks
        .iter()
        .map(|ask| (ask.summary.title.as_str(), ask.roots.clone()))
        .collect();
    assert_eq!(
        listed,
        [
            (
                "Workflow packs: 3 watched files not read in 3 packs",
                Vec::new()
            ),
            ("[pack d] Own question", vec![alias, root]),
        ]
    );
    assert_eq!(scan.packs.len(), 4);
    assert!(
        scan.packs
            .iter()
            .take(3)
            .all(|pack| pack.detail.contains("not permitted")),
        "every refusal must be reported"
    );
    Ok(())
}
