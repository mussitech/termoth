#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use termoth_app::monitor_bridge::{
    MonitorState, TelemetrySeverity, classify_percent_severity, classify_pressure,
};
use termoth_app::state_persist::{
    MAX_UI_STATE_BYTES, PersistedUiState, StatePersistError, UI_STATE_SCHEMA_VERSION,
    load_ui_state, load_ui_state_or_default, save_ui_state,
};
use termoth_app::workspace_view::resolve_quick_terminal_cwd;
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

    // Reject oversized files (> MAX_UI_STATE_BYTES) strictly and fail-open on default loader.
    let oversized_path = state_dir.join("oversized.json");
    fs::write(&oversized_path, vec![b' '; MAX_UI_STATE_BYTES + 1])?;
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

    // Corrupt JSON and future schema versions fail cleanly without panicking.
    let corrupt_path = state_dir.join("corrupt.json");
    fs::write(&corrupt_path, b"{not valid json")?;
    assert!(load_ui_state(&corrupt_path).is_err());
    assert!(
        load_ui_state_or_default(&corrupt_path)
            .workspaces
            .is_empty()
    );

    let future_path = state_dir.join("future.json");
    fs::write(&future_path, b"{\"version\": 99, \"workspaces\": []}")?;
    assert!(matches!(
        load_ui_state(&future_path),
        Err(StatePersistError::UnsupportedVersion {
            found: 99,
            supported: UI_STATE_SCHEMA_VERSION,
        })
    ));

    // Symlink targets must be rejected on both load and save without touching the link target.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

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
    }

    Ok(())
}

#[test]
fn quick_terminal_cwd_resolution_follows_active_pane_project_home_fallback_hierarchy() {
    let fallback = Path::new("/fallback");
    let project_root = Path::new("/workspace/project");

    // 1. Live active pane CWD wins over everything else.
    assert_eq!(
        resolve_quick_terminal_cwd(
            Some("/workspace/project/crates/app"),
            Some(project_root),
            Some("/var/home"),
            fallback,
        ),
        PathBuf::from("/workspace/project/crates/app")
    );

    // 2. Whitespace-only pane CWD falls back to active project root.
    assert_eq!(
        resolve_quick_terminal_cwd(Some("   "), Some(project_root), Some("/var/home"), fallback),
        PathBuf::from("/workspace/project")
    );

    // 3. Missing/empty project root falls back to home directory.
    assert_eq!(
        resolve_quick_terminal_cwd(None, Some(Path::new("")), Some("/var/home"), fallback),
        PathBuf::from("/var/home")
    );

    // 4. Missing home directory falls back to default CWD.
    assert_eq!(
        resolve_quick_terminal_cwd(None, None, None, fallback),
        PathBuf::from("/fallback")
    );
}

#[test]
fn monitor_state_bounds_panes_sorts_deterministically_and_classifies_pressure()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        classify_percent_severity(f32::NAN),
        TelemetrySeverity::Normal
    );
    assert_eq!(
        classify_percent_severity(f32::INFINITY),
        TelemetrySeverity::Normal
    );
    assert_eq!(classify_percent_severity(75.0), TelemetrySeverity::Normal);
    assert_eq!(classify_percent_severity(75.1), TelemetrySeverity::Warning);
    assert_eq!(classify_percent_severity(90.0), TelemetrySeverity::Warning);
    assert_eq!(classify_percent_severity(90.1), TelemetrySeverity::Critical);
    assert_eq!(classify_pressure(10.0, 92.5), TelemetrySeverity::Critical);
    assert_eq!(classify_pressure(80.0, 20.0), TelemetrySeverity::Warning);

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
