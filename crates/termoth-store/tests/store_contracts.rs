#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use termoth_store::{
    AgentTag, ApprovalOutcome, ApprovalRiskLevel, CURRENT_SCHEMA_VERSION, EventPrefix, HookPoint,
    HookSource, MAX_PENDING_ASKS, NOT_KEPT, NewApprovalRecord, NewCommandBlock, NewHookEventRecord,
    NewNotification, NewPane, NewProject, NewTimelineEventRecord, NewWorkspace,
    NotificationSeverity, NotificationSource, PaneStatus, RowId, Store, StoreError, TimelineActor,
    TimelineBody, TimelineEventId, TimelineKind, TimelineLabel, ToolName,
};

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
            "termoth-store-{label}-{}-{nanos}-{seq}",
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

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

#[test]
fn schema_migrations_cascades_and_owner_only_permissions_contract() -> Result<(), Box<dyn Error>> {
    // Relative and bare database paths must be refused fail-closed before touching the filesystem.
    assert!(matches!(
        Store::open(Path::new("state.db")),
        Err(StoreError::UnsafePath { .. })
    ));
    assert!(matches!(
        Store::open(Path::new("relative/state.db")),
        Err(StoreError::UnsafePath { .. })
    ));

    let temp = TempDir::new("migrations")?;
    let state_dir = temp.path().join("nested").join("termoth-state");
    let db_path = state_dir.join("state.db");

    {
        let store = Store::open(&db_path)?;
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        assert_eq!(store.path(), Some(db_path.as_path()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let dir_mode = fs::symlink_metadata(&state_dir)?.permissions().mode() & 0o7777;
            assert_eq!(dir_mode, 0o700, "parent directory must be owner-only 0o700");

            let db_mode = fs::symlink_metadata(&db_path)?.permissions().mode() & 0o7777;
            assert_eq!(db_mode, 0o600, "database file must be owner-only 0o600");

            for suffix in ["-wal", "-shm"] {
                let sidecar = sidecar_path(&db_path, suffix);
                if sidecar.exists() {
                    let mode = fs::symlink_metadata(&sidecar)?.permissions().mode() & 0o7777;
                    assert_eq!(mode, 0o600, "SQLite sidecar `{suffix}` must be 0o600");
                }
            }
        }

        // Foreign keys must reject orphan workspaces referencing a nonexistent project.
        let orphan_ws = NewWorkspace {
            id: RowId::Fixed("ws-orphan"),
            project_id: RowId::Fixed("proj-missing"),
            name: "Orphan",
            layout_json: "{}",
            active_pane_id: None,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        assert!(matches!(
            store.upsert_workspace(&orphan_ws),
            Err(StoreError::Sqlite(_))
        ));

        // Populate project -> workspace -> pane -> command_blocks + notifications.
        let mut project = NewProject {
            id: RowId::Fixed("proj-1"),
            name: "Termoth",
            root_path: "/workspace/termoth",
            default_shell: Some("/bin/zsh"),
            sort_order: 1,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        store.upsert_project(&project)?;

        let workspace = NewWorkspace {
            id: RowId::Fixed("ws-1"),
            project_id: project.id,
            name: "Main",
            layout_json: r#"{"split":"horizontal"}"#,
            active_pane_id: Some(RowId::Fixed("pane-1")),
            created_at_ms: 1_100,
            updated_at_ms: 1_100,
        };
        store.upsert_workspace(&workspace)?;

        let pane = NewPane {
            id: RowId::Fixed("pane-1"),
            workspace_id: workspace.id,
            status: PaneStatus::Working,
            exit_code: None,
            created_at_ms: 1200,
            updated_at_ms: 1200,
            closed_at_ms: None,
        };
        store.upsert_pane(&pane)?;

        let pane_two = NewPane {
            id: RowId::Fixed("pane-2"),
            workspace_id: workspace.id,
            status: PaneStatus::Idle,
            exit_code: None,
            created_at_ms: 1250,
            updated_at_ms: 1250,
            closed_at_ms: None,
        };
        store.upsert_pane(&pane_two)?;

        // Upserting the parent project must update in place and NEVER trigger ON DELETE CASCADE.
        project.name = "Termoth Core";
        project.updated_at_ms = 1_300;
        store.upsert_project(&project)?;
        assert!(store.get_workspace("ws-1")?.is_some());
        assert!(store.get_pane("pane-1")?.is_some());
        assert!(store.get_pane("pane-2")?.is_some());

        // Populate 3 command blocks on each of 2 panes to verify PARTITION BY pane_id pruning.
        for idx in 0..3 {
            let block_one = store.insert_command_block(&NewCommandBlock {
                pane_id: pane.id,
                exit_code: Some(0),
                started_at_ms: 2_000 + idx,
                finished_at_ms: Some(2_010 + idx),
            })?;
            assert!(store.finish_command_block(block_one.id, Some(0), 2_020 + idx)?);

            let block_two = store.insert_command_block(&NewCommandBlock {
                pane_id: pane_two.id,
                exit_code: Some(0),
                started_at_ms: 2_100 + idx,
                finished_at_ms: Some(2_110 + idx),
            })?;
            assert!(store.finish_command_block(block_two.id, Some(0), 2_120 + idx)?);
        }
        assert_eq!(store.prune_command_blocks(1)?, 4);
        let remaining_blocks_one = store.list_command_blocks("pane-1", 10)?;
        assert_eq!(remaining_blocks_one.len(), 1);
        assert_eq!(remaining_blocks_one[0].started_at_ms, 2_002);
        let remaining_blocks_two = store.list_command_blocks("pane-2", 10)?;
        assert_eq!(remaining_blocks_two.len(), 1);
        assert_eq!(remaining_blocks_two[0].started_at_ms, 2_102);

        // Deleting an active pane must clear workspace.active_pane_id and cascade its blocks.
        assert!(store.set_workspace_active_pane("ws-1", Some(RowId::Fixed("pane-2")), 1_400)?);
        assert_eq!(
            store.get_workspace("ws-1")?.and_then(|w| w.active_pane_id),
            Some("pane-2".to_owned())
        );
        assert!(store.delete_pane("pane-2")?);
        assert!(store.get_pane("pane-2")?.is_none());
        assert!(store.list_command_blocks("pane-2", 10)?.is_empty());
        assert_eq!(
            store.get_workspace("ws-1")?.and_then(|w| w.active_pane_id),
            None
        );

        for idx in 0..3 {
            store.insert_notification(&NewNotification {
                pane_id: Some(pane.id),
                source: NotificationSource::Osc9,
                severity: NotificationSeverity::Info,
                created_at_ms: 3_000 + idx,
            })?;
        }
        assert_eq!(store.prune_notifications(1)?, 2);
        let surviving_notifs = store.list_notifications(10)?;
        assert_eq!(surviving_notifs.len(), 1);
        let notif_id = surviving_notifs[0].id;
        assert!(store.mark_notification_read(notif_id, 4_000)?);
        assert!(store.mark_notification_read(notif_id, 5_000)?);
        assert!(store.mark_notification_resolved(notif_id, 4_100)?);
        assert!(store.mark_notification_resolved(notif_id, 5_100)?);
        let audited_notifs = store.list_notifications(10)?;
        assert_eq!(audited_notifs[0].read_at_ms, Some(4_000));
        assert_eq!(audited_notifs[0].resolved_at_ms, Some(4_100));
    }

    // Re-opening the same DB must be idempotent and preserve persisted state.
    {
        let reopened = Store::open(&db_path)?;
        assert_eq!(reopened.schema_version()?, CURRENT_SCHEMA_VERSION);
        assert_eq!(
            reopened.get_project("proj-1")?.map(|p| p.name),
            Some("Termoth Core".to_owned())
        );
        assert_eq!(reopened.list_command_blocks("pane-1", 10)?.len(), 1);

        // Deleting the project must cascade across workspaces, panes, and command_blocks.
        assert!(reopened.delete_project("proj-1")?);
        assert!(reopened.get_workspace("ws-1")?.is_none());
        assert!(reopened.get_pane("pane-1")?.is_none());
        assert!(reopened.list_command_blocks("pane-1", 10)?.is_empty());
    }

    // On Unix, overly permissive existing modes must be hardened back to 0o700 / 0o600
    // and symlinks must be refused fail-closed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o755))?;
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o644))?;
        for suffix in ["-wal", "-shm"] {
            let sidecar = sidecar_path(&db_path, suffix);
            if sidecar.exists() {
                fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o644))?;
            }
        }

        let hardened = Store::open(&db_path)?;
        drop(hardened);

        assert_eq!(
            fs::symlink_metadata(&state_dir)?.permissions().mode() & 0o7777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&db_path)?.permissions().mode() & 0o7777,
            0o600
        );
        for suffix in ["-wal", "-shm"] {
            let sidecar = sidecar_path(&db_path, suffix);
            if sidecar.exists() {
                assert_eq!(
                    fs::symlink_metadata(&sidecar)?.permissions().mode() & 0o7777,
                    0o600
                );
            }
        }

        let link_path = state_dir.join("symlink-state.db");
        symlink(&db_path, &link_path)?;
        assert!(matches!(
            Store::open(&link_path),
            Err(StoreError::UnsafePath { .. })
        ));

        let hardlink_path = state_dir.join("hardlink-state.db");
        fs::hard_link(&db_path, &hardlink_path)?;
        assert!(matches!(
            Store::open(&hardlink_path),
            Err(StoreError::UnsafePath { .. })
        ));
        assert!(matches!(
            Store::open(&db_path),
            Err(StoreError::UnsafePath { .. })
        ));
        fs::remove_file(&hardlink_path)?;
    }

    // A fresh rollback-mode database written by a newer schema version must be rejected
    // fail-closed without switching journal_mode to WAL or mutating a single byte.
    let future_version = CURRENT_SCHEMA_VERSION + 98;
    let future_db_path = state_dir.join("future-rollback.db");
    {
        let raw = Connection::open(&future_db_path)?;
        raw.pragma_update(None, "user_version", future_version)?;
        raw.execute_batch("CREATE TABLE sentinel (x INTEGER) STRICT;")?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&future_db_path, fs::Permissions::from_mode(0o600))?;
    }
    let bytes_before = fs::read(&future_db_path)?;

    let err = Store::open(&future_db_path)
        .err()
        .ok_or("expected Store::open to reject future user_version")?;
    assert!(
        matches!(
            err,
            StoreError::NewerSchemaVersion {
                found,
                supported: CURRENT_SCHEMA_VERSION
            } if found == future_version
        ),
        "unexpected error for future schema version: {err}"
    );
    assert_eq!(
        fs::read(&future_db_path)?,
        bytes_before,
        "future-version database bytes must not be mutated"
    );
    assert!(
        !sidecar_path(&future_db_path, "-wal").exists(),
        "future-version database must not be switched to WAL"
    );

    {
        let raw_verify = Connection::open(&future_db_path)?;
        let persisted_version: i32 = raw_verify.pragma_query_one(None, "user_version")?;
        assert_eq!(persisted_version, future_version);
        let journal_mode: String = raw_verify.pragma_query_one(None, "journal_mode")?;
        assert!(!journal_mode.eq_ignore_ascii_case("wal"));
    }

    Ok(())
}

#[test]
fn writes_keep_only_closed_values_and_leave_old_approvals_as_they_are() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new("closed-values")?;
    let db_path = temp.path().join("closed").join("state.db");
    drop(Store::open(&db_path)?);

    // Rows as an older version wrote them, one approval still pending.
    let raw = Connection::open(&db_path)?;
    raw.execute_batch(
        "INSERT INTO projects VALUES ('p', 'Default', '.', NULL, 0, 1, 1);
         INSERT INTO workspaces VALUES ('w', 'p', 'Default', '{}', NULL, 1, 1);
         INSERT INTO panes VALUES ('pane-1', 'w', 'old title', '/old', 'old shell', 'idle', NULL, 1, 1, NULL);",
    )?;
    raw.execute(
        "INSERT INTO approvals (
             approval_id, agent_kind, hook_event, summary, redacted_command, payload_sha256,
             risk_level, reason, created_at_ms, deadline_ms
         ) VALUES (1, 'old-agent', 'PreToolUse', 'Bash: old text', 'old text', ?1, 'normal',
                   'old text', 1, 2)",
        params![[0x11_u8; 32].as_slice()],
    )?;
    drop(raw);

    let store = Store::open(&db_path)?;
    let pane = |id: u64| NewPane {
        id: RowId::Pane(id),
        workspace_id: RowId::Fixed("w"),
        status: PaneStatus::Working,
        exit_code: None,
        created_at_ms: 2,
        updated_at_ms: 2,
        closed_at_ms: None,
    };
    store.upsert_pane(&pane(1))?;
    store.upsert_pane(&pane(2))?;
    // A reused pane id is a new pane: it must not inherit the old pane's text.
    for pane_id in ["pane-1", "pane-2"] {
        let row = store.get_pane(pane_id)?.ok_or("expected the pane")?;
        assert_eq!(
            (row.title.as_str(), row.cwd.as_str(), row.shell.as_str()),
            (NOT_KEPT, NOT_KEPT, NOT_KEPT)
        );
    }

    // The hook event of an old approval must not copy its text into a new row.
    assert_eq!(store.supersede_stale_pending_approvals(3)?.resolved, 1);
    let events = store.list_hook_events(10)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].agent_kind, "other");
    assert_eq!(events[0].hook_name, "other:PreToolUse");
    assert_eq!(events[0].detail, format!("Bash: {NOT_KEPT}"));

    let approval = store.get_approval(1)?.ok_or("expected the old approval")?;
    assert_eq!(approval.redacted_command, "old text");
    assert!(!format!("{approval:?}").contains("old text"));

    assert_eq!(
        ToolName::from_summary("PreToolUse Read /x").as_str(),
        "Read"
    );
    assert_eq!(ToolName::from_summary("unknown: text"), ToolName::OTHER);
    assert_eq!(
        ToolName::from_summary("[in: /a[1]] [not shown: hidden characters] Bash: ls").as_str(),
        "Bash"
    );
    assert_eq!(HookSource::parse("a:b").to_string(), "other:other");
    assert_eq!(HookSource::parse("free text").to_string(), "hook");

    Ok(())
}

#[test]
fn schema_v1_to_v2_upgrade_preserves_existing_rows() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new("v1-upgrade")?;
    let state_dir = temp.path().join("termoth-v1");
    fs::create_dir_all(&state_dir)?;
    let db_path = state_dir.join("state.db");

    // Create a genuine v1 SQLite database populated with v1 rows before opening with v2 Store.
    {
        let raw = Connection::open(&db_path)?;
        raw.pragma_update(None, "foreign_keys", "ON")?;
        raw.execute_batch(
            "CREATE TABLE projects (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 root_path TEXT NOT NULL,
                 default_shell TEXT,
                 sort_order INTEGER NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             ) STRICT;
             CREATE TABLE workspaces (
                 id TEXT PRIMARY KEY,
                 project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 name TEXT NOT NULL,
                 layout_json TEXT NOT NULL,
                 active_pane_id TEXT,
                 created_at_ms INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             ) STRICT;
             CREATE TABLE panes (
                 id TEXT PRIMARY KEY,
                 workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
                 title TEXT NOT NULL,
                 cwd TEXT NOT NULL,
                 shell TEXT NOT NULL,
                 status TEXT NOT NULL,
                 exit_code INTEGER,
                 created_at_ms INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL,
                 closed_at_ms INTEGER
             ) STRICT;
             CREATE TABLE command_blocks (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 pane_id TEXT NOT NULL REFERENCES panes(id) ON DELETE CASCADE,
                 command_redacted TEXT NOT NULL,
                 cwd TEXT NOT NULL,
                 exit_code INTEGER,
                 started_at_ms INTEGER NOT NULL,
                 finished_at_ms INTEGER
             ) STRICT;
             CREATE TABLE notifications (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 pane_id TEXT,
                 source TEXT NOT NULL,
                 severity TEXT NOT NULL,
                 title_redacted TEXT NOT NULL,
                 body_redacted TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 read_at_ms INTEGER,
                 resolved_at_ms INTEGER
             ) STRICT;
             INSERT INTO projects (id, name, root_path, default_shell, sort_order, created_at_ms, updated_at_ms)
                 VALUES ('proj-v1', 'Legacy Project', '/workspace/legacy', '/bin/zsh', 7, 1000, 1010);
             INSERT INTO workspaces (id, project_id, name, layout_json, active_pane_id, created_at_ms, updated_at_ms)
                 VALUES ('ws-v1', 'proj-v1', 'Primary', '{\"split\":\"none\"}', 'pane-v1', 1020, 1030);
             INSERT INTO panes (id, workspace_id, title, cwd, shell, status, exit_code, created_at_ms, updated_at_ms, closed_at_ms)
                 VALUES ('pane-v1', 'ws-v1', 'editor', '/workspace/legacy', '/bin/zsh', 'working', NULL, 1040, 1050, NULL);
             INSERT INTO command_blocks (pane_id, command_redacted, cwd, exit_code, started_at_ms, finished_at_ms)
                 VALUES ('pane-v1', 'cargo check', '/workspace/legacy', 0, 1060, 1070);
             INSERT INTO notifications (pane_id, source, severity, title_redacted, body_redacted, created_at_ms, read_at_ms, resolved_at_ms)
                 VALUES ('pane-v1', 'shell', 'info', 'Ready', 'Build green', 1080, NULL, NULL);",
        )?;
        raw.pragma_update(None, "user_version", 1)?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600))?;
    }

    // Re-open with v2 Store and verify seamless upgrade without losing v1 rows.
    {
        let store = Store::open(&db_path)?;
        assert_eq!(store.schema_version()?, 2);

        let project = store
            .get_project("proj-v1")?
            .ok_or("expected v1 project to survive upgrade")?;
        assert_eq!(project.name, "Legacy Project");
        assert_eq!(project.sort_order, 7);

        let workspace = store
            .get_workspace("ws-v1")?
            .ok_or("expected v1 workspace to survive upgrade")?;
        assert_eq!(workspace.active_pane_id.as_deref(), Some("pane-v1"));

        let pane = store
            .get_pane("pane-v1")?
            .ok_or("expected v1 pane to survive upgrade")?;
        assert_eq!(pane.title, "editor");
        assert_eq!(pane.status, PaneStatus::Working);

        let blocks = store.list_command_blocks("pane-v1", 10)?;
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].command_redacted, "cargo check");

        let notifs = store.list_notifications(10)?;
        assert_eq!(notifs.len(), 1);
        assert_eq!(notifs[0].title_redacted, "Ready");

        // All three new v2 tables must be immediately usable after migration.
        store.record_approval(&NewApprovalRecord {
            approval_id: 1,
            pane_id: Some(11),
            agent: AgentTag::Claude,
            hook_point: HookPoint::PreToolUse,
            tool: ToolName::OTHER,
            payload_sha256: [0x11; 32],
            risk_level: ApprovalRiskLevel::Normal,
            created_at_ms: 2_000,
            deadline_ms: 3_000,
        })?;
        assert!(store.insert_timeline_event(&NewTimelineEventRecord {
            event_id: TimelineEventId {
                prefix: EventPrefix::Hook,
                timestamp_ms: 2_010,
                seq: 1,
            },
            pane_id: Some(11),
            actor: TimelineActor::System,
            kind: TimelineKind::StatusChange,
            title: TimelineLabel::Tool(ToolName::OTHER),
            body: TimelineBody::NotKept,
            diff_origin: None,
            diff_additions: 0,
            diff_deletions: 0,
            timestamp_ms: 2_010,
        })?);
        store.record_hook_event(&NewHookEventRecord {
            pane_id: Some(11),
            source: HookSource::Agent(AgentTag::Claude, HookPoint::PostToolUse),
            tool: None,
            exit_code: Some(0),
            duration_ms: Some(12),
            outcome: Some(ApprovalOutcome::Approved),
            timestamp_ms: 2_020,
        })?;
    }

    // Re-opening a second time must be idempotent and report PRAGMA user_version == 2.
    {
        let reopened = Store::open(&db_path)?;
        assert_eq!(reopened.schema_version()?, 2);
        assert_eq!(reopened.list_pending_approvals(10)?.len(), 1);
        assert_eq!(reopened.list_timeline_events(None, 10)?.len(), 1);
        assert_eq!(reopened.list_hook_events(10)?.len(), 1);
    }
    {
        let raw_verify = Connection::open(&db_path)?;
        let persisted_version: i32 = raw_verify.pragma_query_one(None, "user_version")?;
        assert_eq!(persisted_version, 2);
    }

    Ok(())
}

#[test]
fn approval_cas_enforces_digest_matching_and_single_resolution() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new("cas-approvals")?;
    let db_path = temp.path().join("cas").join("state.db");
    let store = Store::open(&db_path)?;

    let expected_digest = [0x42u8; 32];
    let wrong_digest = [0x99u8; 32];

    store.record_approval(&NewApprovalRecord {
        approval_id: 7,
        pane_id: Some(3),
        agent: AgentTag::Codex,
        hook_point: HookPoint::PreToolUse,
        tool: ToolName::OTHER,
        payload_sha256: expected_digest,
        risk_level: ApprovalRiskLevel::Elevated,
        created_at_ms: 10_000,
        deadline_ms: 70_000,
    })?;

    // Also insert an unbound (pane_id = None) pending approval to verify ordering and pane_id NULL.
    store.record_approval(&NewApprovalRecord {
        approval_id: 8,
        pane_id: None,
        agent: AgentTag::Claude,
        hook_point: HookPoint::PreToolUse,
        tool: ToolName::OTHER,
        payload_sha256: [0x24u8; 32],
        risk_level: ApprovalRiskLevel::Critical,
        created_at_ms: 10_050,
        deadline_ms: 70_050,
    })?;

    let pending_before = store.list_pending_approvals(MAX_PENDING_ASKS + 50)?;
    assert_eq!(pending_before.len(), 2);
    assert_eq!(pending_before[0].approval_id, 7);
    assert_eq!(pending_before[1].approval_id, 8);
    assert_eq!(pending_before[1].pane_id, None);
    assert!(store.list_pending_approvals(0)?.is_empty());

    // Wrong SHA-256 digest MUST return Ok(false) and leave approval 7 untouched & pending.
    let wrong_applied =
        store.resolve_approval_cas(7, &wrong_digest, ApprovalOutcome::Approved, 11_000)?;
    assert!(!wrong_applied);
    let still_pending = store
        .get_approval(7)?
        .ok_or("expected approval 7 to exist after failed CAS")?;
    assert_eq!(still_pending.outcome, None);
    assert_eq!(still_pending.resolution_reason, None);
    assert_eq!(still_pending.resolved_at_ms, None);

    // Matching SHA-256 digest MUST return Ok(true) and persist outcome and timestamp.
    let right_applied =
        store.resolve_approval_cas(7, &expected_digest, ApprovalOutcome::Approved, 12_000)?;
    assert!(right_applied);

    let resolved = store
        .get_approval(7)?
        .ok_or("expected approval 7 to exist after CAS resolve")?;
    assert_eq!(resolved.outcome, Some(ApprovalOutcome::Approved));
    assert_eq!(resolved.resolution_reason, None);
    assert_eq!(resolved.resolved_at_ms, Some(12_000));

    // Pending list must now omit the resolved row.
    let pending_after = store.list_pending_approvals(10)?;
    assert_eq!(pending_after.len(), 1);
    assert_eq!(pending_after[0].approval_id, 8);

    // Second resolve attempt (even with exact matching SHA-256) MUST fail immutably.
    let second_applied =
        store.resolve_approval_cas(7, &expected_digest, ApprovalOutcome::Denied, 13_000)?;
    assert!(!second_applied);

    let immutable = store
        .get_approval(7)?
        .ok_or("expected approval 7 to remain intact")?;
    assert_eq!(immutable.outcome, Some(ApprovalOutcome::Approved));
    assert_eq!(immutable.resolved_at_ms, Some(12_000));

    // SQLite CHECK(length(payload_sha256) = 32) must reject malformed digest lengths fail-closed.
    drop(store);
    let raw_conn = Connection::open(&db_path)?;
    let bad_blob = [0xAAu8; 31];
    let check_err = raw_conn.execute(
        "INSERT INTO approvals (
             approval_id, pane_id, agent_kind, hook_event, summary, redacted_command,
             payload_sha256, risk_level, reason, outcome, resolution_reason,
             created_at_ms, deadline_ms, resolved_at_ms
         ) VALUES (99, NULL, 'claude', 'PreToolUse', 'bad', 'cmd', ?1, 'normal', 'r', NULL, NULL, 1, 2, NULL)",
        params![bad_blob.as_slice()],
    );
    assert!(
        check_err.is_err(),
        "CHECK(length(payload_sha256) = 32) must reject non-32-byte digests"
    );

    let half_resolved_err = raw_conn.execute(
        "INSERT INTO approvals (
             approval_id, pane_id, agent_kind, hook_event, summary, redacted_command,
             payload_sha256, risk_level, reason, outcome, resolution_reason,
             created_at_ms, deadline_ms, resolved_at_ms
         ) VALUES (100, NULL, 'claude', 'PreToolUse', 'bad', 'cmd', ?1, 'normal', 'r', 'approved', NULL, 1, 2, NULL)",
        params![expected_digest.as_slice()],
    );
    assert!(
        half_resolved_err.is_err(),
        "CHECK((outcome IS NULL) = (resolved_at_ms IS NULL)) must reject half-resolved rows"
    );

    let bad_deadline_err = raw_conn.execute(
        "INSERT INTO approvals (
             approval_id, pane_id, agent_kind, hook_event, summary, redacted_command,
             payload_sha256, risk_level, reason, outcome, resolution_reason,
             created_at_ms, deadline_ms, resolved_at_ms
         ) VALUES (101, NULL, 'claude', 'PreToolUse', 'bad', 'cmd', ?1, 'normal', 'r', NULL, NULL, 10, 5, NULL)",
        params![expected_digest.as_slice()],
    );
    assert!(
        bad_deadline_err.is_err(),
        "CHECK(deadline_ms >= created_at_ms) must reject inverted deadlines"
    );

    Ok(())
}

#[test]
fn v2_dedup_bounded_retention_and_hook_quotas() -> Result<(), Box<dyn Error>> {
    let digest = [0x5au8; 32];
    let event = |idx: u64| NewTimelineEventRecord {
        event_id: TimelineEventId {
            prefix: EventPrefix::Hook,
            timestamp_ms: 0,
            seq: idx,
        },
        pane_id: Some(if idx.is_multiple_of(2) { 20 } else { 10 }),
        actor: TimelineActor::Hook,
        kind: TimelineKind::Hook,
        title: TimelineLabel::Hook(HookSource::Bell),
        body: TimelineBody::NotKept,
        diff_origin: None,
        diff_additions: 0,
        diff_deletions: 0,
        timestamp_ms: 1_000 + idx * 100,
    };
    let hook = |idx: i32, outcome, timestamp_ms| NewHookEventRecord {
        pane_id: None,
        source: HookSource::Agent(AgentTag::Claude, HookPoint::PostToolUse),
        tool: None,
        exit_code: Some(idx),
        duration_ms: None,
        outcome,
        timestamp_ms,
    };

    // Verify automatic bounded retention + chronological ordering + pane filtering.
    assert!(matches!(
        Store::open_in_memory()?.with_retention_limits(0, 2),
        Err(StoreError::InvalidArgument(_))
    ));
    let bounded = Store::open_in_memory()?.with_retention_limits(3, 2)?;
    for idx in 1..=5u64 {
        assert!(bounded.insert_timeline_event(&event(idx))?);
    }
    assert!(
        !bounded.insert_timeline_event(&event(5))?,
        "duplicate event_id must return Ok(false)"
    );

    // Only the 3 newest events (evt-3, evt-4, evt-5) must remain, returned chronologically.
    let surviving_timeline = bounded.list_timeline_events(None, 10)?;
    let surviving_ids: Vec<&str> = surviving_timeline
        .iter()
        .map(|ev| ev.event_id.as_str())
        .collect();
    assert_eq!(surviving_ids, ["hook-0-3", "hook-0-4", "hook-0-5"]);

    // Pane filtering + limit window must return the most recent N for that pane chronologically.
    let pane10_latest = bounded.list_timeline_events(Some(10), 1)?;
    assert_eq!(pane10_latest.len(), 1);
    assert_eq!(pane10_latest[0].event_id, "hook-0-5");
    let pane10_all = bounded.list_timeline_events(Some(10), 10)?;
    let pane10_ids: Vec<&str> = pane10_all.iter().map(|ev| ev.event_id.as_str()).collect();
    assert_eq!(pane10_ids, ["hook-0-3", "hook-0-5"]);
    assert!(bounded.list_timeline_events(None, 0)?.is_empty());

    for idx in 1..=4 {
        let approved = Some(ApprovalOutcome::Approved);
        bounded.record_hook_event(&hook(
            idx,
            approved,
            2_000 + u64::from(idx.unsigned_abs()) * 100,
        ))?;
    }
    let exit_codes: Vec<Option<i32>> = bounded
        .list_hook_events(10)?
        .iter()
        .map(|ev| ev.exit_code)
        .collect();
    assert_eq!(exit_codes, [Some(4), Some(3)]);
    assert!(bounded.list_hook_events(0)?.is_empty());

    // External events, however they are dated, never evict an approval event.
    bounded.record_approval(&NewApprovalRecord {
        approval_id: 1,
        pane_id: None,
        agent: AgentTag::Claude,
        hook_point: HookPoint::PreToolUse,
        tool: ToolName::OTHER,
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        created_at_ms: 1,
        deadline_ms: 2,
    })?;
    assert!(bounded.resolve_approval_cas(1, &digest, ApprovalOutcome::Approved, 2)?);
    // Descending future dates: eviction follows insertion order.
    for idx in 1..=3_i32 {
        let timestamp_ms = 9_000_000 - u64::from(idx.unsigned_abs());
        bounded.record_hook_event(&hook(10 + idx, None, timestamp_ms))?;
    }
    let events = bounded.list_hook_events(10)?;
    let exit_codes: Vec<Option<i32>> = events.iter().map(|ev| ev.exit_code).collect();
    // The approval-class quota of 2 still holds event 4 beside the approval.
    assert_eq!(exit_codes, [Some(12), Some(13), Some(4), None]);
    assert_eq!(events[3].hook_name, "claude:PreToolUse");

    Ok(())
}

#[test]
fn prune_resolved_approvals_removes_oldest_resolved_and_preserves_pending()
-> Result<(), Box<dyn Error>> {
    let store = Store::open_in_memory()?;
    let digest = [0x33u8; 32];

    // Pending rows (including one older than every resolved row) must never be pruned.
    for (approval_id, created_at_ms) in [(1u64, 100u64), (2, 500)] {
        store.record_approval(&NewApprovalRecord {
            approval_id,
            pane_id: Some(1),
            agent: AgentTag::Claude,
            hook_point: HookPoint::PreToolUse,
            tool: ToolName::OTHER,
            payload_sha256: digest,
            risk_level: ApprovalRiskLevel::Normal,
            created_at_ms,
            deadline_ms: created_at_ms + 60_000,
        })?;
    }

    for (approval_id, created_at_ms, resolved_at_ms) in [
        (10u64, 200u64, 1_000u64),
        (11, 210, 3_000),
        (12, 220, 2_000),
        (13, 230, 2_500),
    ] {
        store.record_approval(&NewApprovalRecord {
            approval_id,
            pane_id: Some(1),
            agent: AgentTag::Codex,
            hook_point: HookPoint::PreToolUse,
            tool: ToolName::OTHER,
            payload_sha256: digest,
            risk_level: ApprovalRiskLevel::Elevated,
            created_at_ms,
            deadline_ms: created_at_ms + 60_000,
        })?;
        assert!(store.resolve_approval_cas(
            approval_id,
            &digest,
            ApprovalOutcome::Approved,
            resolved_at_ms,
        )?);
    }

    assert_eq!(store.prune_resolved_approvals(2)?, 2);
    assert!(store.get_approval(10)?.is_none());
    assert!(store.get_approval(12)?.is_none());
    assert!(store.get_approval(11)?.is_some());
    assert!(store.get_approval(13)?.is_some());

    let pending_after_first = store.list_pending_approvals(10)?;
    let pending_ids: Vec<u64> = pending_after_first
        .iter()
        .map(|row| row.approval_id)
        .collect();
    assert_eq!(pending_ids, [1, 2]);

    assert_eq!(store.prune_resolved_approvals(0)?, 2);
    assert!(store.get_approval(11)?.is_none());
    assert!(store.get_approval(13)?.is_none());

    let pending_after_zero = store.list_pending_approvals(10)?;
    let pending_ids_zero: Vec<u64> = pending_after_zero
        .iter()
        .map(|row| row.approval_id)
        .collect();
    assert_eq!(pending_ids_zero, [1, 2]);

    // Replaying an evicted approval_id (or any ID <= watermark) MUST fail fail-closed.
    for replayed_id in [0u64, 2, 10, 13] {
        let replay_err = store.record_approval(&NewApprovalRecord {
            approval_id: replayed_id,
            pane_id: Some(1),
            agent: AgentTag::Codex,
            hook_point: HookPoint::PreToolUse,
            tool: ToolName::OTHER,
            payload_sha256: [0x99u8; 32],
            risk_level: ApprovalRiskLevel::Critical,
            created_at_ms: 4_000,
            deadline_ms: 64_000,
        });
        assert!(
            matches!(replay_err, Err(StoreError::InvalidArgument(_))),
            "replaying approval_id {replayed_id} must be rejected: {replay_err:?}"
        );
    }
    assert!(store.get_approval(10)?.is_none());
    assert!(store.get_approval(13)?.is_none());

    // Inverted deadline_ms < created_at_ms must be rejected without advancing the watermark.
    let bad_deadline_err = store.record_approval(&NewApprovalRecord {
        approval_id: 14,
        pane_id: Some(1),
        agent: AgentTag::Codex,
        hook_point: HookPoint::PreToolUse,
        tool: ToolName::OTHER,
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        created_at_ms: 5_000,
        deadline_ms: 4_999,
    });
    assert!(matches!(
        bad_deadline_err,
        Err(StoreError::InvalidArgument(_))
    ));

    // Strictly newer approval_id with valid deadline_ms >= created_at_ms still succeeds.
    store.record_approval(&NewApprovalRecord {
        approval_id: 14,
        pane_id: Some(1),
        agent: AgentTag::Codex,
        hook_point: HookPoint::PreToolUse,
        tool: ToolName::OTHER,
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        created_at_ms: 5_000,
        deadline_ms: 5_000,
    })?;
    assert!(store.get_approval(14)?.is_some());

    Ok(())
}

#[test]
fn each_final_approval_state_writes_one_hook_event() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new("approval-hook-events")?;
    let db_path = temp.path().join("events").join("state.db");
    let store = Store::open(&db_path)?;
    let racer = Store::open(&db_path)?;
    let digest = [0x11u8; 32];
    let record = |approval_id: u64| NewApprovalRecord {
        approval_id,
        pane_id: Some(3),
        agent: AgentTag::Claude,
        hook_point: HookPoint::PreToolUse,
        tool: ToolName::OTHER,
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        created_at_ms: 1_000,
        deadline_ms: 60_000,
    };

    let outcomes = [
        ApprovalOutcome::Approved,
        ApprovalOutcome::Denied,
        ApprovalOutcome::TimedOut,
        ApprovalOutcome::Superseded,
    ];
    for (approval_id, outcome) in (1u64..).zip(outcomes) {
        store.record_approval(&record(approval_id))?;
        let first = store.resolve_approval_cas_waited(
            approval_id,
            &digest,
            outcome,
            2_000 + approval_id,
            Some(40 + approval_id),
        )?;
        assert_eq!(first.resolved, 1);
        assert!(first.event_error.is_none());
        // The losing resolver of the race writes nothing.
        assert!(!racer.resolve_approval_cas(
            approval_id,
            &digest,
            ApprovalOutcome::Approved,
            3_000,
        )?);
    }

    // A restart closes the orphan once; its wait length is unknown.
    store.record_approval(&record(5))?;
    assert_eq!(store.supersede_stale_pending_approvals(4_000)?.resolved, 1);
    assert_eq!(racer.supersede_stale_pending_approvals(5_000)?.resolved, 0);

    let events = store.list_hook_events(10)?;
    let seen: Vec<(Option<&str>, Option<u64>)> = events
        .iter()
        .map(|ev| (ev.outcome.as_deref(), ev.duration_ms))
        .collect();
    assert_eq!(
        seen,
        [
            (Some("superseded"), None),
            (Some("superseded"), Some(44)),
            (Some("timed_out"), Some(43)),
            (Some("denied"), Some(42)),
            (Some("approved"), Some(41)),
        ]
    );
    for ev in &events {
        assert_eq!(ev.exit_code, None);
        assert_eq!(ev.detail, format!("other: {NOT_KEPT}"));
    }

    // A failing event write must not hold back the decision. The store runs no trigger, so the
    // table is replaced by one with a required column that no insert fills.
    let refuse_hook_events = |conflict: &str| {
        Connection::open(&db_path).and_then(|raw| {
            raw.execute_batch(&format!(
                "DROP TABLE hook_events;
                 CREATE TABLE hook_events (
                     seq INTEGER PRIMARY KEY AUTOINCREMENT, pane_id, agent_kind, hook_name,
                     detail, exit_code, duration_ms, outcome, timestamp_ms,
                     refused TEXT NOT NULL ON CONFLICT {conflict});"
            ))
        })
    };
    refuse_hook_events("ABORT")?;
    store.record_approval(&record(6))?;
    let commit =
        store.resolve_approval_cas_waited(6, &digest, ApprovalOutcome::Denied, 6_000, Some(1))?;
    assert_eq!(commit.resolved, 1);
    assert!(commit.event_error.is_some());
    let stored = store.get_approval(6)?.ok_or("expected approval 6")?;
    assert_eq!(stored.outcome, Some(ApprovalOutcome::Denied));

    // Same when the failure aborts the whole transaction, not only the insert.
    refuse_hook_events("ROLLBACK")?;
    store.record_approval(&record(7))?;
    let commit =
        store.resolve_approval_cas_waited(7, &digest, ApprovalOutcome::Approved, 7_000, Some(1))?;
    assert_eq!(commit.resolved, 1);
    assert!(commit.event_error.is_some());

    Ok(())
}
