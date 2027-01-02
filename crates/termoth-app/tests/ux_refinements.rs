#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use termoth_app::chrome::drag_preview::{compute_live_reorder_target, is_in_center_drop_band};
use termoth_app::chrome::titlebar::resolve_titlebar_left_inset_px;
use termoth_app::chrome::{
    InlineRenameState, RenameSurface, RenameTarget, collapse_home_prefix, is_disallowed_ui_char,
    resolve_inline_rename_seed,
};
use termoth_app::monitor_bridge::MonitorState;
use termoth_app::state_persist::{
    MAX_UI_STATE_BYTES, PersistedTab, PersistedUiState, PersistedWorkspace, StatePersistError,
    UI_STATE_SCHEMA_VERSION, load_ui_state, load_ui_state_or_default, save_ui_state,
};
use termoth_app::workspace_view::{
    POST_DROP_CLICK_SUPPRESSION, default_workspace_name, resolve_quick_terminal_cwd,
    resolve_startup_cwd, sanitize_local_cwd, should_suppress_post_drop_click,
};
use termoth_monitor::{MAX_TRACKED_PANES, PaneResourceUsage, SystemMonitorSnapshot};
use termoth_protocol::PaneId;
use termoth_redact::Redactor;
use termoth_theme::WorkspaceColor;
use termoth_ui::MAX_PASTE_BYTES;
use termoth_ui::layout::{
    LayoutError, MAX_WORKSPACE_NAME_CHARS, ProjectId, SplitAxis, TabId, WorkspaceTree,
};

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
        panels: Default::default(),
        forget_age: Default::default(),
        reduced_motion: None,
        ask_before_closing: None,
        terminal_font: Default::default(),
        new_terminals: Default::default(),
        paste_warning: None,
        copy_on_select: None,
        clipboard_write: None,
        version: UI_STATE_SCHEMA_VERSION,
        daemon_instance: None,
        daemon_pid: None,
        daemon_stamped: true,
        windows: Vec::new(),
        workspaces: vec![PersistedWorkspace {
            name: format!("Direct {direct_secret}"),
            root_path: format!("/workspace/{direct_secret}"),
            color: "moss".to_owned(),
            active: false,
            collapsed: false,
            recall: Vec::new(),
            window: None,
            tabs: vec![PersistedTab {
                custom_title: Some(format!("Tab {direct_secret}")),
                pinned: false,
                pane_ids: vec![7],
                pane_titles: direct_pane_titles,
                ..Default::default()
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
            agent_started_at_ms: None,
            shows_another_place: false,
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

#[test]
fn startup_cwd_and_default_naming_avoid_root_and_reject_poisoned_home() {
    #[cfg(windows)]
    let (root_path, home_str, project_path) = (
        Path::new(r"C:\"),
        r"C:\var\home",
        Path::new(r"C:\workspace\termoth"),
    );
    #[cfg(not(windows))]
    let (root_path, home_str, project_path) =
        (Path::new("/"), "/var/home", Path::new("/workspace/termoth"));

    // LaunchServices / shortcut launches with root CWD fall back to user home directory.
    assert_eq!(
        resolve_startup_cwd(Some(root_path), Some(home_str)),
        PathBuf::from(home_str)
    );
    assert_eq!(
        resolve_startup_cwd(None, Some(home_str)),
        PathBuf::from(home_str)
    );
    // Valid non-root CLI CWD is preserved over home directory.
    assert_eq!(
        resolve_startup_cwd(Some(project_path), Some(home_str)),
        project_path.to_path_buf()
    );
    // Root CWD without a valid home still resolves cleanly without panicking.
    assert_eq!(
        resolve_startup_cwd(Some(root_path), None),
        root_path.to_path_buf()
    );

    // Poisoned or hostile `home_dir` values are strictly rejected and never returned.
    for poisoned_home in [
        "   ",
        "relative/home",
        r"\\evil\share",
        "//evil/share",
        r"\\?\C:\var\home",
        r"\\.\C:\var\home",
        "file://evil.example/var/home",
        "/tmp/bad\0home",
        "/tmp/\u{202E}bidi",
        "/tmp/\u{00AD}soft",
        "/tmp/[REDACTED:github_token:1234]",
        "/",
        r"C:\",
    ] {
        assert_eq!(
            resolve_startup_cwd(Some(root_path), Some(poisoned_home)),
            root_path.to_path_buf(),
            "poisoned home_dir should be rejected: {poisoned_home:?}"
        );
        assert_eq!(
            resolve_startup_cwd(None, Some(poisoned_home)),
            root_path.to_path_buf(),
            "poisoned home_dir without process_cwd should fall back to root: {poisoned_home:?}"
        );
    }

    // Trailing slash on exact home path folds cleanly to "~".
    assert_eq!(
        collapse_home_prefix(&format!("{home_str}/"), Some(home_str)),
        "~"
    );
    assert_eq!(
        collapse_home_prefix(r"C:\var\home\", Some(r"C:\var\home")),
        "~"
    );

    // Friendly default workspace names never fall back to "/" or generic lowercase "workspace".
    assert_eq!(
        default_workspace_name(Path::new(home_str), Some(home_str)),
        "Home"
    );
    assert_eq!(
        default_workspace_name(project_path, Some(home_str)),
        "termoth"
    );
    assert_eq!(
        default_workspace_name(root_path, Some(home_str)),
        "Workspace"
    );
}

#[test]
fn inline_rename_seed_single_surface_and_empty_commit_invariants()
-> Result<(), Box<dyn std::error::Error>> {
    // Tab/pane with no custom title opens empty with auto title as muted placeholder.
    assert_eq!(
        resolve_inline_rename_seed(None, "~"),
        (String::new(), "~".to_owned())
    );
    assert_eq!(
        resolve_inline_rename_seed(Some("   "), "termoth"),
        (String::new(), "termoth".to_owned())
    );
    // Existing custom title pre-fills draft for direct editing.
    assert_eq!(
        resolve_inline_rename_seed(Some("Backend"), "~"),
        ("Backend".to_owned(), "~".to_owned())
    );

    // Single-surface isolation: renaming in Sidebar never renders on PaneHeader.
    let mut rename = InlineRenameState::start(
        RenameTarget::Tab(TabId(7)),
        RenameSurface::Sidebar,
        "Backend",
        "~",
    );
    assert!(rename.matches(RenameTarget::Tab(TabId(7)), RenameSurface::Sidebar));
    assert!(!rename.matches(RenameTarget::Tab(TabId(7)), RenameSurface::PaneHeader));

    // Select-all replaces entire draft on next printable input and clears on backspace.
    assert!(rename.select_all());
    assert!(rename.is_all_selected());
    assert!(rename.push_str("API"));
    assert_eq!(rename.draft, "API");
    assert!(!rename.is_all_selected());
    assert!(rename.select_all());
    assert!(rename.pop_char());
    assert_eq!(rename.trimmed_draft(), None);

    // `select_all` + oversized multibyte UTF-8 paste replaces draft cleanly at char boundary,
    // strips disallowed control/Bidi chars, and caps strictly at `MAX_WORKSPACE_NAME_CHARS`.
    assert!(rename.push_str("old"));
    assert!(rename.select_all());
    assert!(!rename.push_str("\x07\u{202E}"));
    assert!(rename.is_all_selected());
    assert_eq!(rename.draft, "old");

    let oversized_multibyte = format!("\u{202E}\x07{}", "é🚀".repeat(MAX_WORKSPACE_NAME_CHARS));
    assert!(rename.push_str(&oversized_multibyte));
    assert!(!rename.is_all_selected());
    assert_eq!(rename.draft.chars().count(), MAX_WORKSPACE_NAME_CHARS);
    assert!(!rename.draft.chars().any(is_disallowed_ui_char));
    assert!(rename.draft.starts_with("é🚀"));

    // Multi-MiB disallowed paste stops scanning at `MAX_PASTE_BYTES` on a valid UTF-8 boundary.
    let mut beyond_limit = "\u{202E}".repeat(MAX_PASTE_BYTES / 3 + 4);
    beyond_limit.push_str("tail");
    let mut bounded_rename = InlineRenameState::start(
        RenameTarget::Tab(TabId(8)),
        RenameSurface::Sidebar,
        &beyond_limit,
        &beyond_limit,
    );
    assert!(bounded_rename.draft.is_empty());
    assert!(bounded_rename.placeholder.is_empty());
    assert!(!bounded_rename.push_str(&beyond_limit));

    // Manual redacted `Debug` never leaks raw `draft` or `placeholder`.
    let secret_draft = concat!("ghp", "_", "0123456789abcdefghij", "0123456789abcdef");
    let secret_placeholder = concat!("AKIA", "0123456789ABCDEF");
    let secret_rename = InlineRenameState::start(
        RenameTarget::Tab(TabId(9)),
        RenameSurface::PaneHeader,
        secret_draft,
        secret_placeholder,
    );
    let debug_out = format!("{secret_rename:?}");
    assert!(!debug_out.contains(secret_draft));
    assert!(!debug_out.contains(secret_placeholder));

    // Empty commit clears tab/pane custom titles back to auto path while keeping workspace name.
    let mut tree = WorkspaceTree::new();
    tree.add_project(
        ProjectId(1),
        "Home",
        PathBuf::from("/workspace/home"),
        TabId(10),
        "~",
        PaneId(100),
    )?;
    tree.rename_tab(TabId(10), Some("Custom Tab".to_owned()))?;
    tree.rename_pane(PaneId(100), Some("Custom Pane".to_owned()))?;
    tree.rename_tab(TabId(10), None)?;
    tree.rename_pane(PaneId(100), None)?;
    let tab = tree.active_tab().ok_or("missing active tab")?;
    assert_eq!(tab.custom_title, None);
    assert_eq!(tree.pane_custom_title(PaneId(100)), None);
    assert_eq!(
        tree.rename_project(ProjectId(1), "   "),
        Err(LayoutError::InvalidName)
    );
    assert_eq!(tree.active_project().map(|p| p.name.as_str()), Some("Home"));

    Ok(())
}

#[test]
fn live_reorder_target_prevents_tall_short_oscillation_and_places_cross_workspace() {
    // Tall-vs-short stability: short card A (60px, idx 0) dragging down over tall card B
    // (250px, idx 1, y = 68..318, center = 193, hysteresis = 12).
    assert_eq!(
        compute_live_reorder_target(Some(0), 1, 200.0, Some(190.0), 68.0, 250.0),
        None
    );
    // Crossing past `193 + 12 = 205` moving downward swaps A past B to index 1.
    assert_eq!(
        compute_live_reorder_target(Some(0), 1, 206.0, Some(200.0), 68.0, 250.0),
        Some(1)
    );
    // Immediately after swap, B sits at idx 0 (y = 0..250, center = 125) and A at idx 1.
    // Pointer remaining at 206, jittering to 205, or drifting up to 150 must NEVER oscillate back.
    assert_eq!(
        compute_live_reorder_target(Some(1), 0, 206.0, Some(206.0), 0.0, 250.0),
        None
    );
    assert_eq!(
        compute_live_reorder_target(Some(1), 0, 205.0, Some(206.0), 0.0, 250.0),
        None
    );
    assert_eq!(
        compute_live_reorder_target(Some(1), 0, 150.0, Some(205.0), 0.0, 250.0),
        None
    );
    // Only crossing above B's new upper hysteresis threshold (`125 - 12 = 113`) moving up swaps back.
    assert_eq!(
        compute_live_reorder_target(Some(1), 0, 110.0, Some(150.0), 0.0, 250.0),
        Some(0)
    );

    // Monotonic direction guard: crossing threshold while moving backward does not trigger forward swap.
    assert_eq!(
        compute_live_reorder_target(Some(0), 1, 206.0, Some(212.0), 68.0, 250.0),
        None
    );

    // Cross-workspace entry seats cleanly before or after the hovered tab row.
    assert_eq!(
        compute_live_reorder_target(None, 1, 60.0, Some(55.0), 50.0, 46.0),
        Some(1)
    );
    assert_eq!(
        compute_live_reorder_target(None, 1, 85.0, Some(80.0), 50.0, 46.0),
        Some(2)
    );

    // Non-finite, zero-extent, and extreme-index bounds fail closed without panicking or overflowing.
    assert_eq!(
        compute_live_reorder_target(Some(0), 1, f32::NAN, None, 0.0, 46.0),
        None
    );
    assert_eq!(
        compute_live_reorder_target(Some(0), 1, 20.0, None, 0.0, 0.0),
        None
    );
    assert_eq!(
        compute_live_reorder_target(None, usize::MAX, 85.0, Some(80.0), 50.0, 46.0),
        Some(usize::MAX)
    );
    assert_eq!(
        compute_live_reorder_target(
            Some(usize::MAX),
            usize::MAX - 1,
            85.0,
            Some(80.0),
            50.0,
            46.0
        ),
        None
    );
}

#[test]
fn titlebar_left_inset_collapses_in_macos_fullscreen_and_narrow_chrome() {
    let windowed_inset = resolve_titlebar_left_inset_px(true, false, 1220.0);
    let windowed_narrow_inset = resolve_titlebar_left_inset_px(true, false, 640.0);
    let fullscreen_inset = resolve_titlebar_left_inset_px(true, true, 1440.0);
    let fullscreen_compact_inset = resolve_titlebar_left_inset_px(true, true, 760.0);
    let non_macos_inset = resolve_titlebar_left_inset_px(false, false, 1220.0);
    let non_macos_compact_inset = resolve_titlebar_left_inset_px(false, false, 640.0);
    let non_finite_inset = resolve_titlebar_left_inset_px(false, false, f32::NAN);

    // macOS windowed reserves the same traffic-light gutter regardless of viewport width.
    assert_eq!(windowed_inset.to_bits(), windowed_narrow_inset.to_bits());

    // macOS fullscreen hides traffic lights and collapses to a strictly smaller positive inset
    // matching non-macOS chrome.
    assert!(fullscreen_inset > 0.0);
    assert!(fullscreen_inset < windowed_inset);
    assert_eq!(non_macos_inset.to_bits(), fullscreen_inset.to_bits());

    // Compact viewports tighten the inset further while staying positive and matching across OSes.
    assert!(fullscreen_compact_inset > 0.0);
    assert!(fullscreen_compact_inset < fullscreen_inset);
    assert_eq!(
        non_macos_compact_inset.to_bits(),
        fullscreen_compact_inset.to_bits()
    );

    // Non-finite widths fail safe to the standard inset rather than collapsing unexpectedly.
    assert_eq!(non_finite_inset.to_bits(), non_macos_inset.to_bits());
}

#[test]
fn post_drop_click_suppression_window_and_center_drop_band_invariants() {
    let base = Instant::now();
    // Without a recent drag, clicks are never suppressed.
    assert!(!should_suppress_post_drop_click(None, base));

    // Strictly inside `< 300ms` cooldown after drag end -> synthetic pointer clicks suppressed.
    assert!(should_suppress_post_drop_click(Some(base), base));
    assert!(should_suppress_post_drop_click(
        Some(base),
        base + POST_DROP_CLICK_SUPPRESSION - Duration::from_millis(1)
    ));
    // At or after `>= 300ms` -> clicks proceed normally.
    assert!(!should_suppress_post_drop_click(
        Some(base),
        base + POST_DROP_CLICK_SUPPRESSION
    ));
    assert!(!should_suppress_post_drop_click(
        Some(base),
        base + POST_DROP_CLICK_SUPPRESSION + Duration::from_millis(50)
    ));

    // Cross-workspace center drop-into hysteresis accepts strictly `0.25..=0.75` and fails closed.
    assert!(!is_in_center_drop_band(124.0, 100.0, 100.0));
    assert!(is_in_center_drop_band(125.0, 100.0, 100.0));
    assert!(is_in_center_drop_band(150.0, 100.0, 100.0));
    assert!(is_in_center_drop_band(175.0, 100.0, 100.0));
    assert!(!is_in_center_drop_band(176.0, 100.0, 100.0));
    assert!(!is_in_center_drop_band(f32::NAN, 100.0, 100.0));
    assert!(!is_in_center_drop_band(150.0, 100.0, 0.0));
}

#[test]
fn update_notice_reads_releases_strictly_and_stays_quiet_when_off() {
    use termoth_app::updates::{
        CheckFailed, Notice, Release, Tag, Updates, parse_bundle_build, parse_tag, read_latest,
    };

    for tag in [
        "1.2",
        "v01.2.3",
        "v1.2.3/../x",
        "v1.2.3+meta",
        "V1.2.3",
        " 1.2.3",
    ] {
        assert_eq!(parse_tag(tag), Tag::Unreadable, "{tag}");
    }
    assert_eq!(parse_tag("v9.0.0-rc.1"), Tag::Prerelease);
    let pre = br#"{"tag_name":"v9.0.0","prerelease":true}"#;
    assert_eq!(read_latest(200, pre), Ok(None));
    assert_eq!(read_latest(404, b""), Ok(None));
    assert_eq!(read_latest(403, b""), Err(CheckFailed));

    let body = br#"{"tag_name":"v0.2.0","html_url":"https://example.invalid/"}"#;
    let latest: Option<Release> = read_latest(200, body).unwrap_or_default();
    let newer = latest.filter(|release| release.is_newer_than("0.1.9"));
    assert_eq!(
        newer.map(|release| release.page_url()).as_deref(),
        Some("https://github.com/mussitech/termoth/releases/tag/v0.2.0")
    );
    assert!(latest.is_some_and(|release| {
        release.is_newer_than("0.2.0-rc.1")
            && !release.is_newer_than("0.2.0")
            && !release.is_newer_than("0.10.0")
    }));

    // Switched off, only the person's own check sends a request.
    let mut updates = Updates::default();
    assert!(updates.begin(false, false).is_none());
    let sent = updates.begin(false, true).map(|request| request.ticket);
    updates.finish(sent.unwrap_or_default(), Ok(latest), "0.1.0", false);
    assert_eq!(updates.notice(), latest.map(Notice::Update));

    // A newer build installed over the app wins over a release.
    updates.installed_newer = true;
    assert_eq!(updates.notice(), Some(Notice::Restart));
    let plist = |built: u64| {
        parse_bundle_build(&format!(
            "<key>CFBundleShortVersionString</key><string>0.1.0</string>\
             <key>TermothBuildTime</key><string>{built}</string>"
        ))
    };
    assert!(plist(2) > plist(1));
}

#[test]
fn turning_update_checks_off_is_never_lost() -> Result<(), Box<dyn std::error::Error>> {
    use termoth_app::state_persist::update_choice_path;
    use termoth_app::updates::CheckSwitch;

    let temp = TempTestDir::new("update-choice")?;
    let layout = temp.path().join("state").join("workspace-ui.json");
    let choice = update_choice_path(&layout);
    let open = || CheckSwitch::new(Some(choice.clone()));

    let mut first = open();
    assert!(first.enabled(), "no file means on");
    first.set(false);
    // Another window writes its whole layout, and the layout file is then rejected.
    save_ui_state(&layout, &PersistedUiState::default())?;
    write_owner_only(&layout, b"{")?;
    assert!(!open().enabled());

    write_owner_only(&choice, b"maybe")?;
    assert!(
        !open().enabled(),
        "a choice that cannot be read sends nothing"
    );

    let mut nowhere = CheckSwitch::new(None);
    nowhere.set(false);
    nowhere.refresh();
    assert!(!nowhere.enabled() && nowhere.problem().is_some());
    Ok(())
}

#[test]
fn restart_confirmation_promises_terminals_only_when_a_separate_daemon_holds_them() {
    use termoth_app::chrome::update_pill::restart_confirmation;

    // Hosted here, whether connected or not: everything closes.
    for connected in [true, false] {
        let hosted = restart_confirmation(true, connected);
        assert!(hosted.destructive && hosted.body.contains("every open terminal closes"));
    }
    let separate = restart_confirmation(false, true);
    assert!(!separate.destructive && separate.body.contains("terminals stay"));
    let unknown = restart_confirmation(false, false);
    assert!(unknown.body.contains("cannot tell") && !unknown.body.contains("terminals stay"));
}

#[test]
fn a_half_copied_bundle_does_not_count() -> Result<(), Box<dyn std::error::Error>> {
    use termoth_app::updates::{look_at_bundle, settled};

    let temp = TempTestDir::new("bundle")?;
    let bundle = temp.path().join("Termoth.app");
    let contents = bundle.join("Contents");
    fs::create_dir_all(contents.join("MacOS"))?;
    fs::write(
        contents.join("Info.plist"),
        "<key>CFBundleShortVersionString</key><string>0.1.0</string>",
    )?;
    assert_eq!(look_at_bundle(&bundle), None, "no executable yet");
    let executable = contents.join("MacOS").join("Termoth");
    fs::write(&executable, b"half")?;
    let first = look_at_bundle(&bundle);
    assert!(first.is_some());
    fs::write(&executable, b"half and the rest")?;
    assert_eq!(settled(first, look_at_bundle(&bundle)), None);
    let whole = look_at_bundle(&bundle);
    assert_eq!(settled(whole, look_at_bundle(&bundle)), whole);
    Ok(())
}

#[test]
fn two_windows_keep_each_others_choices_and_an_upgrade_keeps_the_old_ones()
-> Result<(), Box<dyn std::error::Error>> {
    use termoth_app::state_persist::{Choice, UiStateSaver};

    let temp = TempTestDir::new("choices")?;
    let path = temp.path().join("state").join("workspace-ui.json");
    let mut old = PersistedUiState::default();
    old.panels.sidebar_width = Some(300);
    old.panels.agent_roster_width = Some(300);
    old.terminal_font.font_size = Some(18);
    save_ui_state(&path, &old)?;

    let first = UiStateSaver::spawn(path.clone())?;
    let second = UiStateSaver::spawn(path.clone())?;
    assert!(first.save_choice(Choice::FontSize, &20_u8));
    assert!(second.save_choice(Choice::SidebarWidth, &None::<u16>));
    // The other window writes its whole layout, from what it loaded before either choice.
    second.schedule(old);
    second.finish();
    write_owner_only(&path.with_file_name("choice-agent_roster_width"), b"{")?;

    let shown = first.with_choices(&load_ui_state(&path)?);
    assert_eq!(shown.terminal_font.font_size, Some(20));
    assert_eq!(
        shown.panels.sidebar_width, None,
        "a reset width stays reset"
    );
    assert_eq!(shown.panels.agent_roster_width, Some(300));
    Ok(())
}
