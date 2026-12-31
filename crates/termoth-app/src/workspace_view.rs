use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, FontStyle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Render, ScrollDelta, ScrollEvent,
    SharedString, StatefulInteractiveElement, Styled, Task, WeakEntity, Window, div, px,
};
use termoth_git::{RepoSnapshot, WorktreeKind};
use termoth_protocol::{
    PaneId, PaneStatus, PaneStatusUpdate, PaneSummary, SpawnPaneRequest, TerminalSize,
};
use termoth_redact::Redactor;
use termoth_theme::CursorState;
use termoth_ui::layout::{LayoutRect, ProjectId, SplitAxis, SplitDirection, TabId, WorkspaceTree};
use termoth_ui::{
    CommandBlockMarker, TerminalViewport, TermothTheme, ViewportRow, mono_font, rgb_to_hsla,
};
use termoth_vt::{KeyAction, KeyCode, KeyEventInput, KeyMods, UnderlineStyle};

use crate::chrome::find_bar::{FindBarActions, FindState, render_find_bar};
use crate::chrome::footer::{DaemonConnectionState, FooterActions, FooterModel, render_footer};
use crate::chrome::palette::{PaletteActions, PaletteCommand, PaletteState, render_palette};
use crate::chrome::sidebar::{
    SidebarActions, SidebarPaneItem, SidebarProjectItem, SidebarTabItem, render_sidebar,
};
use crate::chrome::split_view::{SplitResizeCallback, render_split_node};
use crate::chrome::titlebar::{TitlebarActions, TitlebarTabItem, render_titlebar};
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, SanitizedGitSummary, aggregate_cursor_state,
    format_primary_shortcut, is_disallowed_ui_char, pane_status_to_cursor_state,
    sanitize_display_text_opt, ui_body_font, ui_label_font,
};
use crate::git_bridge::{
    GitBridge, GitSnapshotCache, GitUiEvent, format_head_ref, is_broken_worktree,
};
use crate::runtime::{DaemonBridge, DaemonUiEvent, SpawnPurpose, TokioRuntimeGlobal};

const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
const MAX_DAEMON_EVENT_BATCH: usize = 32;
const MAX_GIT_EVENT_BATCH: usize = 16;

/// Approximate logical glyph cell metrics for `JetBrains Mono` at `14px` / `20px` line height.
const TERMINAL_CELL_WIDTH_PX: f32 = 8.4;
const TERMINAL_CELL_HEIGHT_PX: f32 = 20.0;
const TERMINAL_PADDING_X_PX: f32 = 12.0;
const TERMINAL_PADDING_Y_PX: f32 = 8.0;

struct PaneEntry {
    viewport: TerminalViewport,
    status: PaneStatus,
    title: Option<String>,
    cwd: Option<String>,
    last_exit_code: Option<i32>,
    last_applied_seq: Option<u64>,
}

impl fmt::Debug for PaneEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaneEntry")
            .field("cols", &self.viewport.cols())
            .field("rows", &self.viewport.rows())
            .field("status", &self.status)
            .field("last_applied_seq", &self.last_applied_seq)
            .finish_non_exhaustive()
    }
}

/// Root GPUI desktop shell view owning the workspace split tree, live terminal viewport mirrors,
/// `termoth-daemon` Tokio bridge, `termoth-git` watcher bridge, and canonical Termoth chrome.
pub struct WorkspaceView {
    focus_handle: FocusHandle,
    workspace: WorkspaceTree,
    panes: HashMap<PaneId, PaneEntry>,
    daemon: DaemonBridge,
    daemon_state: DaemonConnectionState,
    daemon_error: Option<String>,
    git: Option<GitBridge>,
    git_snapshots: GitSnapshotCache,
    redactor: Option<Redactor>,
    next_project_id: u64,
    next_tab_id: u64,
    hovered_tab: Option<TabId>,
    sidebar_open: bool,
    palette: PaletteState,
    find_bar: FindState,
    default_cwd: PathBuf,
    last_reported_sizes: HashMap<PaneId, (u16, u16)>,
    _daemon_pump: Task<()>,
    _git_pump: Option<Task<()>>,
}

impl fmt::Debug for WorkspaceView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspaceView")
            .field("daemon_state", &self.daemon_state)
            .field("pane_count", &self.panes.len())
            .field("sidebar_open", &self.sidebar_open)
            .field("palette_open", &self.palette.open)
            .field("find_bar_open", &self.find_bar.open)
            .finish_non_exhaustive()
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl WorkspaceView {
    /// Initializes the workspace shell, connects or starts `termothd`, launches `GitBridge`,
    /// and starts pumping bounded `async_channel` streams on GPUI's foreground executor.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        let rt_handle = cx.global::<TokioRuntimeGlobal>().handle();
        let (daemon, daemon_rx) = DaemonBridge::start(rt_handle);

        let default_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let redactor = match Redactor::new() {
            Ok(redactor) => Some(redactor),
            Err(err) => {
                tracing::error!(
                    error = %err,
                    "failed to initialize UI secret redactor; chrome display text will fail closed"
                );
                None
            }
        };

        let (git, git_pump) = match GitBridge::start() {
            Ok((git, git_rx)) => {
                git.watch_dir(default_cwd.clone());
                let pump = cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    while let Ok(first) = git_rx.recv().await {
                        let mut batch = Vec::with_capacity(MAX_GIT_EVENT_BATCH);
                        batch.push(first);
                        while batch.len() < MAX_GIT_EVENT_BATCH {
                            match git_rx.try_recv() {
                                Ok(ev) => batch.push(ev),
                                Err(_) => break,
                            }
                        }
                        let updated = this.update(cx, |view, cx| {
                            for ev in batch {
                                view.handle_git_event(ev);
                            }
                            cx.notify();
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                });
                (Some(git), Some(pump))
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to start git watcher bridge");
                (None, None)
            }
        };

        let daemon_pump = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Ok(first) = daemon_rx.recv().await {
                let mut batch = Vec::with_capacity(MAX_DAEMON_EVENT_BATCH);
                batch.push(first);
                while batch.len() < MAX_DAEMON_EVENT_BATCH {
                    match daemon_rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                let updated = this.update(cx, |view, cx| {
                    for ev in batch {
                        view.handle_daemon_event(ev);
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });

        Self {
            focus_handle,
            workspace: WorkspaceTree::new(),
            panes: HashMap::new(),
            daemon,
            daemon_state: DaemonConnectionState::Connecting,
            daemon_error: None,
            git,
            git_snapshots: GitSnapshotCache::default(),
            redactor,
            next_project_id: 1,
            next_tab_id: 1,
            hovered_tab: None,
            sidebar_open: true,
            palette: PaletteState::default(),
            find_bar: FindState::default(),
            default_cwd,
            last_reported_sizes: HashMap::new(),
            _daemon_pump: daemon_pump,
            _git_pump: git_pump,
        }
    }

    fn alloc_project_id(&mut self) -> ProjectId {
        let id = ProjectId(self.next_project_id);
        self.next_project_id = self.next_project_id.saturating_add(1);
        id
    }

    fn alloc_tab_id(&mut self) -> TabId {
        let id = TabId(self.next_tab_id);
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        id
    }

    fn sanitize(&self, raw: &str) -> String {
        sanitize_display_text_opt(self.redactor.as_ref(), raw, DEFAULT_MAX_DISPLAY_CHARS)
    }

    fn sanitize_git_snapshot(&self, snapshot: &RepoSnapshot) -> SanitizedGitSummary {
        let head_label = SharedString::from(self.sanitize(&format_head_ref(&snapshot.head_ref)));
        let worktree_tag = match &snapshot.worktree_kind {
            WorktreeKind::Main => None,
            WorktreeKind::Linked { name } => {
                Some(SharedString::from(format!("wt:{}", self.sanitize(name))))
            }
        };
        SanitizedGitSummary {
            head_label,
            worktree_tag,
            is_dirty: snapshot.is_dirty,
            staged: snapshot.staged,
            unstaged: snapshot.unstaged,
            untracked: snapshot.untracked,
            broken_worktree: is_broken_worktree(snapshot),
        }
    }

    fn watch_path(&self, path: &Path) {
        if let Some(git) = self.git.as_ref() {
            git.watch_dir(path.to_path_buf());
        }
    }

    fn git_snapshot_for_path(&self, path: &Path) -> Option<SanitizedGitSummary> {
        self.git_snapshots
            .lookup(path)
            .map(|snap| self.sanitize_git_snapshot(snap))
    }

    fn handle_git_event(&mut self, event: GitUiEvent) {
        match event {
            GitUiEvent::Snapshot {
                watch_keys,
                canonical_worktree_root,
                snapshot,
            } => {
                self.git_snapshots
                    .insert(watch_keys, canonical_worktree_root, *snapshot);
            }
            GitUiEvent::Error { path, message } => {
                let safe_path = self.sanitize(&path.to_string_lossy());
                let safe_message = self.sanitize(&message);
                tracing::debug!(
                    path = %safe_path,
                    error = %safe_message,
                    "git bridge watch notice"
                );
            }
        }
    }

    fn request_reconnect(&mut self) {
        if !matches!(self.daemon_state, DaemonConnectionState::Disconnected) {
            return;
        }
        self.daemon_state = DaemonConnectionState::Reconnecting;
        self.daemon_error = None;
        self.daemon.reconnect();
    }

    fn reset_connection_tracking(&mut self) {
        self.last_reported_sizes.clear();
        for entry in self.panes.values_mut() {
            entry.last_applied_seq = None;
        }
    }

    fn handle_daemon_event(&mut self, event: DaemonUiEvent) {
        match event {
            DaemonUiEvent::Connected {
                existing_panes,
                embedded,
            } => {
                tracing::info!(
                    existing_panes = existing_panes.len(),
                    embedded,
                    "connected to termothd"
                );
                self.daemon_state = DaemonConnectionState::Connected;
                self.daemon_error = None;
                self.reset_connection_tracking();
                self.sync_existing_panes(existing_panes);
            }
            DaemonUiEvent::ConnectionFailed { message } => {
                self.daemon_state = DaemonConnectionState::Disconnected;
                self.daemon_error = Some(self.sanitize(&message));
                self.reset_connection_tracking();
            }
            DaemonUiEvent::Disconnected => {
                self.daemon_state = DaemonConnectionState::Disconnected;
                self.reset_connection_tracking();
            }
            DaemonUiEvent::PaneList { panes } => {
                self.sync_existing_panes(panes);
            }
            DaemonUiEvent::PaneSpawned {
                pane_id,
                purpose,
                initial_size,
            } => {
                self.on_pane_spawned(pane_id, purpose, initial_size);
            }
            DaemonUiEvent::PaneAttached(attached) => {
                let pane_id = attached.pane_id;
                if !self.workspace.contains_pane(pane_id) {
                    tracing::debug!(
                        %pane_id,
                        "ignoring PaneAttached for pane no longer present in workspace"
                    );
                    self.daemon.detach_pane(pane_id);
                    return;
                }
                let seq = attached.seq;
                let cols = attached.frame.cols.max(1);
                let rows = attached.frame.rows.max(1);
                if let Some(entry) = self.ensure_pane_entry(pane_id, cols, rows) {
                    if entry.last_applied_seq.is_some_and(|prev| seq <= prev) {
                        return;
                    }
                    if let Err(err) = entry
                        .viewport
                        .apply_delta_with_modes(&attached.frame, attached.key_mode)
                    {
                        tracing::debug!(%pane_id, error = %err, "failed to apply initial viewport snapshot");
                    }
                    entry.status = attached.summary.status;
                    entry.title = attached.summary.title.clone();
                    entry.cwd = attached.summary.cwd.clone();
                    entry.last_applied_seq = Some(seq);
                }
                if let Some(cwd) = attached.summary.cwd.as_deref() {
                    self.watch_path(Path::new(cwd));
                }
                self.refresh_tab_metadata_for_pane(pane_id);
                self.daemon.frame_ack(pane_id, seq);
                if self.find_bar.open && self.workspace.active_pane() == Some(pane_id) {
                    self.recompute_active_find_matches();
                }
            }
            DaemonUiEvent::RenderDelta {
                pane_id,
                seq,
                delta,
            } => {
                let Some(entry) = self.panes.get_mut(&pane_id) else {
                    if !self.workspace.contains_pane(pane_id) {
                        self.daemon.detach_pane(pane_id);
                    }
                    return;
                };
                if entry.last_applied_seq.is_some_and(|prev| seq <= prev) {
                    return;
                }
                if let Err(err) = entry.viewport.apply_delta(&delta) {
                    tracing::debug!(%pane_id, error = %err, "failed to apply render delta");
                }
                entry.last_applied_seq = Some(seq);
                self.daemon.frame_ack(pane_id, seq);
                if self.find_bar.open && self.workspace.active_pane() == Some(pane_id) {
                    self.recompute_active_find_matches();
                }
            }
            DaemonUiEvent::KeyModeChanged { pane_id, key_mode } => {
                if let Some(entry) = self.panes.get_mut(&pane_id)
                    && let Err(err) = entry.viewport.sync_key_modes(key_mode)
                {
                    tracing::debug!(%pane_id, error = %err, "failed to sync key mode state");
                }
            }
            DaemonUiEvent::PaneStatusUpdate(update) => {
                self.apply_pane_status_update(update);
            }
            DaemonUiEvent::PaneClosed { pane_id, .. } => {
                self.panes.remove(&pane_id);
                self.last_reported_sizes.remove(&pane_id);
                let _ = self.workspace.close_pane(pane_id);
                self.evict_hidden_tab_images();
                self.resync_visible_kitty_images();
                if self.find_bar.open {
                    self.recompute_active_find_matches();
                }
            }
            DaemonUiEvent::ApprovalRequest(req) => {
                if let Some(entry) = self.panes.get_mut(&req.pane_id) {
                    entry.status = PaneStatus::NeedsYou;
                }
                self.refresh_tab_metadata_for_pane(req.pane_id);
            }
            DaemonUiEvent::ApprovalResolved { .. } | DaemonUiEvent::HookEventNotice(_) => {}
            DaemonUiEvent::Error { context, message } => {
                let safe_message = self.sanitize(&message);
                tracing::warn!(context, error = %safe_message, "daemon RPC reported error");
            }
        }
    }

    fn sync_existing_panes(&mut self, existing: Vec<PaneSummary>) {
        if existing.is_empty() {
            if self.workspace.projects().is_empty() {
                self.spawn_pane_request(self.default_cwd.clone(), None, SpawnPurpose::Initial);
            }
            return;
        }

        let mut attached_any = false;
        for summary in existing {
            let pane_id = summary.pane_id;
            let cols = summary.size.cols.max(1);
            let rows = summary.size.rows.max(1);
            if let Some(entry) = self.ensure_pane_entry(pane_id, cols, rows) {
                entry.status = summary.status;
                entry.title = summary.title.clone();
                entry.cwd = summary.cwd.clone();
            }

            let pane_cwd = summary
                .cwd
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| self.default_cwd.clone());
            self.watch_path(&pane_cwd);

            if !self.workspace.contains_pane(pane_id) {
                let tab_title = summary
                    .title
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| self.sanitize(s))
                    .unwrap_or_else(|| folder_display_name(&pane_cwd));

                if let Some(existing_project_id) = self.find_project_by_path(&pane_cwd) {
                    let tab_id = self.alloc_tab_id();
                    let _ = self
                        .workspace
                        .add_tab(existing_project_id, tab_id, tab_title, pane_id);
                } else {
                    let project_id = self.alloc_project_id();
                    let tab_id = self.alloc_tab_id();
                    let project_name = folder_display_name(&pane_cwd);
                    let _ = self.workspace.add_project(
                        project_id,
                        project_name,
                        pane_cwd,
                        tab_id,
                        tab_title,
                        pane_id,
                    );
                }
            }

            self.refresh_tab_metadata_for_pane(pane_id);
            self.daemon.attach_pane(pane_id, summary.size);
            attached_any = true;
        }

        if attached_any && self.find_bar.open {
            self.recompute_active_find_matches();
        }
    }

    fn find_project_by_path(&self, path: &Path) -> Option<ProjectId> {
        self.workspace
            .projects()
            .iter()
            .find(|project| project.root_path == path)
            .map(|project| project.id)
    }

    fn ensure_pane_entry(
        &mut self,
        pane_id: PaneId,
        cols: u16,
        rows: u16,
    ) -> Option<&mut PaneEntry> {
        match self.panes.entry(pane_id) {
            Entry::Occupied(entry) => Some(entry.into_mut()),
            Entry::Vacant(slot) => {
                let viewport = match TerminalViewport::new(cols, rows)
                    .or_else(|_| TerminalViewport::new(DEFAULT_COLS, DEFAULT_ROWS))
                {
                    Ok(viewport) => viewport,
                    Err(err) => {
                        tracing::error!(%pane_id, error = %err, "failed to allocate terminal viewport");
                        return None;
                    }
                };
                Some(slot.insert(PaneEntry {
                    viewport,
                    status: PaneStatus::Idle,
                    title: None,
                    cwd: None,
                    last_exit_code: None,
                    last_applied_seq: None,
                }))
            }
        }
    }

    fn on_pane_spawned(
        &mut self,
        pane_id: PaneId,
        purpose: SpawnPurpose,
        initial_size: TerminalSize,
    ) {
        let cols = initial_size.cols.max(1);
        let rows = initial_size.rows.max(1);
        let _ = self.ensure_pane_entry(pane_id, cols, rows);

        match purpose {
            SpawnPurpose::Initial => {
                let project_id = self.alloc_project_id();
                let tab_id = self.alloc_tab_id();
                let name = folder_display_name(&self.default_cwd);
                let _ = self.workspace.add_project(
                    project_id,
                    name.clone(),
                    self.default_cwd.clone(),
                    tab_id,
                    name,
                    pane_id,
                );
            }
            SpawnPurpose::NewTab { project_id } => {
                let tab_id = self.alloc_tab_id();
                let title = self
                    .workspace
                    .projects()
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "shell".to_owned());
                if self
                    .workspace
                    .add_tab(project_id, tab_id, title.clone(), pane_id)
                    .is_err()
                {
                    let new_project_id = self.alloc_project_id();
                    let _ = self.workspace.add_project(
                        new_project_id,
                        title.clone(),
                        self.default_cwd.clone(),
                        tab_id,
                        title,
                        pane_id,
                    );
                }
            }
            SpawnPurpose::Split { target_pane, axis } => {
                if self
                    .workspace
                    .split_pane(target_pane, axis, pane_id)
                    .is_err()
                {
                    let tab_id = self.alloc_tab_id();
                    if let Some(project_id) = self.workspace.active_project_id() {
                        let _ = self.workspace.add_tab(project_id, tab_id, "shell", pane_id);
                    } else {
                        let project_id = self.alloc_project_id();
                        let name = folder_display_name(&self.default_cwd);
                        let _ = self.workspace.add_project(
                            project_id,
                            name.clone(),
                            self.default_cwd.clone(),
                            tab_id,
                            name,
                            pane_id,
                        );
                    }
                }
            }
            SpawnPurpose::NewWorkspace { name, root_path } => {
                let project_id = self.alloc_project_id();
                let tab_id = self.alloc_tab_id();
                self.watch_path(&root_path);
                let _ = self.workspace.add_project(
                    project_id,
                    name.clone(),
                    root_path,
                    tab_id,
                    name,
                    pane_id,
                );
            }
            SpawnPurpose::Restart { replacing_pane } => {
                if self
                    .workspace
                    .split_pane(replacing_pane, SplitAxis::Horizontal, pane_id)
                    .is_ok()
                {
                    let _ = self.workspace.close_pane(replacing_pane);
                    self.panes.remove(&replacing_pane);
                    self.last_reported_sizes.remove(&replacing_pane);
                    self.daemon.close_pane(replacing_pane, false);
                } else if let Some(project_id) = self.workspace.active_project_id() {
                    let tab_id = self.alloc_tab_id();
                    let _ = self.workspace.add_tab(project_id, tab_id, "shell", pane_id);
                }
            }
        }

        self.evict_hidden_tab_images();
        self.daemon.attach_pane(pane_id, initial_size);
    }

    fn apply_pane_status_update(&mut self, update: PaneStatusUpdate) {
        let pane_id = update.pane_id;
        let new_cwd = update.cwd.clone();
        if let Some(entry) = self.panes.get_mut(&pane_id) {
            entry.status = update.status;
            if update.title.is_some() {
                entry.title = update.title;
            }
            if update.cwd.is_some() {
                entry.cwd = update.cwd;
            }
            if update.last_exit_code.is_some() {
                entry.last_exit_code = update.last_exit_code;
                entry
                    .viewport
                    .set_latest_command_exit_code(update.last_exit_code);
            }
        }
        if let Some(cwd) = new_cwd.as_deref() {
            self.watch_path(Path::new(cwd));
        }
        self.refresh_tab_metadata_for_pane(pane_id);
    }

    fn refresh_tab_metadata_for_pane(&mut self, pane_id: PaneId) {
        let sanitized_titles: HashMap<PaneId, String> = self
            .panes
            .iter()
            .filter_map(|(&id, entry)| {
                let raw = entry.title.as_deref()?.trim();
                if raw.is_empty() {
                    return None;
                }
                Some((id, self.sanitize(raw)))
            })
            .collect();

        let pane_states: HashMap<PaneId, CursorState> = self
            .panes
            .iter()
            .map(|(&id, entry)| (id, pane_status_to_cursor_state(entry.status)))
            .collect();

        let mut target_location: Option<(ProjectId, TabId)> = None;
        for project in self.workspace.projects() {
            for tab in &project.tabs {
                if tab.root.contains_pane(pane_id) {
                    target_location = Some((project.id, tab.id));
                    break;
                }
            }
        }

        let Some((project_id, tab_id)) = target_location else {
            return;
        };

        let prev_project = self.workspace.active_project_id();
        let prev_tab = self.workspace.active_tab().map(|t| t.id);
        let prev_target_project_tab = self
            .workspace
            .projects()
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| p.active_tab);

        if self.workspace.select_tab(project_id, tab_id).is_ok()
            && let Some(tab) = self.workspace.active_tab_mut()
        {
            let ids = tab.root.pane_ids();
            tab.cursor_state = aggregate_cursor_state(
                ids.iter()
                    .map(|id| pane_states.get(id).copied().unwrap_or(CursorState::Idle)),
            );
            if let Some(title) = sanitized_titles.get(&tab.active_pane) {
                tab.title = title.clone();
            }
        }

        if let Some(prev_target_tab) = prev_target_project_tab
            && prev_target_tab != tab_id
        {
            let _ = self.workspace.select_tab(project_id, prev_target_tab);
        }
        if let (Some(p_id), Some(t_id)) = (prev_project, prev_tab) {
            let _ = self.workspace.select_tab(p_id, t_id);
        }
    }

    fn active_cwd(&self) -> PathBuf {
        if let Some(pane_id) = self.workspace.active_pane()
            && let Some(cwd) = self.panes.get(&pane_id).and_then(|p| p.cwd.as_deref())
            && !cwd.is_empty()
        {
            return PathBuf::from(cwd);
        }
        if let Some(project) = self.workspace.active_project() {
            return project.root_path.clone();
        }
        self.default_cwd.clone()
    }

    fn default_terminal_size(&self) -> TerminalSize {
        if let Some(pane_id) = self.workspace.active_pane()
            && let Some(entry) = self.panes.get(&pane_id)
        {
            return TerminalSize {
                cols: entry.viewport.cols().max(20),
                rows: entry.viewport.rows().max(6),
                pixel_width: 0,
                pixel_height: 0,
            };
        }
        TerminalSize {
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    fn spawn_pane_request(&self, cwd: PathBuf, title: Option<String>, purpose: SpawnPurpose) {
        let size = self.default_terminal_size();
        let request = SpawnPaneRequest {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            shell: None,
            args: Vec::new(),
            env: Vec::new(),
            size,
        };
        self.daemon.spawn_pane(request, title, purpose);
    }

    fn action_new_tab(&mut self) {
        let cwd = self.active_cwd();
        if let Some(project_id) = self.workspace.active_project_id() {
            self.spawn_pane_request(cwd, None, SpawnPurpose::NewTab { project_id });
        } else {
            self.spawn_pane_request(cwd, None, SpawnPurpose::Initial);
        }
    }

    fn action_new_tab_in_project(&mut self, project_id: ProjectId) {
        let cwd = self
            .workspace
            .projects()
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| p.root_path.clone())
            .unwrap_or_else(|| self.default_cwd.clone());
        self.spawn_pane_request(cwd, None, SpawnPurpose::NewTab { project_id });
    }

    fn action_split(&mut self, axis: SplitAxis) {
        let Some(target_pane) = self.workspace.active_pane() else {
            self.action_new_tab();
            return;
        };
        let cwd = self.active_cwd();
        self.spawn_pane_request(cwd, None, SpawnPurpose::Split { target_pane, axis });
    }

    fn action_close_active_pane(&mut self) {
        let Some(pane_id) = self.workspace.active_pane() else {
            return;
        };
        self.close_pane_local_and_remote(pane_id);
    }

    fn action_close_tab(&mut self, tab_id: TabId) {
        if self.hovered_tab == Some(tab_id) {
            self.hovered_tab = None;
        }
        let pane_ids: Vec<PaneId> = self
            .workspace
            .projects()
            .iter()
            .flat_map(|p| p.tabs.iter())
            .find(|t| t.id == tab_id)
            .map(|t| t.root.pane_ids())
            .unwrap_or_default();
        for pane_id in pane_ids {
            let _ = self.workspace.close_pane(pane_id);
            self.panes.remove(&pane_id);
            self.last_reported_sizes.remove(&pane_id);
            self.daemon.close_pane(pane_id, false);
        }
        self.evict_hidden_tab_images();
        self.resync_visible_kitty_images();
        if self.find_bar.open {
            self.recompute_active_find_matches();
        }
    }

    fn close_pane_local_and_remote(&mut self, pane_id: PaneId) {
        let _ = self.workspace.close_pane(pane_id);
        self.panes.remove(&pane_id);
        self.last_reported_sizes.remove(&pane_id);
        self.daemon.close_pane(pane_id, false);
        self.evict_hidden_tab_images();
        self.resync_visible_kitty_images();
        if self.find_bar.open {
            self.recompute_active_find_matches();
        }
    }

    fn action_new_workspace(&mut self) {
        let cwd = self.active_cwd();
        let idx = self.workspace.projects().len().saturating_add(1);
        let base_name = folder_display_name(&cwd);
        let name = if self
            .workspace
            .projects()
            .iter()
            .any(|p| p.name == base_name)
        {
            format!("{base_name} #{idx}")
        } else {
            base_name
        };
        self.spawn_pane_request(
            cwd.clone(),
            Some(name.clone()),
            SpawnPurpose::NewWorkspace {
                name,
                root_path: cwd,
            },
        );
    }

    fn action_restart_shell(&mut self) {
        let Some(active_pane) = self.workspace.active_pane() else {
            self.action_new_tab();
            return;
        };
        let cwd = self.active_cwd();
        self.spawn_pane_request(
            cwd,
            None,
            SpawnPurpose::Restart {
                replacing_pane: active_pane,
            },
        );
    }

    fn action_focus_direction(&mut self, direction: SplitDirection) {
        let _ = self.workspace.focus_direction(direction);
        if self.find_bar.open {
            self.recompute_active_find_matches();
        }
    }

    fn action_select_tab_index(&mut self, one_based_index: usize) {
        let Some(project) = self.workspace.active_project() else {
            return;
        };
        let Some(idx) = one_based_index.checked_sub(1) else {
            return;
        };
        let Some(tab) = project.tabs.get(idx) else {
            return;
        };
        let project_id = project.id;
        let tab_id = tab.id;
        let _ = self.workspace.select_tab(project_id, tab_id);
        self.evict_hidden_tab_images();
        self.resync_visible_kitty_images();
        if self.find_bar.open {
            self.recompute_active_find_matches();
        }
    }

    fn evict_hidden_tab_images(&mut self) {
        let visible: HashSet<PaneId> = self
            .workspace
            .active_tab()
            .map(|tab| tab.root.pane_ids().into_iter().collect())
            .unwrap_or_default();
        for (&pane_id, entry) in &mut self.panes {
            if !visible.contains(&pane_id) && entry.viewport.cached_kitty_bytes() > 0 {
                entry.viewport.evict_all_images();
            }
        }
    }

    fn resync_visible_kitty_images(&self) {
        let Some(tab) = self.workspace.active_tab() else {
            return;
        };
        for pane_id in tab.root.pane_ids() {
            if let Some(entry) = self.panes.get(&pane_id)
                && entry.viewport.needs_kitty_resync()
            {
                let size = TerminalSize {
                    cols: entry.viewport.cols(),
                    rows: entry.viewport.rows(),
                    pixel_width: 0,
                    pixel_height: 0,
                };
                self.daemon.attach_pane(pane_id, size);
            }
        }
    }

    fn recompute_active_find_matches(&mut self) {
        let rows = active_pane_rows_from(&self.workspace, &self.panes);
        self.find_bar.recompute_matches(rows);
    }

    fn execute_palette_command(&mut self, cmd: PaletteCommand, cx: &mut Context<Self>) {
        self.palette.close();
        match cmd {
            PaletteCommand::NewTab => self.action_new_tab(),
            PaletteCommand::SplitRight => self.action_split(SplitAxis::Horizontal),
            PaletteCommand::SplitDown => self.action_split(SplitAxis::Vertical),
            PaletteCommand::ClosePane => self.action_close_active_pane(),
            PaletteCommand::FocusLeft => self.action_focus_direction(SplitDirection::Left),
            PaletteCommand::FocusRight => self.action_focus_direction(SplitDirection::Right),
            PaletteCommand::FocusUp => self.action_focus_direction(SplitDirection::Up),
            PaletteCommand::FocusDown => self.action_focus_direction(SplitDirection::Down),
            PaletteCommand::ToggleSidebar => {
                self.sidebar_open = !self.sidebar_open;
            }
            PaletteCommand::FindInTerminal => {
                let rows = active_pane_rows_from(&self.workspace, &self.panes);
                self.find_bar.open_with_rows(rows);
            }
            PaletteCommand::NewWorkspace => self.action_new_workspace(),
            PaletteCommand::RestartShell => self.action_restart_shell(),
        }
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let mods = &ks.modifiers;
        let key = ks.key.as_str();

        // 1. Command Palette modal captures keyboard navigation and query editing.
        if self.palette.open {
            if is_chrome_primary_modifier(mods) && key.eq_ignore_ascii_case("k") {
                self.palette.close();
                cx.notify();
                return;
            }
            match key {
                "escape" => {
                    self.palette.close();
                    cx.notify();
                    return;
                }
                "up" => {
                    self.palette.move_up();
                    cx.notify();
                    return;
                }
                "down" => {
                    self.palette.move_down();
                    cx.notify();
                    return;
                }
                "enter" => {
                    if let Some(cmd) = self.palette.selected_command() {
                        self.execute_palette_command(cmd, cx);
                    } else {
                        self.palette.close();
                        cx.notify();
                    }
                    return;
                }
                "backspace" => {
                    self.palette.pop_char();
                    cx.notify();
                    return;
                }
                _ => {
                    if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                        && !text.chars().all(is_disallowed_ui_char)
                    {
                        self.palette.push_str(text);
                        cx.notify();
                    }
                    return;
                }
            }
        }

        // 2. Global desktop workspace shortcuts (`Cmd` on macOS, `Ctrl+Shift` on Linux/Windows so
        // raw `Ctrl+W/D/B/F/K/T` always pass untouched to shell/tmux/vim).
        if is_chrome_focus_modifier(mods) {
            let dir = match key {
                "left" => Some(SplitDirection::Left),
                "right" => Some(SplitDirection::Right),
                "up" => Some(SplitDirection::Up),
                "down" => Some(SplitDirection::Down),
                _ => None,
            };
            if let Some(direction) = dir {
                self.action_focus_direction(direction);
                cx.notify();
                return;
            }
        }

        if is_chrome_split_down_modifier(mods) && key.eq_ignore_ascii_case("d") {
            self.action_split(SplitAxis::Vertical);
            cx.notify();
            return;
        }

        if is_chrome_shift_action_modifier(mods) {
            match key.to_ascii_lowercase().as_str() {
                "n" => {
                    self.action_new_workspace();
                    cx.notify();
                    return;
                }
                "r" => {
                    self.action_restart_shell();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        if is_chrome_primary_modifier(mods) {
            if let Some(tab_index) = parse_tab_shortcut_index(key) {
                self.action_select_tab_index(tab_index);
                cx.notify();
                return;
            }
            match key.to_ascii_lowercase().as_str() {
                "k" => {
                    self.palette.toggle();
                    cx.notify();
                    return;
                }
                "f" => {
                    let rows = active_pane_rows_from(&self.workspace, &self.panes);
                    self.find_bar.toggle(rows);
                    cx.notify();
                    return;
                }
                "b" => {
                    self.sidebar_open = !self.sidebar_open;
                    cx.notify();
                    return;
                }
                "t" => {
                    self.action_new_tab();
                    cx.notify();
                    return;
                }
                "w" => {
                    self.action_close_active_pane();
                    cx.notify();
                    return;
                }
                "d" => {
                    self.action_split(SplitAxis::Horizontal);
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        // 3. Floating terminal find bar keyboard editing when open.
        if self.find_bar.open {
            match key {
                "escape" => {
                    self.find_bar.close();
                    cx.notify();
                    return;
                }
                "enter" => {
                    if mods.shift {
                        self.find_bar.prev_match();
                    } else {
                        self.find_bar.next_match();
                    }
                    cx.notify();
                    return;
                }
                "backspace" => {
                    let rows = active_pane_rows_from(&self.workspace, &self.panes);
                    self.find_bar.pop_char(rows);
                    cx.notify();
                    return;
                }
                _ => {
                    if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                        && !text.chars().all(is_disallowed_ui_char)
                    {
                        let rows = active_pane_rows_from(&self.workspace, &self.panes);
                        self.find_bar.push_str(text, rows);
                        cx.notify();
                        return;
                    }
                }
            }
        }

        // 4. 0-RTT local VT/Kitty key encoding forwarded directly to the active PTY pane.
        let Some(active_pane_id) = self.workspace.active_pane() else {
            return;
        };
        if ks.is_modifier_key() {
            return;
        }
        let encoded = match self.panes.get_mut(&active_pane_id) {
            Some(entry) => encode_gpui_key_event(&mut entry.viewport, event),
            None => Vec::new(),
        };
        if !encoded.is_empty() {
            self.daemon.send_input_async(active_pane_id, encoded);
        }
    }

    fn handle_pane_scroll(&mut self, pane_id: PaneId, event: &ScrollEvent) {
        let Some(entry) = self.panes.get(&pane_id) else {
            return;
        };
        if !entry.viewport.alt_screen() {
            return;
        }
        let lines_y = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / TERMINAL_CELL_HEIGHT_PX,
        };
        let steps = lines_y.abs().round().clamp(0.0, 5.0) as usize;
        if steps == 0 {
            return;
        }
        let seq: &[u8] = if lines_y > 0.0 { b"\x1b[A" } else { b"\x1b[B" };
        let mut bytes = Vec::with_capacity(steps.saturating_mul(seq.len()));
        for _ in 0..steps {
            bytes.extend_from_slice(seq);
        }
        self.daemon.send_input_async(pane_id, bytes);
    }

    fn sync_visible_pane_sizes(&mut self, window: &Window, theme: &TermothTheme) {
        let viewport = window.viewport_size();
        let sidebar_w = if self.sidebar_open {
            f32::from(theme.geometry.sidebar_width)
        } else {
            0.0
        };
        let canvas_w = (f32::from(viewport.width) - sidebar_w).max(0.0);
        let canvas_h = (f32::from(viewport.height)
            - f32::from(theme.geometry.titlebar_height)
            - f32::from(theme.geometry.footer_height))
        .max(0.0);

        if canvas_w < 64.0 || canvas_h < 48.0 {
            return;
        }

        let rect = LayoutRect::new(0.0, 0.0, canvas_w, canvas_h);
        let Ok(pane_rects) = self.workspace.compute_pane_rects(rect) else {
            return;
        };

        for pane_rect in pane_rects {
            let inner_w = (pane_rect.rect.width - (TERMINAL_PADDING_X_PX * 2.0)).max(20.0);
            let inner_h = (pane_rect.rect.height - (TERMINAL_PADDING_Y_PX * 2.0)).max(20.0);
            let cols = ((inner_w / TERMINAL_CELL_WIDTH_PX).floor() as u16).clamp(16, 400);
            let rows = ((inner_h / TERMINAL_CELL_HEIGHT_PX).floor() as u16).clamp(4, 200);

            if self.last_reported_sizes.get(&pane_rect.pane_id) != Some(&(cols, rows)) {
                self.last_reported_sizes
                    .insert(pane_rect.pane_id, (cols, rows));
                self.daemon.resize_pane(
                    pane_rect.pane_id,
                    TerminalSize {
                        cols,
                        rows,
                        pixel_width: inner_w.clamp(0.0, f32::from(u16::MAX)) as u16,
                        pixel_height: inner_h.clamp(0.0, f32::from(u16::MAX)) as u16,
                    },
                );
            }
        }
    }

    fn build_titlebar_items(&self) -> Vec<TitlebarTabItem> {
        let Some(project) = self.workspace.active_project() else {
            return Vec::new();
        };
        project
            .tabs
            .iter()
            .map(|tab| TitlebarTabItem {
                id: tab.id,
                title: SharedString::from(self.sanitize(&tab.title)),
                active: tab.id == project.active_tab,
                hovered: self.hovered_tab == Some(tab.id),
                cursor_state: tab.cursor_state,
            })
            .collect()
    }

    fn build_sidebar_items(&self) -> Vec<SidebarProjectItem> {
        let active_project_id = self.workspace.active_project_id();
        self.workspace
            .projects()
            .iter()
            .map(|project| {
                let is_active_project = active_project_id == Some(project.id);
                let git = self.git_snapshot_for_path(&project.root_path);
                let tabs = project
                    .tabs
                    .iter()
                    .map(|tab| {
                        let panes = tab
                            .root
                            .pane_ids()
                            .into_iter()
                            .map(|pane_id| {
                                let entry = self.panes.get(&pane_id);
                                let status = entry.map_or(PaneStatus::Idle, |e| e.status);
                                let label = entry
                                    .and_then(|e| e.title.as_deref())
                                    .filter(|s| !s.trim().is_empty())
                                    .map(|s| self.sanitize(s))
                                    .unwrap_or_else(|| pane_id.to_string());
                                SidebarPaneItem {
                                    id: pane_id,
                                    label: SharedString::from(label),
                                    active: is_active_project
                                        && tab.id == project.active_tab
                                        && tab.active_pane == pane_id,
                                    cursor_state: pane_status_to_cursor_state(status),
                                }
                            })
                            .collect();

                        SidebarTabItem {
                            id: tab.id,
                            title: SharedString::from(self.sanitize(&tab.title)),
                            active: tab.id == project.active_tab,
                            cursor_state: tab.cursor_state,
                            panes,
                        }
                    })
                    .collect();

                SidebarProjectItem {
                    id: project.id,
                    name: SharedString::from(self.sanitize(&project.name)),
                    active: is_active_project,
                    git,
                    tabs,
                }
            })
            .collect()
    }

    fn build_footer_model(&self) -> FooterModel {
        let cwd = self.active_cwd();
        let cwd_display = SharedString::from(self.sanitize(&cwd.to_string_lossy()));
        let git = self.git_snapshot_for_path(&cwd);

        let (cols, rows, pane_status) = match self
            .workspace
            .active_pane()
            .and_then(|pane_id| self.panes.get(&pane_id))
        {
            Some(entry) => (
                entry.viewport.cols(),
                entry.viewport.rows(),
                Some(entry.status),
            ),
            None => (DEFAULT_COLS, DEFAULT_ROWS, None),
        };

        FooterModel {
            daemon_state: self.daemon_state.clone(),
            cwd_display,
            git,
            cols,
            rows,
            pane_status,
        }
    }

    fn render_empty_or_status_canvas(
        &self,
        theme: &TermothTheme,
        view: WeakEntity<Self>,
    ) -> AnyElement {
        let (label_font, label_size, label_lh) = ui_label_font(theme);
        let (body_font, body_size, body_lh) = ui_body_font(theme);

        let content = match self.daemon_state {
            DaemonConnectionState::Connecting | DaemonConnectionState::Reconnecting => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(theme.geometry.spacing_sm)
                .child(
                    div()
                        .font(label_font)
                        .text_size(label_size)
                        .line_height(label_lh)
                        .text_color(theme.colors.texto)
                        .child("Connecting to Termoth daemon…"),
                ),
            DaemonConnectionState::Disconnected => {
                let reconnect_view = view.clone();
                let hover_bg = theme.colors.linha.alpha(0.45);
                let mut card = div()
                    .w(px(360.0))
                    .p(theme.geometry.spacing_lg)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme.geometry.spacing_sm)
                    .bg(theme.colors.grafite)
                    .border_1()
                    .border_color(theme.colors.linha)
                    .rounded(theme.geometry.radius_overlay)
                    .shadow(theme.overlay_shadows())
                    .child(
                        div()
                            .font(label_font.clone())
                            .text_size(label_size)
                            .line_height(label_lh)
                            .text_color(theme.colors.papel)
                            .child("Daemon disconnected"),
                    );

                if let Some(err) = self.daemon_error.as_deref() {
                    card = card.child(
                        div()
                            .font(body_font)
                            .text_size(body_size)
                            .line_height(body_lh)
                            .text_color(theme.colors.apagado)
                            .text_center()
                            .child(SharedString::from(err.to_owned())),
                    );
                }

                card.child(
                    div()
                        .id("canvas-reconnect-btn")
                        .mt(theme.geometry.spacing_xs)
                        .px(theme.geometry.spacing_md)
                        .py(px(6.0))
                        .rounded(theme.geometry.radius_control)
                        .bg(theme.colors.noite)
                        .border_1()
                        .border_color(theme.colors.linha)
                        .font(label_font)
                        .text_size(label_size)
                        .text_color(theme.colors.papel)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(move |_, _, cx| {
                            let _ = reconnect_view.update(cx, |this, cx| {
                                this.request_reconnect();
                                cx.notify();
                            });
                        })
                        .child("Reconnect"),
                )
            }
            DaemonConnectionState::Connected => {
                let new_tab_view = view;
                let hover_bg = theme.colors.linha.alpha(0.45);
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme.geometry.spacing_sm)
                    .child(
                        div()
                            .font(body_font)
                            .text_size(body_size)
                            .line_height(body_lh)
                            .text_color(theme.colors.apagado)
                            .child("No open terminal panes"),
                    )
                    .child(
                        div()
                            .id("canvas-new-tab-btn")
                            .px(theme.geometry.spacing_md)
                            .py(px(6.0))
                            .rounded(theme.geometry.radius_control)
                            .bg(theme.colors.grafite)
                            .border_1()
                            .border_color(theme.colors.linha)
                            .shadow(theme.chrome_shadows())
                            .font(label_font)
                            .text_size(label_size)
                            .text_color(theme.colors.papel)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(move |_, _, cx| {
                                let _ = new_tab_view.update(cx, |this, cx| {
                                    this.action_new_tab();
                                    cx.notify();
                                });
                            })
                            .child(SharedString::from(format!(
                                "New Tab ({})",
                                format_primary_shortcut("T")
                            ))),
                    )
            }
        };

        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.colors.noite)
            .child(content)
            .into_any_element()
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<TermothTheme>().clone();
        self.sync_visible_pane_sizes(window, &theme);

        let view = cx.entity().downgrade();

        // Titlebar wiring.
        let titlebar_tabs = self.build_titlebar_items();
        let titlebar_actions = TitlebarActions {
            on_select_tab: {
                let view = view.clone();
                Arc::new(move |tab_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if let Some(project_id) = this.workspace.active_project_id() {
                            let _ = this.workspace.select_tab(project_id, tab_id);
                            this.evict_hidden_tab_images();
                            this.resync_visible_kitty_images();
                            if this.find_bar.open {
                                this.recompute_active_find_matches();
                            }
                            cx.notify();
                        }
                    });
                })
            },
            on_close_tab: {
                let view = view.clone();
                Arc::new(move |tab_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.action_close_tab(tab_id);
                        cx.notify();
                    });
                })
            },
            on_hover_tab: {
                let view = view.clone();
                Arc::new(move |tab_id, is_hovered, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if is_hovered {
                            if this.hovered_tab != Some(tab_id) {
                                this.hovered_tab = Some(tab_id);
                                cx.notify();
                            }
                        } else if this.hovered_tab == Some(tab_id) {
                            this.hovered_tab = None;
                            cx.notify();
                        }
                    });
                })
            },
            on_new_tab: {
                let view = view.clone();
                Arc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.action_new_tab();
                        cx.notify();
                    });
                })
            },
            on_toggle_sidebar: {
                let view = view.clone();
                Arc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.sidebar_open = !this.sidebar_open;
                        cx.notify();
                    });
                })
            },
            on_split_right: {
                let view = view.clone();
                Arc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.action_split(SplitAxis::Horizontal);
                        cx.notify();
                    });
                })
            },
            on_split_down: {
                let view = view.clone();
                Arc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.action_split(SplitAxis::Vertical);
                        cx.notify();
                    });
                })
            },
            on_toggle_palette: {
                let view = view.clone();
                Arc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.palette.toggle();
                        cx.notify();
                    });
                })
            },
        };
        let titlebar =
            render_titlebar(&theme, &titlebar_tabs, self.sidebar_open, &titlebar_actions);

        // Sidebar wiring.
        let sidebar_element = if self.sidebar_open {
            let sidebar_projects = self.build_sidebar_items();
            let sidebar_actions = SidebarActions {
                on_select_project: {
                    let view = view.clone();
                    Arc::new(move |project_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let _ = this.workspace.select_project(project_id);
                            this.evict_hidden_tab_images();
                            this.resync_visible_kitty_images();
                            if this.find_bar.open {
                                this.recompute_active_find_matches();
                            }
                            cx.notify();
                        });
                    })
                },
                on_select_tab: {
                    let view = view.clone();
                    Arc::new(move |project_id, tab_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let _ = this.workspace.select_tab(project_id, tab_id);
                            this.evict_hidden_tab_images();
                            this.resync_visible_kitty_images();
                            if this.find_bar.open {
                                this.recompute_active_find_matches();
                            }
                            cx.notify();
                        });
                    })
                },
                on_select_pane: {
                    let view = view.clone();
                    Arc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let _ = this.workspace.select_pane(pane_id);
                            window.focus(&this.focus_handle, cx);
                            this.evict_hidden_tab_images();
                            this.resync_visible_kitty_images();
                            if this.find_bar.open {
                                this.recompute_active_find_matches();
                            }
                            cx.notify();
                        });
                    })
                },
                on_close_tab: {
                    let view = view.clone();
                    Arc::new(move |tab_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.action_close_tab(tab_id);
                            cx.notify();
                        });
                    })
                },
                on_new_tab_in_project: {
                    let view = view.clone();
                    Arc::new(move |project_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.action_new_tab_in_project(project_id);
                            cx.notify();
                        });
                    })
                },
                on_new_workspace: {
                    let view = view.clone();
                    Arc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.action_new_workspace();
                            cx.notify();
                        });
                    })
                },
            };
            Some(render_sidebar(&theme, &sidebar_projects, &sidebar_actions))
        } else {
            None
        };

        // Footer wiring.
        let footer_model = self.build_footer_model();
        let footer_actions = FooterActions {
            on_reconnect: {
                let view = view.clone();
                Arc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.request_reconnect();
                        cx.notify();
                    });
                })
            },
            on_toggle_palette: {
                let view = view.clone();
                Arc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.palette.toggle();
                        cx.notify();
                    });
                })
            },
        };
        let footer = render_footer(&theme, &footer_model, &footer_actions);

        // Active split-tree canvas (plug-in ready for `TerminalCanvas` on 1 line).
        let canvas_element = if let Some(active_tab) = self.workspace.active_tab() {
            let active_tab_id = active_tab.id;
            let split_root = active_tab.root.clone();
            let active_pane = active_tab.active_pane;
            let split_pane_count = split_root.pane_count();
            let on_resize: SplitResizeCallback = {
                let view = view.clone();
                Arc::new(move |path, ratio, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this
                            .workspace
                            .active_tab()
                            .is_some_and(|tab| tab.id == active_tab_id)
                            && this.workspace.set_split_ratio(&path, ratio).is_ok()
                        {
                            cx.notify();
                        }
                    });
                })
            };

            let panes = &self.panes;
            let find_bar = &self.find_bar;
            let pane_view = view.clone();
            let pane_theme = theme.clone();
            let render_pane = |pane_id: PaneId,
                               is_focused: bool,
                               _window: &mut Window,
                               _cx: &mut App|
             -> AnyElement {
                render_viewport_pane(
                    pane_id,
                    is_focused,
                    split_pane_count > 1,
                    panes.get(&pane_id),
                    if is_focused { Some(find_bar) } else { None },
                    &pane_theme,
                    pane_view.clone(),
                )
            };

            render_split_node(
                &split_root,
                active_tab_id,
                active_pane,
                &theme,
                &on_resize,
                &render_pane,
                window,
                cx,
            )
        } else {
            self.render_empty_or_status_canvas(&theme, view.clone())
        };

        let mut workspace_area = div()
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .bg(theme.colors.noite)
            .child(canvas_element);

        // Opaque floating top-right `Cmd/Ctrl+F` terminal search bar.
        if self.find_bar.open {
            let find_actions = FindBarActions {
                on_toggle_case: {
                    let view = view.clone();
                    Arc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let rows = active_pane_rows_from(&this.workspace, &this.panes);
                            this.find_bar.toggle_case_sensitive(rows);
                            cx.notify();
                        });
                    })
                },
                on_prev: {
                    let view = view.clone();
                    Arc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.find_bar.prev_match();
                            cx.notify();
                        });
                    })
                },
                on_next: {
                    let view = view.clone();
                    Arc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.find_bar.next_match();
                            cx.notify();
                        });
                    })
                },
                on_close: {
                    let view = view.clone();
                    Arc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.find_bar.close();
                            cx.notify();
                        });
                    })
                },
            };
            workspace_area =
                workspace_area.child(render_find_bar(&theme, &self.find_bar, &find_actions));
        }

        let mut middle_row = div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_row()
            .overflow_hidden();

        if let Some(sidebar) = sidebar_element {
            middle_row = middle_row.child(sidebar);
        }
        middle_row = middle_row.child(workspace_area);

        let mut root = div()
            .id("termoth-workspace-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.noite)
            .text_color(theme.colors.texto)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(titlebar)
            .child(middle_row)
            .child(footer);

        // Opaque `Cmd/Ctrl+K` Command Palette overlay (zero backdrop blur).
        if self.palette.open {
            let palette_actions = PaletteActions {
                on_execute: {
                    let view = view.clone();
                    Arc::new(move |cmd, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.execute_palette_command(cmd, cx);
                        });
                    })
                },
                on_dismiss: {
                    let view = view.clone();
                    Arc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.palette.close();
                            cx.notify();
                        });
                    })
                },
            };
            root = root.child(render_palette(&theme, &self.palette, &palette_actions));
        }

        root
    }
}

/// Renders a live [`TerminalViewport`] inside `split_view` with canonical `JetBrains Mono`
/// typography, flat `2px` OSC 133 command-block left rails (zero boxed cards), active pane focus,
/// and `on_scroll` (`ScrollEvent`) integration.
///
/// Designed as a clean 1-line plug-in boundary for `termoth_ui::TerminalCanvas`.
fn render_viewport_pane(
    pane_id: PaneId,
    is_focused: bool,
    show_focus_accent: bool,
    entry: Option<&PaneEntry>,
    find_state: Option<&FindState>,
    theme: &TermothTheme,
    view: WeakEntity<WorkspaceView>,
) -> AnyElement {
    let click_view = view.clone();
    let scroll_view = view;
    let term_style = theme.source.typography.terminal_default;
    let (term_size, term_lh) = TermothTheme::type_style_metrics(term_style);
    let regular_mono = mono_font(FontWeight::NORMAL);
    let bold_mono = mono_font(FontWeight::BOLD);

    let mut pane_box = div()
        .id(SharedString::from(format!("terminal-pane-{}", pane_id.0)))
        .size_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .bg(theme.colors.noite)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            let _ = click_view.update(cx, |this, cx| {
                let _ = this.workspace.select_pane(pane_id);
                window.focus(&this.focus_handle, cx);
                if this.find_bar.open {
                    this.recompute_active_find_matches();
                }
                cx.notify();
            });
        })
        .on_scroll(move |event: &ScrollEvent, _, cx| {
            let _ = scroll_view.update(cx, |this, _| {
                this.handle_pane_scroll(pane_id, event);
            });
        });

    if show_focus_accent {
        pane_box = pane_box.border_t_1().border_color(if is_focused {
            theme.colors.asa
        } else {
            gpui::transparent_black()
        });
    }

    let Some(entry) = entry else {
        return pane_box
            .items_center()
            .justify_center()
            .font(regular_mono)
            .text_size(term_size)
            .text_color(theme.colors.apagado)
            .child("Starting shell…")
            .into_any_element();
    };

    let viewport = &entry.viewport;
    let cursor = viewport.cursor();
    let cursor_color = theme.cursor_color(pane_status_to_cursor_state(entry.status));
    let blocks = viewport.command_blocks();

    let mut rows_col = div()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .px(px(TERMINAL_PADDING_X_PX))
        .py(px(TERMINAL_PADDING_Y_PX))
        .font(regular_mono.clone())
        .text_size(term_size)
        .line_height(term_lh);

    for (row_idx, row) in viewport.grid_rows().iter().enumerate() {
        let row_u16 = u16::try_from(row_idx).unwrap_or(u16::MAX);
        let rail_color = block_rail_color(blocks, row_u16, theme);
        let is_active_find_row = find_state.is_some_and(|f| f.row_is_active_match(row_idx));
        let is_find_row =
            !is_active_find_row && find_state.is_some_and(|f| f.row_has_match(row_idx));

        let mut row_el = div()
            .w_full()
            .h(term_lh)
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .pl(px(6.0))
            .border_l_2()
            .border_color(rail_color.unwrap_or_else(gpui::transparent_black));

        if is_active_find_row {
            row_el = row_el.bg(theme.colors.cursor.alpha(0.22));
        } else if is_find_row {
            row_el = row_el.bg(theme.colors.dobra.alpha(0.22));
        }

        if row.runs.is_empty() {
            row_el = row_el.child(" ");
        } else {
            for run in &row.runs {
                if run.text.is_empty() {
                    continue;
                }
                let mut fg = run.style.fg.map(rgb_to_hsla).unwrap_or(theme.colors.texto);
                let mut bg = run.style.bg.map(rgb_to_hsla);
                if run.style.inverse {
                    let prev_fg = fg;
                    fg = bg.unwrap_or(theme.colors.noite);
                    bg = Some(prev_fg);
                }
                if run.style.faint {
                    fg = fg.alpha(0.65);
                }
                if run.style.invisible {
                    fg = gpui::transparent_black();
                }

                let mut span_font = if run.style.bold {
                    bold_mono.clone()
                } else {
                    regular_mono.clone()
                };
                if run.style.italic {
                    span_font.style = FontStyle::Italic;
                }

                let mut span = div()
                    .flex_shrink_0()
                    .font(span_font)
                    .text_color(fg)
                    .child(SharedString::from(run.text.clone()));

                if let Some(bg_color) = bg {
                    span = span.bg(bg_color);
                }
                if run.selected {
                    span = span.bg(theme.colors.dobra.alpha(0.45));
                }
                if run.style.underline != UnderlineStyle::None {
                    span = span.underline();
                }
                if run.style.strikethrough {
                    span = span.line_through();
                }

                row_el = row_el.child(span);
            }
        }

        // Subtle terminal cursor indicator on the active cursor row.
        if is_focused && cursor.visible && cursor.row == row_u16 {
            let cursor_x = px(8.0 + (f32::from(cursor.col) * TERMINAL_CELL_WIDTH_PX));
            row_el = row_el.relative().child(
                div()
                    .absolute()
                    .left(cursor_x)
                    .top(px(2.0))
                    .w(px(2.0))
                    .h(px(16.0))
                    .bg(cursor_color),
            );
        }

        rows_col = rows_col.child(row_el);
    }

    pane_box.child(rows_col).into_any_element()
}

fn block_rail_color(
    blocks: &[CommandBlockMarker],
    row_index: u16,
    theme: &TermothTheme,
) -> Option<gpui::Hsla> {
    let block = blocks
        .iter()
        .find(|b| row_index >= b.start_row && row_index <= b.end_row)?;
    match block.exit_code {
        Some(code) if code != 0 => Some(theme.colors.erro),
        Some(0) => Some(theme.colors.linha),
        _ => Some(theme.colors.asa),
    }
}

fn active_pane_rows_from<'a>(
    workspace: &WorkspaceTree,
    panes: &'a HashMap<PaneId, PaneEntry>,
) -> &'a [ViewportRow] {
    workspace
        .active_pane()
        .and_then(|id| panes.get(&id))
        .map_or(&[], |entry| entry.viewport.grid_rows())
}

fn is_chrome_primary_modifier(mods: &gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.platform && !mods.control && !mods.alt && !mods.shift
    } else {
        mods.control && mods.shift && !mods.platform && !mods.alt
    }
}

fn is_chrome_split_down_modifier(mods: &gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.platform && mods.shift && !mods.control && !mods.alt
    } else {
        mods.control && mods.shift && mods.alt && !mods.platform
    }
}

fn is_chrome_shift_action_modifier(mods: &gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.platform && mods.shift && !mods.control && !mods.alt
    } else {
        mods.control && mods.shift && !mods.platform && !mods.alt
    }
}

fn is_chrome_focus_modifier(mods: &gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.platform && mods.alt && !mods.control && !mods.shift
    } else {
        mods.control && mods.alt && !mods.platform && !mods.shift
    }
}

fn parse_tab_shortcut_index(key: &str) -> Option<usize> {
    match key {
        "1" => Some(1),
        "2" => Some(2),
        "3" => Some(3),
        "4" => Some(4),
        "5" => Some(5),
        "6" => Some(6),
        "7" => Some(7),
        "8" => Some(8),
        "9" => Some(9),
        #[cfg(not(target_os = "macos"))]
        "!" => Some(1),
        #[cfg(not(target_os = "macos"))]
        "@" => Some(2),
        #[cfg(not(target_os = "macos"))]
        "#" => Some(3),
        #[cfg(not(target_os = "macos"))]
        "$" => Some(4),
        #[cfg(not(target_os = "macos"))]
        "%" => Some(5),
        #[cfg(not(target_os = "macos"))]
        "^" => Some(6),
        #[cfg(not(target_os = "macos"))]
        "&" => Some(7),
        #[cfg(not(target_os = "macos"))]
        "*" => Some(8),
        #[cfg(not(target_os = "macos"))]
        "(" => Some(9),
        _ => None,
    }
}

fn folder_display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "workspace".to_owned())
}

fn encode_gpui_key_event(viewport: &mut TerminalViewport, event: &KeyDownEvent) -> Vec<u8> {
    let ks = &event.keystroke;
    let mut mods = KeyMods::NONE;
    if ks.modifiers.shift {
        mods = mods.union(KeyMods::SHIFT);
    }
    if ks.modifiers.control {
        mods = mods.union(KeyMods::CTRL);
    }
    if ks.modifiers.alt {
        mods = mods.union(KeyMods::ALT);
    }
    if ks.modifiers.platform {
        mods = mods.union(KeyMods::SUPER);
    }

    let key_code = gpui_key_to_vt_code(ks.key.as_str());
    let utf8 = ks
        .key_char
        .as_deref()
        .filter(|s| !s.is_empty() && !ks.modifiers.control && !ks.modifiers.platform);
    let unshifted_codepoint = ks
        .key
        .chars()
        .next()
        .filter(|_| ks.key.chars().count() == 1);

    let input = KeyEventInput {
        action: if event.is_held {
            KeyAction::Repeat
        } else {
            KeyAction::Press
        },
        key: key_code,
        mods,
        consumed_mods: KeyMods::NONE,
        composing: false,
        utf8,
        unshifted_codepoint,
    };

    if let Ok(bytes) = viewport.encode_key(&input)
        && !bytes.is_empty()
    {
        return bytes;
    }

    // Fallback for keys not directly mapped in `KeyCode` (punctuation, non-ASCII UTF-8, Ctrl+letter).
    if ks.modifiers.control
        && !ks.modifiers.platform
        && ks.key.len() == 1
        && let Some(&first_byte) = ks.key.as_bytes().first()
    {
        let lower = first_byte.to_ascii_lowercase();
        if lower.is_ascii_lowercase() {
            return vec![lower - b'a' + 1];
        }
    }
    if let Some(text) = utf8 {
        return text.as_bytes().to_vec();
    }
    Vec::new()
}

fn gpui_key_to_vt_code(key: &str) -> KeyCode {
    match key {
        "a" | "A" => KeyCode::A,
        "b" | "B" => KeyCode::B,
        "c" | "C" => KeyCode::C,
        "d" | "D" => KeyCode::D,
        "e" | "E" => KeyCode::E,
        "f" | "F" => KeyCode::F,
        "g" | "G" => KeyCode::G,
        "h" | "H" => KeyCode::H,
        "i" | "I" => KeyCode::I,
        "j" | "J" => KeyCode::J,
        "k" | "K" => KeyCode::K,
        "l" | "L" => KeyCode::L,
        "m" | "M" => KeyCode::M,
        "n" | "N" => KeyCode::N,
        "o" | "O" => KeyCode::O,
        "p" | "P" => KeyCode::P,
        "q" | "Q" => KeyCode::Q,
        "r" | "R" => KeyCode::R,
        "s" | "S" => KeyCode::S,
        "t" | "T" => KeyCode::T,
        "u" | "U" => KeyCode::U,
        "v" | "V" => KeyCode::V,
        "w" | "W" => KeyCode::W,
        "x" | "X" => KeyCode::X,
        "y" | "Y" => KeyCode::Y,
        "z" | "Z" => KeyCode::Z,
        "enter" => KeyCode::ENTER,
        "escape" => KeyCode::ESCAPE,
        "backspace" => KeyCode::BACKSPACE,
        "tab" => KeyCode::TAB,
        "space" => KeyCode::SPACE,
        "up" => KeyCode::ARROW_UP,
        "down" => KeyCode::ARROW_DOWN,
        "left" => KeyCode::ARROW_LEFT,
        "right" => KeyCode::ARROW_RIGHT,
        "home" => KeyCode::HOME,
        "end" => KeyCode::END,
        "pageup" => KeyCode::PAGE_UP,
        "pagedown" => KeyCode::PAGE_DOWN,
        "insert" => KeyCode::INSERT,
        "delete" => KeyCode::DELETE,
        "f1" => KeyCode::F1,
        "f2" => KeyCode::F2,
        "f3" => KeyCode::F3,
        "f4" => KeyCode::F4,
        "f5" => KeyCode::F5,
        "f6" => KeyCode::F6,
        "f7" => KeyCode::F7,
        "f8" => KeyCode::F8,
        "f9" => KeyCode::F9,
        "f10" => KeyCode::F10,
        "f11" => KeyCode::F11,
        "f12" => KeyCode::F12,
        _ => KeyCode::UNIDENTIFIED,
    }
}
