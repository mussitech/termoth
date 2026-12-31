#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use termoth_redact::sha256_prefix4;
use termoth_store::{
    CURRENT_SCHEMA_VERSION, NewCommandBlock, NewNotification, NotificationSeverity, Pane,
    PaneStatus, Project, Store, StoreError, Workspace,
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
