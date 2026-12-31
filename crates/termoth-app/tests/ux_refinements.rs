#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use termoth_app::monitor_bridge::MonitorState;
use termoth_app::state_persist::{
    MAX_UI_STATE_BYTES, PersistedTab, PersistedUiState, PersistedWorkspace, StatePersistError,
    UI_STATE_SCHEMA_VERSION, load_ui_state, load_ui_state_or_default, save_ui_state,
};
use termoth_app::workspace_view::{resolve_quick_terminal_cwd, sanitize_local_cwd};
use termoth_monitor::{MAX_TRACKED_PANES, PaneResourceUsage, SystemMonitorSnapshot};
use termoth_protocol::PaneId;
use termoth_redact::Redactor;
use termoth_theme::WorkspaceColor;
use termoth_ui::layout::{ProjectId, SplitAxis, TabId, WorkspaceTree};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let pid = std::process::id();
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("termoth-app-test-{label}-{pid}-{seq}"));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[test]
fn ui_state_persistence_enforces_owner_only_permissions_redaction_and_safety_boundaries()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = TempTestDir::new("persist")?;
    let state_dir = temp.path().join("state");
    let state_path = state_dir.join("workspace-ui.json");

    let redactor = Redactor::new()?;
    let leaked_token = concat!("ghp", "_", "0123456789abcdefghij", "0123456789abcdef");

    let mut tree = WorkspaceTree::new();
    tree.add_project(
        ProjectId(1),
        format!("Core {leaked_token}"),
        PathBuf::from("/workspace/core"),
        TabId(10),
        "shell",
        PaneId(100),
    )?;
    tree.set_project_color(ProjectId(1), WorkspaceColor::Cobalt)?;
    tree.set_project_collapsed(ProjectId(1), true)?;
    tree.add_tab(ProjectId(1), TabId(11), "agent", PaneId(101))?;
    tree.rename_tab(TabId(11), Some("Claude Session".to_owned()))?;
    tree.toggle_pin_tab(TabId(11))?;
    tree.split_pane(PaneId(101), SplitAxis::Horizontal, PaneId(102))?;
    tree.rename_pane(PaneId(102), Some("Logs".to_owned()))?;

    let captured = PersistedUiState::capture(&tree, Some(&redactor));
    save_ui_state(&state_path, &captured)?;

    // Ensure no raw secret ever lands on disk.
    let raw_disk = fs::read_to_string(&state_path)?;
    assert!(!raw_disk.contains(leaked_token));
    assert!(raw_disk.contains("[REDACTED:"));

    // Verify owner-only Unix permissions (`0o700` dir, `0o600` file).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let dir_mode = fs::symlink_metadata(&state_dir)?.permissions().mode() & 0o7777;
        let file_mode = fs::symlink_metadata(&state_path)?.permissions().mode() & 0o7777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // Round-trip load preserves order, color, collapse, pinning, and custom tab/pane names.
    let loaded = load_ui_state(&state_path)?;
    assert_eq!(loaded.version, UI_STATE_SCHEMA_VERSION);
    assert_eq!(loaded.workspaces.len(), 1);
    let ws = loaded
        .workspaces
        .first()
        .ok_or("missing persisted workspace")?;
    assert_eq!(ws.resolved_color(), WorkspaceColor::Cobalt);
    assert!(ws.collapsed);
    assert_eq!(ws.tabs.len(), 2);
    let first_tab = ws.tabs.first().ok_or("missing pinned tab")?;
    assert!(first_tab.pinned);
    assert_eq!(first_tab.custom_title.as_deref(), Some("Claude Session"));
    assert_eq!(first_tab.pane_ids, vec![101, 102]);
    assert_eq!(
        first_tab.pane_titles.get(&102).map(String::as_str),
        Some("Logs")
    );

    // Direct `save_ui_state` call redacts secrets even without calling `PersistedUiState::capture`.
    let direct_secret = concat!("ghp", "_", "fedcba9876543210fedc", "ba9876543210fedc");
    let direct_path = state_dir.join("direct-save.json");
    let mut direct_pane_titles = BTreeMap::new();
    direct_pane_titles.insert(7, format!("pane {direct_secret}"));
    let raw_state = PersistedUiState {
        version: UI_STATE_SCHEMA_VERSION,
        workspaces: vec![PersistedWorkspace {
            name: format!("Direct {direct_secret}"),
            root_path: format!("/workspace/{direct_secret}"),
            color: "moss".to_owned(),
            collapsed: false,
            tabs: vec![PersistedTab {
                custom_title: Some(format!("Tab {direct_secret}")),
                pinned: false,
                pane_ids: vec![7],
                pane_titles: direct_pane_titles,
            }],
        }],
    };
    save_ui_state(&direct_path, &raw_state)?;
    let direct_disk = fs::read_to_string(&direct_path)?;
    assert!(!direct_disk.contains(direct_secret));
    assert!(direct_disk.contains("[REDACTED:"));

    // Direct `load_ui_state` call redacts any secrets already present in a state file on disk.
    let disk_secret = concat!("AKIA", "0123456789ABCDEF");
    let raw_load_path = state_dir.join("raw-disk-secret.json");
    let raw_json = format!(
        r#"{{"version":1,"workspaces":[{{"name":"WS {disk_secret}","root_path":"/work/{disk_secret}","color":"default","collapsed":false,"tabs":[{{"custom_title":"Tab {disk_secret}","pinned":false,"pane_ids":[1],"pane_titles":{{"1":"Pane {disk_secret}"}}}}]}}]}}"#
    );
    write_owner_only(&raw_load_path, raw_json.as_bytes())?;
    let loaded_redacted = load_ui_state(&raw_load_path)?;
    let r_ws = loaded_redacted
        .workspaces
        .first()
        .ok_or("missing redacted workspace")?;
    let r_tab = r_ws.tabs.first().ok_or("missing redacted tab")?;
    assert!(!r_ws.name.contains(disk_secret) && r_ws.name.contains("[REDACTED:"));
    assert!(!r_ws.root_path.contains(disk_secret) && r_ws.root_path.contains("[REDACTED:"));
    assert!(
        r_tab
            .custom_title
            .as_deref()
            .is_some_and(|t| !t.contains(disk_secret) && t.contains("[REDACTED:"))
    );
    assert!(
        r_tab
            .pane_titles
            .get(&1)
            .is_some_and(|t| !t.contains(disk_secret) && t.contains("[REDACTED:"))
    );

    // Reject oversized files (> MAX_UI_STATE_BYTES) strictly and fail-open on default loader.
    let oversized_path = state_dir.join("oversized.json");
    let oversized_bytes = vec![b' '; MAX_UI_STATE_BYTES + 1];
    write_owner_only(&oversized_path, &oversized_bytes)?;
    assert!(matches!(
        load_ui_state(&oversized_path),
        Err(StatePersistError::FileTooLarge {
            max: MAX_UI_STATE_BYTES
        })
    ));
    assert!(
        load_ui_state_or_default(&oversized_path)
            .workspaces
            .is_empty()
    );

    // Corrupt JSON, version 0, and future schema versions fail cleanly without panicking.
    let corrupt_path = state_dir.join("corrupt.json");
    write_owner_only(&corrupt_path, b"{not valid json")?;
    assert!(load_ui_state(&corrupt_path).is_err());
    assert!(
        load_ui_state_or_default(&corrupt_path)
            .workspaces
            .is_empty()
    );

    let zero_ver_path = state_dir.join("version-zero.json");
    write_owner_only(&zero_ver_path, b"{\"version\": 0, \"workspaces\": []}")?;
    assert!(matches!(
        load_ui_state(&zero_ver_path),
        Err(StatePersistError::UnsupportedVersion {
            found: 0,
            supported: UI_STATE_SCHEMA_VERSION,
        })
    ));

    let future_path = state_dir.join("future.json");
    write_owner_only(&future_path, b"{\"version\": 99, \"workspaces\": []}")?;
    assert!(matches!(
        load_ui_state(&future_path),
        Err(StatePersistError::UnsupportedVersion {
            found: 99,
            supported: UI_STATE_SCHEMA_VERSION,
        })
    ));

    // Symlink targets and loose Unix permissions (`0o644` file / `0o755` dir) must be rejected.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let victim = temp.path().join("victim.txt");
        fs::write(&victim, b"untouched")?;
        let link_path = state_dir.join("symlink-state.json");
        symlink(&victim, &link_path)?;

        assert!(matches!(
            load_ui_state(&link_path),
            Err(StatePersistError::UnsafePath { .. })
        ));
        assert!(matches!(
            save_ui_state(&link_path, &captured),
            Err(StatePersistError::UnsafePath { .. })
        ));
        assert_eq!(fs::read(&victim)?, b"untouched");

        let loose_file = state_dir.join("loose-mode.json");
        fs::write(&loose_file, b"{\"version\": 1, \"workspaces\": []}")?;
        fs::set_permissions(&loose_file, fs::Permissions::from_mode(0o644))?;
        assert!(matches!(
            load_ui_state(&loose_file),
            Err(StatePersistError::InsecurePermissions {
                expected: 0o600,
                ..
            })
        ));
        assert!(load_ui_state_or_default(&loose_file).workspaces.is_empty());

        let loose_dir = temp.path().join("loose-dir");
        fs::create_dir_all(&loose_dir)?;
        fs::set_permissions(&loose_dir, fs::Permissions::from_mode(0o755))?;
        let file_in_loose_dir = loose_dir.join("workspace-ui.json");
        write_owner_only(&file_in_loose_dir, b"{\"version\": 1, \"workspaces\": []}")?;
        assert!(matches!(
            load_ui_state(&file_in_loose_dir),
            Err(StatePersistError::InsecurePermissions {
                expected: 0o700,
                ..
            })
        ));
    }

    Ok(())
}

#[test]
fn quick_terminal_cwd_resolution_validates_local_paths_and_rejects_hostile_inputs() {
    #[cfg(windows)]
    let (pane_cwd, project_root, home_dir, fallback, local_file_uri, localhost_uri, expected_uri) = (
        r"C:\workspace\project\crates\app",
        Path::new(r"C:\workspace\project"),
        r"C:\var\home",
        Path::new(r"C:\fallback"),
        "file:///C:/workspace/sub",
        "file://LOCALHOST/C:/workspace/sub",
        PathBuf::from("C:/workspace/sub"),
    );
    #[cfg(not(windows))]
    let (pane_cwd, project_root, home_dir, fallback, local_file_uri, localhost_uri, expected_uri) = (
        "/workspace/project/crates/app",
        Path::new("/workspace/project"),
        "/var/home",
        Path::new("/fallback"),
        "file:///workspace/sub",
        "file://LOCALHOST/workspace/sub",
        PathBuf::from("/workspace/sub"),
    );

    // 1. Live valid local active pane CWD wins over everything else.
    assert_eq!(
        resolve_quick_terminal_cwd(Some(pane_cwd), Some(project_root), Some(home_dir), fallback),
        PathBuf::from(pane_cwd)
    );

    // 2. Valid local `file://` URIs (empty host and case-insensitive `localhost`) normalize cleanly.
    assert_eq!(
        sanitize_local_cwd(local_file_uri),
        Some(expected_uri.clone())
    );
    assert_eq!(sanitize_local_cwd(localhost_uri), Some(expected_uri));

    // 3. Whitespace-only or hostile active pane CWD falls back cleanly to project root -> home -> fallback.
    for hostile in [
        "   ",
        "relative/dir",
        r"\\evil\share",
        "//evil/share",
        r"\\?\C:\foo",
        r"\\.\C:\foo",
        "file://evil.example/tmp",
        "/tmp/bad\0dir",
        "/tmp/\u{202E}bidi",
        "/tmp/\u{00AD}soft",
        "/tmp/[REDACTED:github_token:1234]",
    ] {
        assert_eq!(
            sanitize_local_cwd(hostile),
            None,
            "hostile CWD should be rejected: {hostile:?}"
        );
        assert_eq!(
            resolve_quick_terminal_cwd(Some(hostile), Some(project_root), Some(home_dir), fallback),
            project_root.to_path_buf()
        );
    }

    // 4. Missing/empty project root falls back to home directory.
    assert_eq!(
        resolve_quick_terminal_cwd(None, Some(Path::new("")), Some(home_dir), fallback),
        PathBuf::from(home_dir)
    );

    // 5. Missing home directory falls back to default CWD.
    assert_eq!(
        resolve_quick_terminal_cwd(None, None, None, fallback),
        fallback.to_path_buf()
    );
}

#[test]
fn monitor_state_bounds_panes_sorts_deterministically_and_deduplicates_embedded_rss()
-> Result<(), Box<dyn std::error::Error>> {
    let mut panes: Vec<PaneResourceUsage> = (0..(MAX_TRACKED_PANES + 8) as u64)
        .map(|i| PaneResourceUsage {
            pane_id: PaneId(i + 1),
            shell_pid: Some(1000 + i as u32),
            foreground_process: Some(format!("proc-{i}")),
            process_count: 1,
            cpu_percent: if i == 2 {
                45.0
            } else if i == 5 {
                f32::NAN
            } else {
                1.0
            },
            rss_bytes: if i == 3 { 500_000_000 } else { 10_000 },
        })
        .collect();
    // Tie CPU% on PaneId(4) with PaneId(3) but larger RSS on PaneId(4).
    if let Some(p3) = panes.get_mut(3) {
        p3.cpu_percent = 45.0;
        p3.rss_bytes = 900_000_000;
        p3.foreground_process = Some("claude".to_owned());
    }

    let snapshot = SystemMonitorSnapshot {
        host_cpu_percent: 32.0,
        host_memory_used_bytes: 8 * 1024 * 1024 * 1024,
        host_memory_total_bytes: 16 * 1024 * 1024 * 1024,
        cpu_core_count: 8,
        app_pid: 500,
        app_rss_bytes: 120 * 1024 * 1024,
        app_cpu_percent: 2.0,
        daemon_pid: Some(500),
        daemon_rss_bytes: 120 * 1024 * 1024,
        daemon_cpu_percent: 0.0,
        panes,
    };

    let mut state = MonitorState::default();
    state.apply_snapshot(snapshot);

    let stored = state.snapshot().ok_or("missing snapshot")?;
    assert_eq!(stored.panes.len(), MAX_TRACKED_PANES);
    // Embedded daemon (`daemon_pid == Some(app_pid)`) never double-counts core RSS.
    assert_eq!(stored.termoth_core_rss_bytes(), 120 * 1024 * 1024);
    assert_eq!(state.foreground_process(PaneId(4)), Some("claude"));

    let sorted = state.sorted_panes();
    let first = sorted.first().ok_or("missing top pane")?;
    let second = sorted.get(1).ok_or("missing second pane")?;
    assert_eq!(first.pane_id, PaneId(4));
    assert_eq!(second.pane_id, PaneId(3));

    Ok(())
}
