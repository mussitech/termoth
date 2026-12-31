use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, WeakEntity, Window, div, px,
};
use termoth_git::{RepoSnapshot, WorktreeKind};
use termoth_protocol::{
    PaneId, PaneStatus, PaneStatusUpdate, PaneSummary, SpawnPaneRequest, TerminalSize,
};
use termoth_redact::Redactor;
use termoth_theme::CursorState;
use termoth_ui::layout::{ProjectId, SplitAxis, SplitDirection, TabId, WorkspaceTree};
use termoth_ui::{
    DEFAULT_TERMINAL_FONT_SIZE, TerminalCanvas, TerminalCanvasEvent, TerminalViewport,
    TermothTheme, mono_font, sanitize_hyperlink_uri,
};

use crate::chrome::find_bar::{FindBarActions, FindState, render_find_bar};
use crate::chrome::footer::{
    DaemonConnectionState, FooterActions, FooterModel, format_footer_cwd, render_footer,
};
use crate::chrome::palette::{PaletteActions, PaletteCommand, PaletteState, render_palette};
use crate::chrome::sidebar::{
    SidebarActions, SidebarPaneItem, SidebarProjectItem, SidebarTabItem, render_sidebar,
};
use crate::chrome::split_view::{SplitResizeCallback, SplitViewContext, render_split_node};
use crate::chrome::titlebar::{TitlebarActions, TitlebarTabItem, render_titlebar};
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, SanitizedGitSummary, aggregate_cursor_state, collapse_home_prefix,
    current_home_dir, format_display_path, format_primary_shortcut, is_disallowed_ui_char,
    pane_status_to_cursor_state, sanitize_display_text_opt, ui_body_font, ui_label_font,
};
use crate::git_bridge::{
    GitBridge, GitSnapshotCache, GitUiEvent, format_head_ref, is_broken_worktree,
};
use crate::runtime::{DaemonBridge, DaemonUiEvent, SpawnPurpose, TokioRuntimeGlobal};

const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
const MAX_DAEMON_EVENT_BATCH: usize = 32;
const MAX_GIT_EVENT_BATCH: usize = 16;

const MIN_ZOOM_FONT_SIZE: f32 = 10.0;
const MAX_ZOOM_FONT_SIZE: f32 = 28.0;
const FONT_ZOOM_STEP: f32 = 1.0;

struct PaneEntry {
    canvas: Entity<TerminalCanvas>,
    _canvas_sub: Subscription,
    status: PaneStatus,
    title: Option<String>,
    cwd: Option<String>,
    last_exit_code: Option<i32>,
    last_applied_seq: Option<u64>,
}

impl fmt::Debug for PaneEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaneEntry")
            .field("canvas_entity_id", &self.canvas.entity_id())
            .field("status", &self.status)
            .field("last_applied_seq", &self.last_applied_seq)
            .finish_non_exhaustive()
    }
}

/// Root GPUI desktop shell view owning the workspace split tree, live 120Hz [`TerminalCanvas`]
/// entities, `termoth-daemon` Tokio bridge, `termoth-git` watcher bridge, and canonical chrome.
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
    font_size: f32,
    default_cwd: PathBuf,
    home_dir: Option<String>,
    last_reported_sizes: HashMap<PaneId, TerminalSize>,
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
            .field("font_size", &self.font_size)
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
        let home_dir = current_home_dir();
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

        let daemon_pump = cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            while let Ok(first) = daemon_rx.recv().await {
                let mut batch = Vec::with_capacity(MAX_DAEMON_EVENT_BATCH);
                batch.push(first);
                while batch.len() < MAX_DAEMON_EVENT_BATCH {
                    match daemon_rx.try_recv() {
                        Ok(ev) => batch.push(ev),
                        Err(_) => break,
                    }
                }
                let updated = cx.update(|window, app| {
                    let Some(entity) = this.upgrade() else {
                        return false;
                    };
                    entity.update(app, |view, cx| {
                        for ev in batch {
                            view.handle_daemon_event(ev, window, cx);
                        }
                        cx.notify();
                    });
                    true
                });
                if !matches!(updated, Ok(true)) {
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
            font_size: DEFAULT_TERMINAL_FONT_SIZE,
            default_cwd,
            home_dir,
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

    fn sanitize_path(&self, raw: &str) -> String {
        format_display_path(
            self.redactor.as_ref(),
            raw,
            self.home_dir.as_deref(),
            DEFAULT_MAX_DISPLAY_CHARS,
        )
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
                let safe_path = self.sanitize_path(&path.to_string_lossy());
                let safe_message = self.sanitize(&message);
                tracing::debug!(
                    path = %safe_path,
                    error = %safe_message,
                    "git bridge watch notice"
                );
            }
        }
    }

    fn focus_active_canvas(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane_id) = self.workspace.active_pane()
            && let Some(entry) = self.panes.get(&pane_id)
        {
            let handle = entry.canvas.read(cx).focus_handle();
            window.focus(&handle, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn sync_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.open || self.find_bar.open {
            window.focus(&self.focus_handle, cx);
        } else {
            self.focus_active_canvas(window, cx);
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

    fn handle_canvas_event(
        &mut self,
        pane_id: PaneId,
        event: &TerminalCanvasEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TerminalCanvasEvent::Input(bytes) => {
                self.daemon.send_input_async(pane_id, bytes.clone());
            }
            TerminalCanvasEvent::Resize(size) => {
                if self.last_reported_sizes.get(&pane_id) != Some(size) {
                    self.last_reported_sizes.insert(pane_id, *size);
                    self.daemon.resize_pane(pane_id, *size);
                }
            }
            TerminalCanvasEvent::Focused(focused_pane_id) => {
                let focused = *focused_pane_id;
                let prev_pane = self.workspace.active_pane();
                let changed = prev_pane != Some(focused);
                if changed {
                    let _ = self.workspace.select_pane(focused);
                    self.sync_find_after_pane_switch(prev_pane, cx);
                    cx.notify();
                } else if self.find_bar.open {
                    let prev_summary = (self.find_bar.active_index, self.find_bar.total_matches);
                    self.sync_find_summary_from_active_canvas(cx);
                    if prev_summary != (self.find_bar.active_index, self.find_bar.total_matches) {
                        cx.notify();
                    }
                }
                if self.find_bar.open || self.palette.open {
                    self.sync_focus(window, cx);
                }
            }
            TerminalCanvasEvent::OpenHyperlink(uri) => {
                if let Some(safe_uri) = sanitize_hyperlink_uri(uri) {
                    cx.open_url(&safe_uri);
                } else {
                    tracing::debug!("blocked disallowed OSC 8 hyperlink URI");
                }
            }
            TerminalCanvasEvent::ScrollLines(lines) => {
                self.handle_canvas_scroll(pane_id, *lines, cx);
            }
        }
    }

    fn handle_canvas_scroll(&self, pane_id: PaneId, lines: i32, cx: &App) {
        if lines == 0 {
            return;
        }
        let Some(entry) = self.panes.get(&pane_id) else {
            return;
        };
        let viewport = entry.canvas.read(cx).viewport();
        if !viewport.alt_screen() {
            return;
        }
        let steps = lines.unsigned_abs().min(5) as usize;
        if steps == 0 {
            return;
        }
        let app_cursor = viewport.key_mode_state().cursor_key_application;
        let seq: &[u8] = match (lines > 0, app_cursor) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        let mut bytes = Vec::with_capacity(steps.saturating_mul(seq.len()));
        for _ in 0..steps {
            bytes.extend_from_slice(seq);
        }
        self.daemon.send_input_async(pane_id, bytes);
    }

    fn handle_daemon_event(
        &mut self,
        event: DaemonUiEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                self.sync_existing_panes(existing_panes, window, cx);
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
                self.sync_existing_panes(panes, window, cx);
            }
            DaemonUiEvent::PaneSpawned {
                pane_id,
                purpose,
                initial_size,
            } => {
                self.on_pane_spawned(pane_id, purpose, initial_size, window, cx);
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
                let status = attached.summary.status;
                let (canvas_to_update, needs_kitty_resync, is_stale_seq) =
                    if let Some(entry) = self.ensure_pane_entry(pane_id, cols, rows, window, cx) {
                        let canvas = entry.canvas.clone();
                        let needs_resync = canvas.read(cx).viewport().needs_kitty_resync();
                        let stale_seq = entry.last_applied_seq.is_some_and(|prev| seq <= prev);
                        if stale_seq && !needs_resync {
                            return;
                        }
                        if !stale_seq {
                            entry.status = status;
                            entry.title = attached.summary.title.clone();
                            entry.cwd = attached.summary.cwd.clone();
                            entry.last_applied_seq = Some(seq);
                        }
                        (Some(canvas), needs_resync, stale_seq)
                    } else {
                        (None, false, false)
                    };
                if let Some(canvas) = canvas_to_update {
                    canvas.update(cx, |canvas, cx| {
                        if !is_stale_seq {
                            if let Err(err) = canvas.apply_delta_with_modes(
                                &attached.frame,
                                attached.key_mode,
                                cx,
                            ) {
                                tracing::debug!(
                                    %pane_id,
                                    error = %err,
                                    "failed to apply initial viewport snapshot"
                                );
                            }
                            canvas.set_pane_status(status, cx);
                        }
                        if needs_kitty_resync {
                            canvas.apply_kitty_resync(&attached.frame.kitty, cx);
                        }
                    });
                }
                if let Some(cwd) = attached.summary.cwd.as_deref() {
                    self.watch_path(Path::new(cwd));
                }
                self.refresh_tab_metadata_for_pane(pane_id);
                self.daemon.frame_ack(pane_id, seq);
                if self.workspace.active_pane() == Some(pane_id) {
                    if !self.palette.open && !self.find_bar.open {
                        self.focus_active_canvas(window, cx);
                    }
                    if self.find_bar.open {
                        self.apply_find_query_to_active_canvas(cx);
                    }
                }
            }
            DaemonUiEvent::RenderDelta {
                pane_id,
                seq,
                delta,
            } => {
                let canvas = {
                    let Some(entry) = self.panes.get_mut(&pane_id) else {
                        if !self.workspace.contains_pane(pane_id) {
                            self.daemon.detach_pane(pane_id);
                        }
                        return;
                    };
                    if entry.last_applied_seq.is_some_and(|prev| seq <= prev) {
                        return;
                    }
                    entry.last_applied_seq = Some(seq);
                    entry.canvas.clone()
                };
                canvas.update(cx, |canvas, cx| {
                    if let Err(err) = canvas.apply_delta(&delta, cx) {
                        tracing::debug!(%pane_id, error = %err, "failed to apply render delta");
                    }
                });
                self.daemon.frame_ack(pane_id, seq);
                if self.find_bar.open && self.workspace.active_pane() == Some(pane_id) {
                    self.sync_find_summary_from_active_canvas(cx);
                }
            }
            DaemonUiEvent::KeyModeChanged { pane_id, key_mode } => {
                if let Some(canvas) = self.panes.get(&pane_id).map(|e| e.canvas.clone()) {
                    canvas.update(cx, |canvas, cx| {
                        if let Err(err) = canvas.sync_key_modes(key_mode, cx) {
                            tracing::debug!(%pane_id, error = %err, "failed to sync key mode state");
                        }
                    });
                }
            }
            DaemonUiEvent::PaneStatusUpdate(update) => {
                self.apply_pane_status_update(update, cx);
            }
            DaemonUiEvent::PaneClosed { pane_id, .. } => {
                let prev_pane = self.workspace.active_pane();
                if let Some(removed) = self.panes.remove(&pane_id) {
                    removed
                        .canvas
                        .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
                }
                self.last_reported_sizes.remove(&pane_id);
                let _ = self.workspace.close_pane(pane_id);
                self.evict_hidden_tab_images(Some(window), cx);
                self.resync_visible_kitty_images(cx);
                self.sync_find_after_pane_switch(prev_pane, cx);
                self.sync_focus(window, cx);
            }
            DaemonUiEvent::ApprovalRequest(req) => {
                let target_canvas = if let Some(entry) = self.panes.get_mut(&req.pane_id) {
                    entry.status = PaneStatus::NeedsYou;
                    Some(entry.canvas.clone())
                } else {
                    None
                };
                if let Some(canvas) = target_canvas {
                    canvas.update(cx, |canvas, cx| {
                        canvas.set_pane_status(PaneStatus::NeedsYou, cx);
                    });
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

    fn sync_existing_panes(
        &mut self,
        existing: Vec<PaneSummary>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if existing.is_empty() {
            if self.workspace.projects().is_empty() {
                self.spawn_pane_request(self.default_cwd.clone(), None, SpawnPurpose::Initial, cx);
            }
            return;
        }

        let mut attached_any = false;
        for summary in existing {
            let pane_id = summary.pane_id;
            let cols = summary.size.cols.max(1);
            let rows = summary.size.rows.max(1);
            let status = summary.status;
            let target_canvas =
                if let Some(entry) = self.ensure_pane_entry(pane_id, cols, rows, window, cx) {
                    entry.status = status;
                    entry.title = summary.title.clone();
                    entry.cwd = summary.cwd.clone();
                    Some(entry.canvas.clone())
                } else {
                    None
                };
            if let Some(canvas) = target_canvas {
                canvas.update(cx, |canvas, cx| canvas.set_pane_status(status, cx));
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
                    .map(|s| self.sanitize_path(s))
                    .unwrap_or_else(|| folder_display_name(&pane_cwd, self.home_dir.as_deref()));

                if let Some(existing_project_id) = self.find_project_by_path(&pane_cwd) {
                    let tab_id = self.alloc_tab_id();
                    let _ = self
                        .workspace
                        .add_tab(existing_project_id, tab_id, tab_title, pane_id);
                } else {
                    let project_id = self.alloc_project_id();
                    let tab_id = self.alloc_tab_id();
                    let project_name = folder_display_name(&pane_cwd, self.home_dir.as_deref());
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
            self.apply_find_query_to_active_canvas(cx);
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
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<&mut PaneEntry> {
        let initial_font_size = self.font_size;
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
                let canvas = cx.new(|cx| {
                    let mut canvas = TerminalCanvas::from_viewport(pane_id, viewport, cx);
                    canvas.set_font_size(initial_font_size, cx);
                    canvas
                });
                let canvas_sub =
                    cx.subscribe_in(&canvas, window, move |view, _canvas, event, window, cx| {
                        view.handle_canvas_event(pane_id, event, window, cx);
                    });
                Some(slot.insert(PaneEntry {
                    canvas,
                    _canvas_sub: canvas_sub,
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_pane = self.workspace.active_pane();
        let cols = initial_size.cols.max(1);
        let rows = initial_size.rows.max(1);
        let _ = self.ensure_pane_entry(pane_id, cols, rows, window, cx);

        match purpose {
            SpawnPurpose::Initial => {
                let project_id = self.alloc_project_id();
                let tab_id = self.alloc_tab_id();
                let name = folder_display_name(&self.default_cwd, self.home_dir.as_deref());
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
                        let name = folder_display_name(&self.default_cwd, self.home_dir.as_deref());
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
                    if let Some(removed) = self.panes.remove(&replacing_pane) {
                        removed
                            .canvas
                            .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
                    }
                    self.last_reported_sizes.remove(&replacing_pane);
                    self.daemon.close_pane(replacing_pane, false);
                } else if let Some(project_id) = self.workspace.active_project_id() {
                    let tab_id = self.alloc_tab_id();
                    let _ = self.workspace.add_tab(project_id, tab_id, "shell", pane_id);
                }
            }
        }

        self.evict_hidden_tab_images(Some(window), cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.daemon.attach_pane(pane_id, initial_size);
    }

    fn apply_pane_status_update(&mut self, update: PaneStatusUpdate, cx: &mut Context<Self>) {
        let pane_id = update.pane_id;
        let status = update.status;
        let last_exit_code = update.last_exit_code;
        let new_cwd = update.cwd.clone();
        let target_canvas = if let Some(entry) = self.panes.get_mut(&pane_id) {
            entry.status = status;
            if update.title.is_some() {
                entry.title = update.title;
            }
            if update.cwd.is_some() {
                entry.cwd = update.cwd;
            }
            if last_exit_code.is_some() {
                entry.last_exit_code = last_exit_code;
            }
            Some(entry.canvas.clone())
        } else {
            None
        };
        if let Some(canvas) = target_canvas {
            canvas.update(cx, |canvas, cx| {
                canvas.set_pane_status(status, cx);
                if last_exit_code.is_some() {
                    canvas.set_latest_command_exit_code(last_exit_code, cx);
                }
            });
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
                Some((id, self.sanitize_path(raw)))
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

    fn default_terminal_size(&self, cx: &App) -> TerminalSize {
        if let Some(pane_id) = self.workspace.active_pane()
            && let Some(entry) = self.panes.get(&pane_id)
        {
            let viewport = entry.canvas.read(cx).viewport();
            return TerminalSize {
                cols: viewport.cols().max(20),
                rows: viewport.rows().max(6),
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

    fn spawn_pane_request(
        &self,
        cwd: PathBuf,
        title: Option<String>,
        purpose: SpawnPurpose,
        cx: &App,
    ) {
        let size = self.default_terminal_size(cx);
        let request = SpawnPaneRequest {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            shell: None,
            args: Vec::new(),
            env: Vec::new(),
            size,
        };
        self.daemon.spawn_pane(request, title, purpose);
    }

    fn action_new_tab(&mut self, cx: &App) {
        let cwd = self.active_cwd();
        if let Some(project_id) = self.workspace.active_project_id() {
            self.spawn_pane_request(cwd, None, SpawnPurpose::NewTab { project_id }, cx);
        } else {
            self.spawn_pane_request(cwd, None, SpawnPurpose::Initial, cx);
        }
    }

    fn action_new_tab_in_project(&mut self, project_id: ProjectId, cx: &App) {
        let cwd = self
            .workspace
            .projects()
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| p.root_path.clone())
            .unwrap_or_else(|| self.default_cwd.clone());
        self.spawn_pane_request(cwd, None, SpawnPurpose::NewTab { project_id }, cx);
    }

    fn action_split(&mut self, axis: SplitAxis, cx: &App) {
        let Some(target_pane) = self.workspace.active_pane() else {
            self.action_new_tab(cx);
            return;
        };
        let cwd = self.active_cwd();
        self.spawn_pane_request(cwd, None, SpawnPurpose::Split { target_pane, axis }, cx);
    }

    fn action_close_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane_id) = self.workspace.active_pane() else {
            return;
        };
        self.close_pane_local_and_remote(pane_id, window, cx);
    }

    fn action_close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let prev_pane = self.workspace.active_pane();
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
            if let Some(removed) = self.panes.remove(&pane_id) {
                removed
                    .canvas
                    .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
            }
            self.last_reported_sizes.remove(&pane_id);
            self.daemon.close_pane(pane_id, false);
        }
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn close_pane_local_and_remote(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_pane = self.workspace.active_pane();
        let _ = self.workspace.close_pane(pane_id);
        if let Some(removed) = self.panes.remove(&pane_id) {
            removed
                .canvas
                .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
        }
        self.last_reported_sizes.remove(&pane_id);
        self.daemon.close_pane(pane_id, false);
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn action_new_workspace(&mut self, cx: &App) {
        let cwd = self.active_cwd();
        let idx = self.workspace.projects().len().saturating_add(1);
        let base_name = folder_display_name(&cwd, self.home_dir.as_deref());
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
            cx,
        );
    }

    fn action_restart_shell(&mut self, cx: &App) {
        let Some(active_pane) = self.workspace.active_pane() else {
            self.action_new_tab(cx);
            return;
        };
        let cwd = self.active_cwd();
        self.spawn_pane_request(
            cwd,
            None,
            SpawnPurpose::Restart {
                replacing_pane: active_pane,
            },
            cx,
        );
    }

    fn action_focus_direction(
        &mut self,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_pane = self.workspace.active_pane();
        let _ = self.workspace.focus_direction(direction);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn action_select_tab_index(
        &mut self,
        one_based_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_pane = self.workspace.active_pane();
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
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn action_copy_active_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(canvas) = self
            .workspace
            .active_pane()
            .and_then(|id| self.panes.get(&id))
            .map(|entry| entry.canvas.clone())
        else {
            return false;
        };
        canvas.update(cx, |canvas, cx| canvas.copy_selection(cx))
    }

    fn action_paste_to_active_canvas(&self, cx: &mut Context<Self>) -> bool {
        let Some(canvas) = self
            .workspace
            .active_pane()
            .and_then(|id| self.panes.get(&id))
            .map(|entry| entry.canvas.clone())
        else {
            return false;
        };
        canvas.update(cx, |canvas, cx| canvas.paste_from_clipboard(cx))
    }

    fn set_workspace_font_size(&mut self, target_size: f32, cx: &mut Context<Self>) {
        if !target_size.is_finite() {
            return;
        }
        let clamped = target_size.clamp(MIN_ZOOM_FONT_SIZE, MAX_ZOOM_FONT_SIZE);
        if (clamped - self.font_size).abs() <= f32::EPSILON {
            return;
        }
        self.font_size = clamped;
        let canvases: Vec<Entity<TerminalCanvas>> = self
            .panes
            .values()
            .map(|entry| entry.canvas.clone())
            .collect();
        for canvas in canvases {
            canvas.update(cx, |canvas, cx| canvas.set_font_size(clamped, cx));
        }
    }

    fn action_adjust_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.set_workspace_font_size(self.font_size + delta, cx);
    }

    fn action_reset_font_size(&mut self, cx: &mut Context<Self>) {
        self.set_workspace_font_size(DEFAULT_TERMINAL_FONT_SIZE, cx);
    }

    fn evict_hidden_tab_images(&self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        let visible: HashSet<PaneId> = self
            .workspace
            .active_tab()
            .map(|tab| tab.root.pane_ids().into_iter().collect())
            .unwrap_or_default();
        let hidden_canvases: Vec<Entity<TerminalCanvas>> = self
            .panes
            .iter()
            .filter(|&(&pane_id, _)| !visible.contains(&pane_id))
            .map(|(_, entry)| entry.canvas.clone())
            .collect();
        for canvas in hidden_canvases {
            if let Some(win) = window.as_deref_mut() {
                canvas.update(cx, |canvas, cx| canvas.evict_images_with_window(win, cx));
            } else {
                canvas.update(cx, |canvas, cx| canvas.evict_images(cx));
            }
        }
    }

    fn resync_visible_kitty_images(&self, cx: &App) {
        let Some(tab) = self.workspace.active_tab() else {
            return;
        };
        for pane_id in tab.root.pane_ids() {
            if let Some(entry) = self.panes.get(&pane_id) {
                let viewport = entry.canvas.read(cx).viewport();
                if viewport.needs_kitty_resync() {
                    let size = TerminalSize {
                        cols: viewport.cols(),
                        rows: viewport.rows(),
                        pixel_width: 0,
                        pixel_height: 0,
                    };
                    self.daemon.attach_pane(pane_id, size);
                }
            }
        }
    }

    fn clear_all_canvas_searches(&self, cx: &mut Context<Self>) {
        let canvases: Vec<Entity<TerminalCanvas>> = self
            .panes
            .values()
            .map(|entry| entry.canvas.clone())
            .collect();
        for canvas in canvases {
            canvas.update(cx, |canvas, cx| canvas.set_search_query("", false, cx));
        }
    }

    fn apply_find_query_to_active_canvas(&mut self, cx: &mut Context<Self>) {
        let Some(canvas) = self
            .workspace
            .active_pane()
            .and_then(|id| self.panes.get(&id))
            .map(|entry| entry.canvas.clone())
        else {
            self.find_bar.sync_summary((0, 0));
            return;
        };
        let query = self.find_bar.query.clone();
        let case_sensitive = self.find_bar.case_sensitive;
        let summary = canvas.update(cx, |canvas, cx| {
            canvas.set_search_query(query, case_sensitive, cx);
            canvas.search_match_summary()
        });
        self.find_bar.sync_summary(summary);
    }

    fn sync_find_summary_from_active_canvas(&mut self, cx: &App) {
        let summary = self
            .workspace
            .active_pane()
            .and_then(|id| self.panes.get(&id))
            .map_or((0, 0), |entry| entry.canvas.read(cx).search_match_summary());
        self.find_bar.sync_summary(summary);
    }

    fn sync_find_after_pane_switch(&mut self, prev_pane: Option<PaneId>, cx: &mut Context<Self>) {
        if !self.find_bar.open {
            return;
        }
        let current_pane = self.workspace.active_pane();
        if prev_pane != current_pane
            && let Some(old_id) = prev_pane
            && let Some(old_canvas) = self.panes.get(&old_id).map(|e| e.canvas.clone())
        {
            old_canvas.update(cx, |canvas, cx| canvas.set_search_query("", false, cx));
        }
        self.apply_find_query_to_active_canvas(cx);
    }

    fn open_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_bar.open();
        self.apply_find_query_to_active_canvas(cx);
        self.sync_focus(window, cx);
    }

    fn close_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_all_canvas_searches(cx);
        self.find_bar.close();
        self.sync_focus(window, cx);
    }

    fn toggle_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_bar.open {
            self.close_find_bar(window, cx);
        } else {
            self.open_find_bar(window, cx);
        }
    }

    fn find_next_match(&mut self, cx: &mut Context<Self>) {
        let Some(canvas) = self
            .workspace
            .active_pane()
            .and_then(|id| self.panes.get(&id))
            .map(|entry| entry.canvas.clone())
        else {
            self.find_bar.sync_summary((0, 0));
            return;
        };
        let summary = canvas.update(cx, |canvas, cx| {
            let _ = canvas.search_next(cx);
            canvas.search_match_summary()
        });
        self.find_bar.sync_summary(summary);
    }

    fn find_prev_match(&mut self, cx: &mut Context<Self>) {
        let Some(canvas) = self
            .workspace
            .active_pane()
            .and_then(|id| self.panes.get(&id))
            .map(|entry| entry.canvas.clone())
        else {
            self.find_bar.sync_summary((0, 0));
            return;
        };
        let summary = canvas.update(cx, |canvas, cx| {
            let _ = canvas.search_prev(cx);
            canvas.search_match_summary()
        });
        self.find_bar.sync_summary(summary);
    }

    fn execute_palette_command(
        &mut self,
        cmd: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette.close();
        match cmd {
            PaletteCommand::NewTab => self.action_new_tab(cx),
            PaletteCommand::SplitRight => self.action_split(SplitAxis::Horizontal, cx),
            PaletteCommand::SplitDown => self.action_split(SplitAxis::Vertical, cx),
            PaletteCommand::ClosePane => self.action_close_active_pane(window, cx),
            PaletteCommand::FocusLeft => {
                self.action_focus_direction(SplitDirection::Left, window, cx)
            }
            PaletteCommand::FocusRight => {
                self.action_focus_direction(SplitDirection::Right, window, cx)
            }
            PaletteCommand::FocusUp => self.action_focus_direction(SplitDirection::Up, window, cx),
            PaletteCommand::FocusDown => {
                self.action_focus_direction(SplitDirection::Down, window, cx)
            }
            PaletteCommand::ToggleSidebar => {
                self.sidebar_open = !self.sidebar_open;
            }
            PaletteCommand::FindInTerminal => {
                self.open_find_bar(window, cx);
            }
            PaletteCommand::NewWorkspace => self.action_new_workspace(cx),
            PaletteCommand::RestartShell => self.action_restart_shell(cx),
        }
        self.sync_focus(window, cx);
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let mods = &ks.modifiers;
        let key = ks.key.as_str();

        // 1. Command Palette modal captures keyboard navigation and query editing.
        if self.palette.open {
            if is_chrome_primary_modifier(mods) && key.eq_ignore_ascii_case("k") {
                self.palette.close();
                self.sync_focus(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            match key {
                "escape" => {
                    self.palette.close();
                    self.sync_focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" => {
                    self.palette.move_up();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" => {
                    self.palette.move_down();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" => {
                    if let Some(cmd) = self.palette.selected_command() {
                        self.execute_palette_command(cmd, window, cx);
                    } else {
                        self.palette.close();
                        self.sync_focus(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "backspace" => {
                    self.palette.pop_char();
                    cx.stop_propagation();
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
                    cx.stop_propagation();
                    return;
                }
            }
        }

        // 2. Global desktop workspace shortcuts (`Cmd` on macOS, `Ctrl+Shift` / `Ctrl+Alt` on
        // Linux/Windows so raw `Ctrl+W/D/B/F/K/T/C` always pass untouched to shell/tmux/vim).
        if is_chrome_focus_modifier(mods) {
            let dir = match key {
                "left" => Some(SplitDirection::Left),
                "right" => Some(SplitDirection::Right),
                "up" => Some(SplitDirection::Up),
                "down" => Some(SplitDirection::Down),
                _ => None,
            };
            if let Some(direction) = dir {
                self.action_focus_direction(direction, window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }

        if is_chrome_split_down_modifier(mods) && key.eq_ignore_ascii_case("d") {
            self.action_split(SplitAxis::Vertical, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if is_chrome_shift_action_modifier(mods) {
            match key.to_ascii_lowercase().as_str() {
                "n" => {
                    self.action_new_workspace(cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "r" => {
                    self.action_restart_shell(cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        // Font zoom (`Cmd/Ctrl+Plus`, `Cmd/Ctrl+Minus`, `Cmd/Ctrl+0`).
        if is_zoom_in_shortcut(mods, key) {
            self.action_adjust_font_size(FONT_ZOOM_STEP, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if is_zoom_out_shortcut(mods, key) {
            self.action_adjust_font_size(-FONT_ZOOM_STEP, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if is_zoom_reset_shortcut(mods, key) {
            self.action_reset_font_size(cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if is_chrome_primary_modifier(mods) {
            if let Some(tab_index) = parse_tab_shortcut_index(key) {
                self.action_select_tab_index(tab_index, window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            match key.to_ascii_lowercase().as_str() {
                "k" => {
                    self.palette.toggle();
                    self.sync_focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "f" => {
                    self.toggle_find_bar(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "b" => {
                    self.sidebar_open = !self.sidebar_open;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "t" => {
                    self.action_new_tab(cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "w" => {
                    self.action_close_active_pane(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "d" => {
                    self.action_split(SplitAxis::Horizontal, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "c" => {
                    let copied = self.action_copy_active_selection(cx);
                    if copied || !cfg!(target_os = "macos") {
                        cx.stop_propagation();
                        return;
                    }
                }
                "v" => {
                    if self.find_bar.open {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                            && self.find_bar.push_str(&text)
                        {
                            self.apply_find_query_to_active_canvas(cx);
                            cx.notify();
                        }
                    } else {
                        let _ = self.action_paste_to_active_canvas(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // 3. Floating terminal find bar keyboard editing when open.
        if self.find_bar.open {
            match key {
                "escape" => {
                    self.close_find_bar(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
                "enter" => {
                    if mods.shift {
                        self.find_prev_match(cx);
                    } else {
                        self.find_next_match(cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                "backspace" => {
                    if self.find_bar.pop_char() {
                        self.apply_find_query_to_active_canvas(cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {
                    if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                        && !text.chars().all(is_disallowed_ui_char)
                        && self.find_bar.push_str(text)
                    {
                        self.apply_find_query_to_active_canvas(cx);
                        cx.notify();
                    }
                    if !ks.is_modifier_key() {
                        cx.stop_propagation();
                    }
                }
            }
        }

        // 4. All remaining terminal keystrokes (including IME / dead-key composition) propagate
        // untouched to the focused `TerminalCanvas`.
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
                title: SharedString::from(self.sanitize_path(&tab.title)),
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
                                    .map(|s| self.sanitize_path(s))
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
                            title: SharedString::from(self.sanitize_path(&tab.title)),
                            active: tab.id == project.active_tab,
                            cursor_state: tab.cursor_state,
                            panes,
                        }
                    })
                    .collect();

                SidebarProjectItem {
                    id: project.id,
                    name: SharedString::from(self.sanitize_path(&project.name)),
                    active: is_active_project,
                    git,
                    tabs,
                }
            })
            .collect()
    }

    fn build_footer_model(&self, cx: &App) -> FooterModel {
        let cwd = self.active_cwd();
        let cwd_display = format_footer_cwd(
            self.redactor.as_ref(),
            &cwd.to_string_lossy(),
            self.home_dir.as_deref(),
        );
        let git = self.git_snapshot_for_path(&cwd);

        let (cols, rows, pane_status) = match self
            .workspace
            .active_pane()
            .and_then(|pane_id| self.panes.get(&pane_id))
        {
            Some(entry) => {
                let viewport = entry.canvas.read(cx).viewport();
                (viewport.cols(), viewport.rows(), Some(entry.status))
            }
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
                                    this.action_new_tab(cx);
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
        let view = cx.entity().downgrade();

        // Titlebar wiring.
        let titlebar_tabs = self.build_titlebar_items();
        let titlebar_actions = TitlebarActions {
            on_select_tab: {
                let view = view.clone();
                Arc::new(move |tab_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let prev_pane = this.workspace.active_pane();
                        if let Some(project_id) = this.workspace.active_project_id() {
                            let _ = this.workspace.select_tab(project_id, tab_id);
                            this.evict_hidden_tab_images(Some(window), cx);
                            this.resync_visible_kitty_images(cx);
                            this.sync_find_after_pane_switch(prev_pane, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        }
                    });
                })
            },
            on_close_tab: {
                let view = view.clone();
                Arc::new(move |tab_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.action_close_tab(tab_id, window, cx);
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
                Arc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.action_new_tab(cx);
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_sidebar: {
                let view = view.clone();
                Arc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.sidebar_open = !this.sidebar_open;
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                })
            },
            on_split_right: {
                let view = view.clone();
                Arc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.action_split(SplitAxis::Horizontal, cx);
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                })
            },
            on_split_down: {
                let view = view.clone();
                Arc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.action_split(SplitAxis::Vertical, cx);
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_palette: {
                let view = view.clone();
                Arc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.palette.toggle();
                        this.sync_focus(window, cx);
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
                    Arc::new(move |project_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let prev_pane = this.workspace.active_pane();
                            let _ = this.workspace.select_project(project_id);
                            this.evict_hidden_tab_images(Some(window), cx);
                            this.resync_visible_kitty_images(cx);
                            this.sync_find_after_pane_switch(prev_pane, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_select_tab: {
                    let view = view.clone();
                    Arc::new(move |project_id, tab_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let prev_pane = this.workspace.active_pane();
                            let _ = this.workspace.select_tab(project_id, tab_id);
                            this.evict_hidden_tab_images(Some(window), cx);
                            this.resync_visible_kitty_images(cx);
                            this.sync_find_after_pane_switch(prev_pane, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_select_pane: {
                    let view = view.clone();
                    Arc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let prev_pane = this.workspace.active_pane();
                            let _ = this.workspace.select_pane(pane_id);
                            this.evict_hidden_tab_images(Some(window), cx);
                            this.resync_visible_kitty_images(cx);
                            this.sync_find_after_pane_switch(prev_pane, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_close_tab: {
                    let view = view.clone();
                    Arc::new(move |tab_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.action_close_tab(tab_id, window, cx);
                            cx.notify();
                        });
                    })
                },
                on_new_tab_in_project: {
                    let view = view.clone();
                    Arc::new(move |project_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.action_new_tab_in_project(project_id, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_new_workspace: {
                    let view = view.clone();
                    Arc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.action_new_workspace(cx);
                            this.sync_focus(window, cx);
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
        let footer_model = self.build_footer_model(cx);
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
                Arc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.palette.toggle();
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                })
            },
        };
        let footer = render_footer(&theme, &footer_model, &footer_actions);

        // Active split-tree canvas powered directly by 120Hz `Entity<TerminalCanvas>`.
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
            let pane_theme = theme.clone();
            let render_pane = |pane_id: PaneId,
                               is_focused: bool,
                               _window: &mut Window,
                               _cx: &mut App|
             -> AnyElement {
                render_pane_canvas(
                    pane_id,
                    is_focused,
                    split_pane_count > 1,
                    panes.get(&pane_id).map(|entry| entry.canvas.clone()),
                    &pane_theme,
                )
            };

            let split_ctx = SplitViewContext {
                tab_id: active_tab_id,
                active_pane,
                theme: &theme,
                on_resize: &on_resize,
                render_pane: &render_pane,
            };
            render_split_node(&split_root, &split_ctx, window, cx)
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
                on_focus: {
                    let view = view.clone();
                    Arc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.sync_focus(window, cx);
                        });
                    })
                },
                on_toggle_case: {
                    let view = view.clone();
                    Arc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.find_bar.toggle_case_sensitive();
                            this.apply_find_query_to_active_canvas(cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_prev: {
                    let view = view.clone();
                    Arc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.find_prev_match(cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_next: {
                    let view = view.clone();
                    Arc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.find_next_match(cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_close: {
                    let view = view.clone();
                    Arc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.close_find_bar(window, cx);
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
            .capture_key_down(cx.listener(Self::handle_key_down))
            .child(titlebar)
            .child(middle_row)
            .child(footer);

        // Opaque `Cmd/Ctrl+K` Command Palette overlay (zero backdrop blur).
        if self.palette.open {
            let palette_actions = PaletteActions {
                on_execute: {
                    let view = view.clone();
                    Arc::new(move |cmd, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.execute_palette_command(cmd, window, cx);
                        });
                    })
                },
                on_dismiss: {
                    let view = view.clone();
                    Arc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.palette.close();
                            this.sync_focus(window, cx);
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

/// Renders a live 120Hz [`TerminalCanvas`] entity inside `split_view`, adding a subtle `1px` top
/// accent hairline when multiple split panes are visible.
fn render_pane_canvas(
    pane_id: PaneId,
    is_focused: bool,
    show_focus_accent: bool,
    canvas: Option<Entity<TerminalCanvas>>,
    theme: &TermothTheme,
) -> AnyElement {
    let Some(canvas) = canvas else {
        let (term_size, _) =
            TermothTheme::type_style_metrics(theme.source.typography.terminal_default);
        return div()
            .id(SharedString::from(format!("terminal-pane-{}", pane_id.0)))
            .size_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.colors.noite)
            .font(mono_font(FontWeight::NORMAL))
            .text_size(term_size)
            .text_color(theme.colors.apagado)
            .child("Starting shell…")
            .into_any_element();
    };

    if !show_focus_accent {
        return canvas.into_any_element();
    }

    div()
        .id(SharedString::from(format!("terminal-pane-{}", pane_id.0)))
        .size_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .bg(theme.colors.noite)
        .border_t_1()
        .border_color(if is_focused {
            theme.colors.asa
        } else {
            gpui::transparent_black()
        })
        .child(
            div()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .child(canvas.into_any_element()),
        )
        .into_any_element()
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

fn is_zoom_modifier(mods: &gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.platform && !mods.control && !mods.alt
    } else {
        mods.control && !mods.platform && !mods.alt
    }
}

fn is_zoom_in_shortcut(mods: &gpui::Modifiers, key: &str) -> bool {
    is_zoom_modifier(mods) && matches!(key, "+" | "=")
}

fn is_zoom_out_shortcut(mods: &gpui::Modifiers, key: &str) -> bool {
    is_zoom_modifier(mods) && !mods.shift && key == "-"
}

fn is_zoom_reset_shortcut(mods: &gpui::Modifiers, key: &str) -> bool {
    is_zoom_modifier(mods) && !mods.shift && key == "0"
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

fn folder_display_name(path: &Path, home: Option<&str>) -> String {
    if collapse_home_prefix(&path.to_string_lossy(), home) == "~" {
        return "~".to_owned();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "workspace".to_owned())
}
