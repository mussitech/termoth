#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use termoth_redact::{CustomRule, Redactor, sha256_prefix4};
use termoth_store::{
    ApprovalOutcome, ApprovalRiskLevel, CURRENT_SCHEMA_VERSION, MAX_PENDING_ASKS,
    NewApprovalRecord, NewCommandBlock, NewHookEventRecord, NewNotification,
    NewTimelineEventRecord, NotificationSeverity, Pane, PaneStatus, Project, Store, StoreError,
    TimelineActor, TimelineDiffOrigin, Workspace,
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

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|win| win == needle)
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
        let orphan_ws = Workspace {
            id: "ws-orphan".to_owned(),
            project_id: "proj-missing".to_owned(),
            name: "Orphan".to_owned(),
            layout_json: "{}".to_owned(),
            active_pane_id: None,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        assert!(matches!(
            store.upsert_workspace(&orphan_ws),
            Err(StoreError::Sqlite(_))
        ));

        // Populate project -> workspace -> pane -> command_blocks + notifications.
        let mut project = Project {
            id: "proj-1".to_owned(),
            name: "Termoth".to_owned(),
            root_path: "/workspace/termoth".to_owned(),
            default_shell: Some("/bin/zsh".to_owned()),
            sort_order: 1,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        store.upsert_project(&project)?;

        let workspace = Workspace {
            id: "ws-1".to_owned(),
            project_id: project.id.clone(),
            name: "Main".to_owned(),
            layout_json: r#"{"split":"horizontal"}"#.to_owned(),
            active_pane_id: Some("pane-1".to_owned()),
            created_at_ms: 1_100,
            updated_at_ms: 1_100,
        };
        store.upsert_workspace(&workspace)?;

        let pane = Pane {
            id: "pane-1".to_owned(),
            workspace_id: workspace.id.clone(),
            title: "shell".to_owned(),
            cwd: "/workspace/termoth".to_owned(),
            shell: "/bin/zsh".to_owned(),
            status: PaneStatus::Working,
            exit_code: None,
            created_at_ms: 1_200,
            updated_at_ms: 1_200,
            closed_at_ms: None,
        };
        store.upsert_pane(&pane)?;

        let pane_two = Pane {
            id: "pane-2".to_owned(),
            workspace_id: workspace.id.clone(),
            title: "logs".to_owned(),
            cwd: "/workspace/termoth".to_owned(),
            shell: "/bin/zsh".to_owned(),
            status: PaneStatus::Idle,
            exit_code: None,
            created_at_ms: 1_250,
            updated_at_ms: 1_250,
            closed_at_ms: None,
        };
        store.upsert_pane(&pane_two)?;

        // Upserting the parent project must update in place and NEVER trigger ON DELETE CASCADE.
        project.name = "Termoth Core".to_owned();
        project.updated_at_ms = 1_300;
        store.upsert_project(&project)?;
        assert!(store.get_workspace("ws-1")?.is_some());
        assert!(store.get_pane("pane-1")?.is_some());
        assert!(store.get_pane("pane-2")?.is_some());

        // Populate 3 command blocks on each of 2 panes to verify PARTITION BY pane_id pruning.
        for idx in 0..3 {
            let block_one = store.insert_command_block(&NewCommandBlock {
                pane_id: pane.id.clone(),
                command: format!("cargo check --step {idx}"),
                cwd: "/workspace/termoth".to_owned(),
                exit_code: Some(0),
                started_at_ms: 2_000 + idx,
                finished_at_ms: Some(2_010 + idx),
            })?;
            assert!(store.finish_command_block(block_one.id, Some(0), 2_020 + idx)?);

            let block_two = store.insert_command_block(&NewCommandBlock {
                pane_id: pane_two.id.clone(),
                command: format!("tail -n {idx} app.log"),
                cwd: "/workspace/termoth".to_owned(),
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
        assert!(store.set_workspace_active_pane("ws-1", Some("pane-2"), 1_400)?);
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
                pane_id: Some(pane.id.clone()),
                source: "hook".to_owned(),
                severity: NotificationSeverity::Info,
                title: format!("Event {idx}"),
                body: format!("Completed step {idx}"),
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
fn redaction_at_persistence_boundary_prevents_raw_secrets_on_disk() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new("redaction")?;
    let db_path = temp.path().join("secure").join("state.db");

    // Assemble synthetic secrets dynamically so static secret scanners never flag test fixtures.
    let aws_key = ["AKIA", "0123456789ABCDEF"].concat();
    let github_token = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
    let stripe_key = ["sk_", "live_", "0123456789abcdef01234567"].concat();
    let bearer_secret = "opaqueBearerSecretValue999";
    let db_secret = "s3cr3tDbPass!";

    let expected_aws = format!("[REDACTED:aws_key:{}]", sha256_prefix4(aws_key.as_bytes()));
    let expected_gh = format!(
        "[REDACTED:github_token:{}]",
        sha256_prefix4(github_token.as_bytes())
    );
    let expected_stripe = format!(
        "[REDACTED:stripe_key:{}]",
        sha256_prefix4(stripe_key.as_bytes())
    );
    let expected_bearer = format!(
        "[REDACTED:bearer_token:{}]",
        sha256_prefix4(bearer_secret.as_bytes())
    );
    let expected_db = format!(
        "[REDACTED:db_password:{}]",
        sha256_prefix4(db_secret.as_bytes())
    );

    {
        let store = Store::open(&db_path)?;
        store.upsert_project(&Project {
            id: "proj-sec".to_owned(),
            name: "Security".to_owned(),
            root_path: "/workspace/security".to_owned(),
            default_shell: None,
            sort_order: 0,
            created_at_ms: 100,
            updated_at_ms: 100,
        })?;
        store.upsert_workspace(&Workspace {
            id: "ws-sec".to_owned(),
            project_id: "proj-sec".to_owned(),
            name: "Default".to_owned(),
            layout_json: "{}".to_owned(),
            active_pane_id: Some("pane-sec".to_owned()),
            created_at_ms: 100,
            updated_at_ms: 100,
        })?;

        let raw_pane = Pane {
            id: "pane-sec".to_owned(),
            workspace_id: "ws-sec".to_owned(),
            title: format!("deploy with {stripe_key}"),
            cwd: "/workspace/security".to_owned(),
            shell: "/bin/sh".to_owned(),
            status: PaneStatus::Working,
            exit_code: None,
            created_at_ms: 100,
            updated_at_ms: 100,
            closed_at_ms: None,
        };
        let raw_pane_debug = format!("{raw_pane:?}");
        assert!(!raw_pane_debug.contains(&stripe_key));

        store.upsert_pane(&raw_pane)?;
        let saved_pane = store
            .get_pane("pane-sec")?
            .ok_or("expected pane-sec to exist after upsert")?;
        assert!(!saved_pane.title.contains(&stripe_key));
        assert!(saved_pane.title.contains(&expected_stripe));

        let raw_cmd = NewCommandBlock {
            pane_id: "pane-sec".to_owned(),
            command: format!(
                "curl -H 'Authorization: Bearer {bearer_secret}' \
                 postgres://admin:{db_secret}@db.local:5432/app --key {aws_key}"
            ),
            cwd: "/workspace/security".to_owned(),
            exit_code: Some(0),
            started_at_ms: 500,
            finished_at_ms: Some(550),
        };
        let raw_cmd_debug = format!("{raw_cmd:?}");
        assert!(!raw_cmd_debug.contains(&aws_key));
        assert!(!raw_cmd_debug.contains(bearer_secret));
        assert!(!raw_cmd_debug.contains(db_secret));

        let saved_block = store.insert_command_block(&raw_cmd)?;
        assert!(saved_block.command_redacted.contains(&expected_aws));
        assert!(saved_block.command_redacted.contains(&expected_bearer));
        assert!(saved_block.command_redacted.contains(&expected_db));

        let raw_notif = NewNotification {
            pane_id: Some("pane-sec".to_owned()),
            source: "agent".to_owned(),
            severity: NotificationSeverity::Warning,
            title: format!("Auth failure for token {github_token}"),
            body: format!(
                "AWS={aws_key} Authorization: Bearer {bearer_secret} \
                 postgres://svc:{db_secret}@db.local:5432/prod"
            ),
            created_at_ms: 600,
        };
        let raw_notif_debug = format!("{raw_notif:?}");
        assert!(!raw_notif_debug.contains(&github_token));
        assert!(!raw_notif_debug.contains(&aws_key));
        assert!(!raw_notif_debug.contains(bearer_secret));
        assert!(!raw_notif_debug.contains(db_secret));

        let saved_notif = store.insert_notification(&raw_notif)?;
        assert!(saved_notif.title_redacted.contains(&expected_gh));
        assert!(saved_notif.body_redacted.contains(&expected_aws));
        assert!(saved_notif.body_redacted.contains(&expected_bearer));
        assert!(saved_notif.body_redacted.contains(&expected_db));
    }

    // Verify directly via raw SQLite SELECT that only redacted markers exist in the database.
    let raw_secrets = [
        aws_key.as_str(),
        github_token.as_str(),
        stripe_key.as_str(),
        bearer_secret,
        db_secret,
    ];
    {
        let raw_conn = Connection::open(&db_path)?;
        let stored_pane_title: String =
            raw_conn.query_row("SELECT title FROM panes WHERE id = 'pane-sec'", [], |row| {
                row.get(0)
            })?;
        let stored_cmd: String =
            raw_conn.query_row("SELECT command_redacted FROM command_blocks", [], |row| {
                row.get(0)
            })?;
        let (stored_title, stored_body): (String, String) = raw_conn.query_row(
            "SELECT title_redacted, body_redacted FROM notifications",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        for secret in raw_secrets {
            assert!(
                !stored_pane_title.contains(secret),
                "raw secret leaked in panes.title: {secret}"
            );
            assert!(
                !stored_cmd.contains(secret),
                "raw secret leaked in command_blocks row: {secret}"
            );
            assert!(
                !stored_title.contains(secret),
                "raw secret leaked in notifications.title_redacted: {secret}"
            );
            assert!(
                !stored_body.contains(secret),
                "raw secret leaked in notifications.body_redacted: {secret}"
            );
        }

        assert!(stored_pane_title.contains(&expected_stripe));
        assert!(stored_cmd.contains(&expected_aws));
        assert!(stored_cmd.contains(&expected_bearer));
        assert!(stored_cmd.contains(&expected_db));
        assert!(stored_title.contains(&expected_gh));
        assert!(stored_body.contains(&expected_aws));
        assert!(stored_body.contains(&expected_bearer));
        assert!(stored_body.contains(&expected_db));
    }

    // Also inspect the raw SQLite database and WAL bytes on disk to guarantee zero secret residue.
    for path in [
        db_path.clone(),
        sidecar_path(&db_path, "-wal"),
        sidecar_path(&db_path, "-shm"),
    ] {
        if path.exists() {
            let bytes = fs::read(&path)?;
            for secret in raw_secrets {
                assert!(
                    !contains_bytes(&bytes, secret.as_bytes()),
                    "raw secret bytes found on disk in `{}`",
                    path.display()
                );
            }
        }
    }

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
            agent_kind: "claude".to_owned(),
            hook_event: "PreToolUse".to_owned(),
            summary: "Run migration check".to_owned(),
            redacted_command: "git status".to_owned(),
            payload_sha256: [0x11; 32],
            risk_level: ApprovalRiskLevel::Normal,
            reason: "routine check".to_owned(),
            created_at_ms: 2_000,
            deadline_ms: 3_000,
        })?;
        assert!(store.insert_timeline_event(&NewTimelineEventRecord {
            event_id: "evt-post-upgrade".to_owned(),
            pane_id: Some(11),
            actor: TimelineActor::System,
            kind: "status_change".to_owned(),
            title: "Schema upgraded".to_owned(),
            body: "v1 -> v2".to_owned(),
            diff_origin: None,
            diff_path: None,
            diff_additions: 0,
            diff_deletions: 0,
            timestamp_ms: 2_010,
        })?);
        store.record_hook_event(&NewHookEventRecord {
            pane_id: Some(11),
            agent_kind: "claude".to_owned(),
            hook_name: "PostToolUse".to_owned(),
            detail: "ok".to_owned(),
            exit_code: Some(0),
            duration_ms: Some(12),
            outcome: Some("ok".to_owned()),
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
        agent_kind: "codex".to_owned(),
        hook_event: "PreToolUse".to_owned(),
        summary: "Force push branch".to_owned(),
        redacted_command: "git push --force-with-lease origin feat/test".to_owned(),
        payload_sha256: expected_digest,
        risk_level: ApprovalRiskLevel::Elevated,
        reason: "Force push requested".to_owned(),
        created_at_ms: 10_000,
        deadline_ms: 70_000,
    })?;

    // Also insert an unbound (pane_id = None) pending approval to verify ordering and pane_id NULL.
    store.record_approval(&NewApprovalRecord {
        approval_id: 8,
        pane_id: None,
        agent_kind: "claude".to_owned(),
        hook_event: "PreToolUse".to_owned(),
        summary: "Apply infra plan".to_owned(),
        redacted_command: "terraform apply".to_owned(),
        payload_sha256: [0x24u8; 32],
        risk_level: ApprovalRiskLevel::Critical,
        reason: "Infrastructure mutation".to_owned(),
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
    let wrong_applied = store.resolve_approval_cas(
        7,
        &wrong_digest,
        ApprovalOutcome::Approved,
        Some("wrong digest attempt"),
        11_000,
    )?;
    assert!(!wrong_applied);
    let still_pending = store
        .get_approval(7)?
        .ok_or("expected approval 7 to exist after failed CAS")?;
    assert_eq!(still_pending.outcome, None);
    assert_eq!(still_pending.resolution_reason, None);
    assert_eq!(still_pending.resolved_at_ms, None);

    // Matching SHA-256 digest MUST return Ok(true) and persist outcome, reason, and timestamp.
    let right_applied = store.resolve_approval_cas(
        7,
        &expected_digest,
        ApprovalOutcome::Approved,
        Some("verified by operator"),
        12_000,
    )?;
    assert!(right_applied);

    let resolved = store
        .get_approval(7)?
        .ok_or("expected approval 7 to exist after CAS resolve")?;
    assert_eq!(resolved.outcome, Some(ApprovalOutcome::Approved));
    assert_eq!(
        resolved.resolution_reason.as_deref(),
        Some("verified by operator")
    );
    assert_eq!(resolved.resolved_at_ms, Some(12_000));

    // Pending list must now omit the resolved row.
    let pending_after = store.list_pending_approvals(10)?;
    assert_eq!(pending_after.len(), 1);
    assert_eq!(pending_after[0].approval_id, 8);

    // Second resolve attempt (even with exact matching SHA-256) MUST fail immutably.
    let second_applied = store.resolve_approval_cas(
        7,
        &expected_digest,
        ApprovalOutcome::Denied,
        Some("late overwrite attempt"),
        13_000,
    )?;
    assert!(!second_applied);

    let immutable = store
        .get_approval(7)?
        .ok_or("expected approval 7 to remain intact")?;
    assert_eq!(immutable.outcome, Some(ApprovalOutcome::Approved));
    assert_eq!(
        immutable.resolution_reason.as_deref(),
        Some("verified by operator")
    );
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
fn v2_redaction_first_dedup_bounded_retention_and_redacted_debug() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new("v2-security")?;
    let db_path = temp.path().join("v2-sec").join("state.db");

    // Assemble synthetic secrets dynamically so static scanners never flag test fixtures.
    let aws_key = ["AKIA", "0123456789ABCDEF"].concat();
    let split_aws_left = ["AKIA", "012345"].concat();
    let split_aws_right = "6789FEDCBA";
    let split_aws_raw = format!("{split_aws_left}\n{split_aws_right}");
    let boundary_aws = ["AKIA", "FEDCBA9876543210"].concat();
    let github_token = ["ghp", "_", "0123456789abcdefghij0123456789abcdef"].concat();
    let zw_gh_left = ["ghp", "_", "9988776655"].concat();
    let zw_gh_right = "4433221100abcdefghij123456";
    let zw_gh_raw = format!("{zw_gh_left}\u{200B}{zw_gh_right}");
    let stripe_key = ["sk_", "live_", "0123456789abcdef01234567"].concat();
    let bearer_secret = "opaqueBearerSecretValue999";
    let db_secret = "s3cr3tDbPass!";
    let digest = [0x5au8; 32];

    {
        let store = Store::open(&db_path)?;

        // 1. Approval write + CAS resolution redaction & redacted Debug.
        let new_approval = NewApprovalRecord {
            approval_id: 50,
            pane_id: Some(9),
            agent_kind: format!("agent-{aws_key}"),
            hook_event: format!("hook-{stripe_key}"),
            summary: format!("Deploy with {github_token}"),
            redacted_command: format!(
                "curl -H 'Authorization: Bearer {bearer_secret}' postgres://svc:{db_secret}@db.local:5432/prod"
            ),
            payload_sha256: digest,
            risk_level: ApprovalRiskLevel::Critical,
            reason: format!("Split token {split_aws_raw}"),
            created_at_ms: 1_000,
            deadline_ms: 61_000,
        };
        let new_approval_dbg = format!("{new_approval:?}");
        for forbidden in [
            aws_key.as_str(),
            stripe_key.as_str(),
            github_token.as_str(),
            bearer_secret,
            db_secret,
            split_aws_left.as_str(),
            split_aws_right,
            "90, 90",
        ] {
            assert!(
                !new_approval_dbg.contains(forbidden),
                "NewApprovalRecord Debug leaked `{forbidden}`: {new_approval_dbg}"
            );
        }
        assert!(new_approval_dbg.contains("payload_sha256_len: 32"));

        store.record_approval(&new_approval)?;
        let resolution_reason = format!("approved despite {zw_gh_raw}");
        assert!(store.resolve_approval_cas(
            50,
            &digest,
            ApprovalOutcome::Denied,
            Some(&resolution_reason),
            2_000,
        )?);
        let saved_approval = store
            .get_approval(50)?
            .ok_or("expected approval 50 to exist")?;
        let saved_approval_dbg = format!("{saved_approval:?}");
        assert!(!saved_approval_dbg.contains("90, 90"));
        assert!(!saved_approval_dbg.contains("[REDACTED:"));
        assert!(saved_approval_dbg.contains("payload_sha256_len: 32"));
        assert!(saved_approval.summary.contains("[REDACTED:github_token:"));
        assert!(
            saved_approval
                .redacted_command
                .contains("[REDACTED:bearer_token:")
        );
        assert!(
            saved_approval
                .redacted_command
                .contains("[REDACTED:db_password:")
        );
        assert!(saved_approval.reason.contains("[REDACTED:aws_key:"));
        assert!(
            saved_approval
                .resolution_reason
                .as_deref()
                .is_some_and(|r| r.contains("[REDACTED:github_token:"))
        );

        // 2. Timeline event redaction (including truncation-boundary straddling secret),
        //    idempotent event_id deduplication, and redacted Debug.
        let boundary_title = format!("{} {boundary_aws}", "x".repeat(504));
        let new_event = NewTimelineEventRecord {
            event_id: format!("evt-{aws_key}"),
            pane_id: Some(9),
            actor: TimelineActor::Claude,
            kind: format!("tool-{stripe_key}"),
            title: boundary_title,
            body: format!("Bearer {bearer_secret} and {split_aws_raw} and {zw_gh_raw}"),
            diff_origin: Some(TimelineDiffOrigin::ToolExact),
            diff_path: Some(format!("/workspace/secrets/{github_token}.txt")),
            diff_additions: 12,
            diff_deletions: 3,
            timestamp_ms: 3_000,
        };
        let new_event_dbg = format!("{new_event:?}");
        for forbidden in [
            aws_key.as_str(),
            stripe_key.as_str(),
            boundary_aws.as_str(),
            bearer_secret,
            github_token.as_str(),
        ] {
            assert!(
                !new_event_dbg.contains(forbidden),
                "NewTimelineEventRecord Debug leaked `{forbidden}`"
            );
        }

        assert!(store.insert_timeline_event(&new_event)?);
        assert!(
            !store.insert_timeline_event(&new_event)?,
            "duplicate event_id must return Ok(false)"
        );

        let listed_events = store.list_timeline_events(Some(9), 10)?;
        assert_eq!(listed_events.len(), 1);
        let saved_event = &listed_events[0];
        let saved_event_dbg = format!("{saved_event:?}");
        assert!(!saved_event_dbg.contains("[REDACTED:"));
        assert!(saved_event.title.len() <= 512);
        assert!(!saved_event.title.contains("AKIA"));
        assert!(!saved_event.title.contains("FEDCBA"));
        assert!(saved_event.body.contains("[REDACTED:bearer_token:"));
        assert!(saved_event.body.contains("[REDACTED:aws_key:"));
        assert!(saved_event.body.contains("[REDACTED:github_token:"));
        assert!(
            saved_event
                .diff_path
                .as_deref()
                .is_some_and(|p| p.contains("[REDACTED:github_token:"))
        );

        // 3. Hook event redaction & redacted Debug.
        let new_hook = NewHookEventRecord {
            pane_id: Some(9),
            agent_kind: format!("agent-{stripe_key}"),
            hook_name: format!("PreToolUse-{aws_key}"),
            detail: format!("postgres://admin:{db_secret}@db.local:5432/app {split_aws_raw}"),
            exit_code: Some(0),
            duration_ms: Some(45),
            outcome: Some(format!("denied-{github_token}")),
            timestamp_ms: 4_000,
        };
        let new_hook_dbg = format!("{new_hook:?}");
        for forbidden in [
            stripe_key.as_str(),
            aws_key.as_str(),
            db_secret,
            github_token.as_str(),
        ] {
            assert!(
                !new_hook_dbg.contains(forbidden),
                "NewHookEventRecord Debug leaked `{forbidden}`"
            );
        }

        store.record_hook_event(&new_hook)?;
        let listed_hooks = store.list_hook_events(10)?;
        // The approval resolved above has its own event, older than this one.
        assert_eq!(listed_hooks.len(), 2);
        assert_eq!(listed_hooks[1].outcome.as_deref(), Some("denied"));
        assert!(listed_hooks[1].detail.contains("[REDACTED:github_token:"));
        let saved_hook = &listed_hooks[0];
        let saved_hook_dbg = format!("{saved_hook:?}");
        assert!(!saved_hook_dbg.contains("[REDACTED:"));
        assert!(saved_hook.detail.contains("[REDACTED:db_password:"));
        assert!(saved_hook.detail.contains("[REDACTED:aws_key:"));
        assert!(
            saved_hook
                .outcome
                .as_deref()
                .is_some_and(|o| o.contains("[REDACTED:github_token:"))
        );
    }

    // 4. Verify directly via raw SQLite SELECT and raw file/WAL bytes that zero secrets exist on disk.
    let raw_secrets = [
        aws_key.as_str(),
        split_aws_left.as_str(),
        split_aws_right,
        boundary_aws.as_str(),
        "FEDCBA9876543210",
        github_token.as_str(),
        zw_gh_left.as_str(),
        zw_gh_right,
        stripe_key.as_str(),
        bearer_secret,
        db_secret,
    ];
    {
        let raw_conn = Connection::open(&db_path)?;
        let approval_cells: Vec<String> = raw_conn.query_row(
            "SELECT agent_kind, hook_event, summary, redacted_command, reason, COALESCE(resolution_reason, '')
             FROM approvals WHERE approval_id = 50",
            [],
            |row| {
                Ok(vec![
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ])
            },
        )?;
        let timeline_cells: Vec<String> = raw_conn.query_row(
            "SELECT event_id, kind, title, body, COALESCE(diff_path, '') FROM timeline_events",
            [],
            |row| {
                Ok(vec![
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ])
            },
        )?;
        let mut hook_stmt = raw_conn.prepare(
            "SELECT agent_kind || ' ' || hook_name || ' ' || detail || ' ' || COALESCE(outcome, '')
             FROM hook_events",
        )?;
        let hook_cells = hook_stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(hook_cells.len(), 2);

        for cell in approval_cells
            .iter()
            .chain(timeline_cells.iter())
            .chain(hook_cells.iter())
        {
            for secret in raw_secrets {
                assert!(
                    !cell.contains(secret),
                    "raw secret `{secret}` leaked into SQLite cell `{cell}`"
                );
            }
        }
    }
    for path in [
        db_path.clone(),
        sidecar_path(&db_path, "-wal"),
        sidecar_path(&db_path, "-shm"),
    ] {
        if path.exists() {
            let bytes = fs::read(&path)?;
            for secret in raw_secrets {
                assert!(
                    !contains_bytes(&bytes, secret.as_bytes()),
                    "raw secret bytes found on disk in `{}`",
                    path.display()
                );
            }
        }
    }

    // 5. Verify automatic bounded retention + chronological ordering + pane filtering.
    assert!(matches!(
        Store::open_in_memory()?.with_retention_limits(0, 2),
        Err(StoreError::InvalidArgument(_))
    ));
    let bounded = Store::open_in_memory()?.with_retention_limits(3, 2)?;
    for idx in 1..=5u64 {
        let inserted = bounded.insert_timeline_event(&NewTimelineEventRecord {
            event_id: format!("evt-{idx}"),
            pane_id: Some(if idx.is_multiple_of(2) { 20 } else { 10 }),
            actor: TimelineActor::Hook,
            kind: "hook".to_owned(),
            title: format!("Event {idx}"),
            body: format!("Body {idx}"),
            diff_origin: None,
            diff_path: None,
            diff_additions: 0,
            diff_deletions: 0,
            timestamp_ms: 1_000 + idx * 100,
        })?;
        assert!(inserted);
    }

    // Only the 3 newest events (evt-3, evt-4, evt-5) must remain, returned chronologically.
    let surviving_timeline = bounded.list_timeline_events(None, 10)?;
    let surviving_ids: Vec<&str> = surviving_timeline
        .iter()
        .map(|ev| ev.event_id.as_str())
        .collect();
    assert_eq!(surviving_ids, ["evt-3", "evt-4", "evt-5"]);

    // Pane filtering + limit window must return the most recent N for that pane chronologically.
    let pane10_latest = bounded.list_timeline_events(Some(10), 1)?;
    assert_eq!(pane10_latest.len(), 1);
    assert_eq!(pane10_latest[0].event_id, "evt-5");
    let pane10_all = bounded.list_timeline_events(Some(10), 10)?;
    let pane10_ids: Vec<&str> = pane10_all.iter().map(|ev| ev.event_id.as_str()).collect();
    assert_eq!(pane10_ids, ["evt-3", "evt-5"]);
    assert!(bounded.list_timeline_events(None, 0)?.is_empty());

    for idx in 1..=4u64 {
        bounded.record_hook_event(&NewHookEventRecord {
            pane_id: Some(10),
            agent_kind: "claude".to_owned(),
            hook_name: format!("Hook{idx}"),
            detail: format!("step {idx}"),
            exit_code: Some(0),
            duration_ms: Some(idx * 10),
            outcome: Some("ok".to_owned()),
            timestamp_ms: 2_000 + idx * 100,
        })?;
    }
    let surviving_hooks = bounded.list_hook_events(10)?;
    let hook_names: Vec<&str> = surviving_hooks
        .iter()
        .map(|ev| ev.hook_name.as_str())
        .collect();
    assert_eq!(hook_names, ["Hook4", "Hook3"]);
    assert!(bounded.list_hook_events(0)?.is_empty());

    // External events, however they are dated, never evict an approval event.
    bounded.record_approval(&NewApprovalRecord {
        approval_id: 1,
        pane_id: None,
        agent_kind: "claude".to_owned(),
        hook_event: "PreToolUse".to_owned(),
        summary: "approval".to_owned(),
        redacted_command: "deploy".to_owned(),
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        reason: "requested".to_owned(),
        created_at_ms: 1,
        deadline_ms: 2,
    })?;
    assert!(bounded.resolve_approval_cas(1, &digest, ApprovalOutcome::Approved, None, 2)?);
    // Descending future dates: eviction follows insertion order.
    for idx in 1..=3u64 {
        bounded.record_hook_event(&NewHookEventRecord {
            pane_id: None,
            agent_kind: "claude".to_owned(),
            hook_name: format!("Forged{idx}"),
            detail: String::new(),
            exit_code: None,
            duration_ms: None,
            outcome: None,
            timestamp_ms: 9_000_000 - idx,
        })?;
    }
    let names: Vec<String> = bounded
        .list_hook_events(10)?
        .into_iter()
        .map(|ev| ev.hook_name)
        .collect();
    // The approval-class quota of 2 still holds `Hook4` beside the approval.
    assert_eq!(names, ["Forged2", "Forged3", "Hook4", "claude:PreToolUse"]);

    Ok(())
}

#[test]
fn v2_unicode_format_cr_and_control_boundary_evasion_redaction() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new("v2-evasion")?;
    let db_path = temp.path().join("evasion").join("state.db");
    let custom_redactor =
        Redactor::with_custom_rules([CustomRule::new("custom_vault", r"\bVAULT_[A-Z0-9]{12}\b")
            .with_prefilter_hints(["VAULT_"])])?;

    // Assemble synthetic secrets dynamically so static scanners never flag test fixtures.
    let aws_left = ["AKIA", "012345"].concat();
    let aws_right = "6789ABCDEF";
    let aws_cf_raw = format!("{aws_left}\u{206A}{aws_right}");
    let aws_vs_raw = format!("{aws_left}\u{FE0F}{aws_right}");
    let aws_cr_raw = format!("status ok\r{aws_left}\r{aws_right}");
    let aws_line_sep_raw = format!("{aws_left}\u{2028}{aws_right}");
    let default_ignorable_chars = [
        '\u{3164}', '\u{115F}', '\u{17B4}', '\u{180B}', '\u{2065}', '\u{FFA0}',
    ];
    let default_ignorable_splits: Vec<String> = default_ignorable_chars
        .into_iter()
        .map(|ch| format!("{aws_left}{ch}{aws_right}"))
        .collect();
    let pem_line1 = "MIIEtruncatedbase64secret0123456789==";
    let pem_line2 = "MIIEtruncatedsecondline9876543210==";
    let bare_cr_pem = format!(
        "{} PRIVATE KEY-----\r{pem_line1}\r{pem_line2}",
        "-----BEGIN EC"
    );
    let line_sep_pem = format!(
        "{} PRIVATE KEY-----\u{2028}{pem_line1}\u{2028} {pem_line2}",
        "-----BEGIN EC"
    );
    let vault_secret = ["VAULT_", "ABCDEF123456"].concat();
    let expected_vault_tag = format!(
        "[REDACTED:custom_vault:{}]",
        sha256_prefix4(vault_secret.as_bytes())
    );
    let nul_vault_raw = format!("prefix\x00{vault_secret}\x00suffix");
    let utf8_nul_vault_raw = format!("café\x00{vault_secret}\x00日本語");
    let combined_nul_zw_vault_raw = "prefix\x00VA\u{200B}ULT_ABCDEF123456\x00suffix".to_owned();
    let line_sep_zw_vault_raw = "prefix\u{2028}VA\u{200B}ULT_ABCDEF123456\u{2028}suffix".to_owned();
    let para_sep_zw_vault_raw = "prefix\u{2029}VA\u{200B}ULT_ABCDEF123456\u{2029}suffix".to_owned();
    let sep_raw_vault = format!("café\u{2028}{vault_secret}\u{2029}日本語");

    {
        let store = Store::open_with_redactor(&db_path, custom_redactor)?;
        assert!(store.insert_timeline_event(&NewTimelineEventRecord {
            event_id: "evt-evasion-1".to_owned(),
            pane_id: Some(7),
            actor: TimelineActor::Hook,
            kind: "evasion_check".to_owned(),
            title: format!("check {aws_cf_raw} and {nul_vault_raw}"),
            body: format!(
                "{aws_cf_raw} | {aws_vs_raw} | {aws_cr_raw} | {aws_line_sep_raw} | {} | {nul_vault_raw} | {utf8_nul_vault_raw}\n{bare_cr_pem}",
                default_ignorable_splits.join(" | "),
            ),
            diff_origin: None,
            diff_path: None,
            diff_additions: 0,
            diff_deletions: 0,
            timestamp_ms: 1_000,
        })?);
        assert!(store.insert_timeline_event(&NewTimelineEventRecord {
            event_id: "evt-evasion-2".to_owned(),
            pane_id: Some(7),
            actor: TimelineActor::Hook,
            kind: "evasion_check".to_owned(),
            title: combined_nul_zw_vault_raw.clone(),
            body: combined_nul_zw_vault_raw,
            diff_origin: None,
            diff_path: None,
            diff_additions: 0,
            diff_deletions: 0,
            timestamp_ms: 1_001,
        })?);
        assert!(store.insert_timeline_event(&NewTimelineEventRecord {
            event_id: "evt-evasion-3".to_owned(),
            pane_id: Some(7),
            actor: TimelineActor::Hook,
            kind: "evasion_check".to_owned(),
            title: format!("{line_sep_zw_vault_raw} | {para_sep_zw_vault_raw}"),
            body: format!(
                "{line_sep_zw_vault_raw}\n{para_sep_zw_vault_raw}\n{sep_raw_vault}\n{aws_line_sep_raw}\n{line_sep_pem}"
            ),
            diff_origin: None,
            diff_path: None,
            diff_additions: 0,
            diff_deletions: 0,
            timestamp_ms: 1_002,
        })?);

        let events = store.list_timeline_events(Some(7), 10)?;
        assert_eq!(events.len(), 3);
        let saved = &events[0];
        let saved_combined = &events[1];
        let saved_sep = &events[2];

        assert!(saved.title.contains("[REDACTED:aws_key:"));
        assert!(
            saved
                .title
                .contains(&format!("prefix{expected_vault_tag}suffix"))
        );
        assert!(saved.body.contains("[REDACTED:aws_key:"));
        assert!(saved.body.contains("[REDACTED:pem_private_key:"));
        assert!(
            saved
                .body
                .contains(&format!("prefix{expected_vault_tag}suffix"))
        );
        assert!(
            saved
                .body
                .contains(&format!("café{expected_vault_tag}日本語"))
        );
        assert!(!saved.body.contains('\r'));
        assert!(!saved.body.contains('\x00'));
        assert!(!saved.body.contains('\u{2028}'));
        assert!(!saved.body.contains('\u{206A}'));
        assert!(!saved.body.contains('\u{FE0F}'));
        for ch in default_ignorable_chars {
            assert!(!saved.body.contains(ch));
        }

        let expected_combined = format!("prefix{expected_vault_tag}suffix");
        assert_eq!(saved_combined.title, expected_combined);
        assert_eq!(saved_combined.body, expected_combined);

        let expected_aws_line_sep_tag = format!(
            "[REDACTED:aws_key:{}]",
            sha256_prefix4(format!("{aws_left}\n{aws_right}").as_bytes())
        );
        let expected_line_sep_pem_tag = format!(
            "[REDACTED:pem_private_key:{}]",
            sha256_prefix4(
                format!(
                    "{} PRIVATE KEY-----\n{pem_line1}\n {pem_line2}",
                    "-----BEGIN EC"
                )
                .as_bytes()
            )
        );
        assert_eq!(
            saved_sep.title,
            format!("prefix {expected_vault_tag} suffix | prefix {expected_vault_tag} suffix")
        );
        assert_eq!(
            saved_sep.body,
            format!(
                "prefix\n{expected_vault_tag}\nsuffix\nprefix\n{expected_vault_tag}\nsuffix\ncafé\n{expected_vault_tag}\n日本語\n{expected_aws_line_sep_tag}\n{expected_line_sep_pem_tag}"
            )
        );
        for sep in ['\u{2028}', '\u{2029}', '\u{200B}'] {
            assert!(!saved_sep.title.contains(sep));
            assert!(!saved_sep.body.contains(sep));
        }

        for forbidden in [
            aws_left.as_str(),
            aws_right,
            vault_secret.as_str(),
            "BEGIN EC",
            pem_line1,
            pem_line2,
        ] {
            assert!(!saved.title.contains(forbidden));
            assert!(!saved.body.contains(forbidden));
            assert!(!saved_combined.title.contains(forbidden));
            assert!(!saved_combined.body.contains(forbidden));
            assert!(!saved_sep.title.contains(forbidden));
            assert!(!saved_sep.body.contains(forbidden));
        }
    }

    let raw_conn = Connection::open(&db_path)?;
    let mut stmt =
        raw_conn.prepare("SELECT title, body FROM timeline_events ORDER BY timestamp_ms ASC")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut count = 0usize;
    for row in rows {
        let (stored_title, stored_body) = row?;
        count += 1;
        for forbidden in [
            aws_left.as_str(),
            aws_right,
            vault_secret.as_str(),
            "BEGIN EC",
            pem_line1,
            pem_line2,
        ] {
            assert!(!stored_title.contains(forbidden));
            assert!(!stored_body.contains(forbidden));
        }
        assert!(!stored_body.contains('\r'));
        assert!(!stored_title.contains('\u{2028}'));
        assert!(!stored_title.contains('\u{2029}'));
        assert!(!stored_body.contains('\u{2028}'));
        assert!(!stored_body.contains('\u{2029}'));
    }
    assert_eq!(count, 3);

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
            agent_kind: "claude".to_owned(),
            hook_event: "PreToolUse".to_owned(),
            summary: format!("pending {approval_id}"),
            redacted_command: "git status".to_owned(),
            payload_sha256: digest,
            risk_level: ApprovalRiskLevel::Normal,
            reason: "pending".to_owned(),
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
            agent_kind: "codex".to_owned(),
            hook_event: "PreToolUse".to_owned(),
            summary: format!("resolved {approval_id}"),
            redacted_command: "cargo check".to_owned(),
            payload_sha256: digest,
            risk_level: ApprovalRiskLevel::Elevated,
            reason: "resolved".to_owned(),
            created_at_ms,
            deadline_ms: created_at_ms + 60_000,
        })?;
        assert!(store.resolve_approval_cas(
            approval_id,
            &digest,
            ApprovalOutcome::Approved,
            Some("ok"),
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
            agent_kind: "codex".to_owned(),
            hook_event: "PreToolUse".to_owned(),
            summary: format!("replayed {replayed_id}"),
            redacted_command: "rm -rf /tmp/replay".to_owned(),
            payload_sha256: [0x99u8; 32],
            risk_level: ApprovalRiskLevel::Critical,
            reason: "replay attempt".to_owned(),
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
        agent_kind: "codex".to_owned(),
        hook_event: "PreToolUse".to_owned(),
        summary: "inverted deadline".to_owned(),
        redacted_command: "git status".to_owned(),
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        reason: "invalid window".to_owned(),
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
        agent_kind: "codex".to_owned(),
        hook_event: "PreToolUse".to_owned(),
        summary: "fresh approval".to_owned(),
        redacted_command: "git status".to_owned(),
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        reason: "fresh".to_owned(),
        created_at_ms: 5_000,
        deadline_ms: 5_000,
    })?;
    assert!(store.get_approval(14)?.is_some());

    Ok(())
}

#[test]
fn each_final_approval_state_writes_one_redacted_hook_event() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new("approval-hook-events")?;
    let db_path = temp.path().join("events").join("state.db");
    let store = Store::open(&db_path)?;
    let racer = Store::open(&db_path)?;
    let aws_key = format!("AKIA{}", "IOSFODNN7EXAMPLE");
    let digest = [0x11u8; 32];
    let record = |approval_id: u64| NewApprovalRecord {
        approval_id,
        pane_id: Some(3),
        agent_kind: "claude".to_owned(),
        hook_event: "PreToolUse".to_owned(),
        summary: format!("deploy with {aws_key}"),
        redacted_command: "deploy".to_owned(),
        payload_sha256: digest,
        risk_level: ApprovalRiskLevel::Normal,
        reason: "requested".to_owned(),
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
            None,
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
            None,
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
        assert!(!ev.detail.contains(&aws_key));
    }

    // A failing event write must not hold back the decision.
    Connection::open(&db_path)?.execute_batch(
        "CREATE TRIGGER refuse_hook_events BEFORE INSERT ON hook_events
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )?;
    store.record_approval(&record(6))?;
    let commit = store.resolve_approval_cas_waited(
        6,
        &digest,
        ApprovalOutcome::Denied,
        None,
        6_000,
        Some(1),
    )?;
    assert_eq!(commit.resolved, 1);
    assert!(commit.event_error.is_some());
    let stored = store.get_approval(6)?.ok_or("expected approval 6")?;
    assert_eq!(stored.outcome, Some(ApprovalOutcome::Denied));

    // Same when the failure aborts the whole transaction, not only the insert.
    Connection::open(&db_path)?.execute_batch(
        "DROP TRIGGER refuse_hook_events;
         CREATE TRIGGER refuse_hook_events BEFORE INSERT ON hook_events
         BEGIN SELECT RAISE(ROLLBACK, 'refused'); END;",
    )?;
    store.record_approval(&record(7))?;
    let commit = store.resolve_approval_cas_waited(
        7,
        &digest,
        ApprovalOutcome::Approved,
        None,
        7_000,
        Some(1),
    )?;
    assert_eq!(commit.resolved, 1);
    assert!(commit.event_error.is_some());

    Ok(())
}
