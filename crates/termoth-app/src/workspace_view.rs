mod agent_bar;
mod agent_drafts;
mod agents_keys;
mod all_windows;
mod app_activate;
mod app_link;
mod app_quit;
mod canvas_binding;
mod close_stake;
mod daemon_pump;
mod daemon_settings;
mod deny_field;
mod dismiss;
mod feedback_expiry;
mod find;
mod followed_ask;
mod held_keys;
mod local_files;
mod mthop_notice;
mod new_terminals;
mod notice_panel;
mod notices;
mod paste;
mod path_drop;
mod peer_results;
mod quota;
mod resume;
mod settings_keys;
mod settings_screen;
mod settings_values;
mod shared_asks;
mod shared_events;
mod shared_state;
mod tab_keys;
mod terminal_font;
mod terminal_menu;
mod text_keys;
mod update_flow;
mod window_effects;
mod window_panes;
mod window_place;
mod window_state;
mod window_sync;
mod window_tree;
mod workspace_close;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    AnimationExt, AnyElement, App, AppContext as _, ClipboardItem, Context, DispatchPhase, Div,
    Entity, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, IsZero as _,
    KeyDownEvent, KeyUpEvent, Keystroke, ModifiersChangedEvent, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, Render, ScrollEvent, ScrollHandle, SharedString, Size,
    SpringAnimation, SpringConfig, StatefulInteractiveElement, Styled, Task, WeakEntity, Window,
    canvas, div, px,
};
use termoth_git::{RepoSnapshot, WorktreeKind};
use termoth_protocol::{
    ApprovalDecision, KeyModifiers, MAX_HOOK_EVENTS, MAX_TIMELINE_EVENTS, MouseInput,
    MousePosition, MthopForgetRequest, MthopPeerLocation, MthopPeerStatus, MthopResumeOutcome,
    MthopResumeRefusal, MthopResumeRequest, PaneId, PaneStatus, PaneSummary, PendingAskSource,
    PendingAskSummary, SpawnPaneRequest, TerminalSize,
};
use termoth_redact::Redactor;
use termoth_theme::WorkspaceColor;
use termoth_ui::layout::{
    ClosePaneOutcome, ProjectId, ProjectState, SplitAxis, SplitDirection, TabId, TabState,
    WorkspaceTree,
};
use termoth_ui::{
    ScrollCommand, SessionBadgeKind, TerminalCanvas, TerminalCanvasEvent, TerminalViewport,
    TermothTheme, address_to_open, detect_session_badge, mono_font, pointer_tracker,
    scroll_shortcut, smart_session_title,
};

use self::agent_bar::AgentBar;
use self::all_windows::SavedActive;
pub(crate) use self::daemon_pump::{WindowAddress, poll_pane_processes, pump_daemon_events};
use self::deny_field::{DenyField, HubShortcut};
use self::mthop_notice::MthopNotice;
use self::new_terminals::NewTerminals;
use self::notices::{DaemonNotice, FooterNotices};
use self::paste::Pastes;
use self::reduced_motion::Motion;
use self::resume::{ResumeView, take_workspace};
use self::settings_screen::SettingsScreen;
pub(crate) use self::shared_state::SharedState;
use self::terminal_font::TerminalFont;
use self::update_flow::UpdateFlow;
use self::window_place::WindowPlace;
pub use self::window_place::restore_window_place;
use self::window_state::WindowState;
use self::workspace_close::CloseTarget;
use crate::app_model::{
    AppLink, AppModel, Audience, Ids, ModelEvent, ShowsChoices as _, WindowKey,
};
use crate::chrome::accordion::SectionMotion;
use crate::chrome::agents::{
    AgentPeerItem, AgentSessionItem, AgentTimelineItem, AgentViewActions, AgentViewFrame,
    AgentViewModel, AgentsPage, AskedQuestion, ComposerInputOutcome, ComposerPasteError,
    MAX_COMPOSER_DRAFT_BYTES, MTHOP_INSTALL_COMMAND, PeerAction, PeerCursorView, PeerLink,
    PeerListArea, append_composer_input, append_composer_paste, clickable_peer_keys,
    effective_peer_filter, filter_inline_approvals, group_peers, offers_account_resume,
    offline_group_shown, peer_action, render_agent_view, resume_refusal_text,
    sanitize_composer_input, step_peer_cursor, validate_composer_send_target,
};
use crate::chrome::ask_decision::card_text;
use crate::chrome::asks_hub::{
    AgentQuestion, AsksHubActions, AsksHubAskItem, AsksHubFeedback, AsksHubModel,
    ask_list_child_index, can_resolve_ask, format_age, format_sha256_short_prefix, render_asks_hub,
};
use crate::chrome::click_sequence::ClickTarget;
use crate::chrome::context_menu::{
    ContextMenuActions, ContextMenuKind, ContextMenuState, render_context_menu,
};
use crate::chrome::daemon_restart::{
    ConfirmationChoice, DaemonRestartActions, DaemonRestartDialog, PressGuard, render_confirmation,
    render_daemon_restart,
};
use crate::chrome::drag_preview::{
    DraggedPane, DraggedTab, DraggedWorkspace, compute_live_reorder_target,
};
use crate::chrome::find_bar::{FindPlace, FindState, render_find_bar};
use crate::chrome::footer::{
    DaemonConnectionState, FooterActions, FooterModel, FooterState, FooterTelemetry,
    format_footer_cwd, render_footer,
};
use crate::chrome::hook_inspector::{
    Filters, HOOK_INSPECTOR_KEY, HistoryStatus, HookInspectorActions, HookInspectorModel,
    HookInspectorState, InspectorFocus, SelectionMove, render_hook_inspector,
};
use crate::chrome::monitor_modal::{
    MonitorModalActions, MonitorModalModel, MonitorModalPaneRow, render_monitor_modal,
};
use crate::chrome::palette::{PaletteActions, PaletteCommand, PaletteState, render_palette};
use crate::chrome::panel_resize::{
    AGENT_ROSTER_WIDTH_PX, Panel, PanelActions, PanelBorder, PanelResize, SETTINGS_NAV_WIDTH_PX,
};
use crate::chrome::peer_actions::{
    DialogFocus, ForgetAge, ForgetDialog, ForgetReport, ForgetTarget, PeerForget, SavedForgetAge,
    is_forgettable_name,
};
use crate::chrome::resume_header::ResumeActions;
use crate::chrome::scroll_hint::scroll_by_key;
use crate::chrome::sidebar::{
    SIDEBAR_HAIRLINE_WIDTH, SidebarActions, SidebarPaneItem, SidebarProjectItem,
    SidebarTabDragMove, SidebarTabItem, SidebarWorkspaceDragMove, render_sidebar,
};
use crate::chrome::split_view::{
    PaneHeaderInfo, PaneSpan, SplitPaneActions, SplitResizeCallback, SplitViewContext,
    render_split_node,
};
use crate::chrome::steady_press::count_presses;
use crate::chrome::titlebar::{TitlebarActions, TitlebarState, render_titlebar};
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, InlineRenameState, REDACTOR_UNAVAILABLE_PLACEHOLDER, RenameSurface,
    RenameTarget, SanitizedGitSummary, aggregate_cursor_state, bounded_utf8_prefix,
    chrome_hairline, collapse_home_prefix, format_display_path, format_primary_shortcut,
    is_disallowed_ui_char, pane_status_to_cursor_state, resolve_inline_rename_seed,
    tab_shortcut_hint, ui_body_font, ui_label_font,
};
use crate::control_plane_state::{
    ControlPlaneView, DEFAULT_HOOK_EVENTS_LIMIT, MAX_DENY_REASON_DRAFT_BYTES, SurfaceMode,
    agent_question_parties, is_ask_resolvable, same_run,
};
use crate::exact_view::{ExactSurface, ExactViewState};
use crate::git_bridge::{GitBridge, GitSnapshotCache, format_head_ref, is_broken_worktree};
use crate::monitor_bridge::{MonitorBridge, MonitorState};
use crate::runtime::{
    DAEMON_VERSION_UNKNOWN, DaemonBuild, DaemonStamp, RESTART_DAEMON_FAILED, ResumedPane,
    SIDEBAR_TOGGLE_RESIZE_SETTLE, SpawnPurpose,
};
use crate::state_persist::{
    Choice, LatestLayout, SavedSwitch, StatePersistError, UiStateSaver, layout_for_connection,
};
use crate::tab_recall::{add_split_tab, split_of};
use crate::terminal_font::FontCommand;
pub use app_activate::{activate_when_asked, workspace_window};
pub use app_quit::request_quit;
use held_keys::{ArrowDown, EnterRepeatGuard};
pub use paste::PASTE_WARNING_DEFAULT;
pub use text_keys::{CLIPBOARD_WRITE_DEFAULT, COPY_ON_SELECT_DEFAULT};

const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
/// Sentinel passed to `AttachPane` so `PaneActor` attaches without forcing a stale resize;
/// `DaemonBridge`'s serialized `resize_task` remains the single authoritative source of resizes.
const ATTACH_WITHOUT_RESIZE: TerminalSize = TerminalSize {
    cols: 0,
    rows: 0,
    pixel_width: 0,
    pixel_height: 0,
};
/// The first line of an agent's question, as a peer row tooltip shows it.
const MAX_QUESTION_LINE_BYTES: usize = 120;
const PID_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Window after a drag completes or cancels during which synthetic pointer clicks and double-clicks
/// on chrome tabs, workspace headers, and pane headers are suppressed so mouse-up never triggers
/// accidental selection, collapse, or inline-rename flicker. Keyboard shortcuts are never blocked.
pub const POST_DROP_CLICK_SUPPRESSION: Duration = Duration::from_millis(300);

/// Cooldown after any blocking P0/P1 ask shift (insertion, reorder, or removal) while the
/// Pending Asks Hub is open, blocking Approve/Deny actions so a race can never hijack a
/// keystroke or click.
pub(crate) const ASKS_HUB_REORDER_ACTION_GUARD: Duration = Duration::from_millis(350);
/// How long "That pane has closed" stays once the new list is in.
const PEER_CLOSED_NOTICE_LINGER: Duration = Duration::from_secs(4);
/// How long a successful forget is said, and how often it is looked at again while held.
const PEER_FORGOTTEN_LINGER: Duration = Duration::from_secs(5);
const PEER_FORGOTTEN_HELD_RECHECK: Duration = Duration::from_millis(500);

/// What a tooltip says about one question between agents, redacted.
struct QuestionText {
    asker: SharedString,
    asked: SharedString,
    first_line: SharedString,
}

/// What asked for a jump to a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JumpTrigger {
    Enter,
    Pointer,
    /// A shortcut or a sidebar control: no key or click of it can repeat into the terminal.
    Direct,
}

/// What the person is on, and how much they have done: taken when a resume is asked for and
/// again when it is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PersonAt {
    /// Another window is never where it was asked from.
    window: WindowKey,
    surface: SurfaceMode,
    project: Option<ProjectId>,
    pane: Option<PaneId>,
    /// Keys, clicks and wheel moves so far; a double-click counts once.
    presses: u64,
}

/// A resumed tab takes the focus only from where it was asked for, with nothing pressed or moved
/// since and nothing open over it.
fn resume_takes_focus(asked: PersonAt, now: PersonAt, modal_open: bool) -> bool {
    !modal_open && asked == now
}

/// The resume that has not been answered.
#[derive(Debug, Clone, Copy)]
struct PendingResume {
    key: u64,
    asked: PersonAt,
    /// The terminal the session goes into; `None` when asked from the peer list.
    slot: Option<PaneId>,
}

/// A notice in the peer list header: why a click on a peer did not go through.
#[derive(Debug)]
struct PeerNotice {
    text: SharedString,
    /// Takes the notice down; set once the new list is in. Dropping it cancels.
    expiry: Option<Task<()>>,
}

/// Returns `true` when a synthetic pointer click occurring at `now` falls strictly inside the
/// [`POST_DROP_CLICK_SUPPRESSION`] cooldown window following `last_drag_end`.
#[must_use]
pub fn should_suppress_post_drop_click(last_drag_end: Option<Instant>, now: Instant) -> bool {
    last_drag_end.is_some_and(|ended_at| {
        now.saturating_duration_since(ended_at) < POST_DROP_CLICK_SUPPRESSION
    })
}

struct PaneEntry {
    canvas: Entity<TerminalCanvas>,
    status: PaneStatus,
    title: Option<String>,
    cwd: Option<String>,
    last_exit_code: Option<i32>,
    last_applied_seq: Option<u64>,
    /// Whether a live update ever moved `cwd`.
    told_cwd: bool,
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

/// Strictly validates and normalizes a local working directory path (plain path or `file://`
/// OSC 7 URI), rejecting relative paths, remote hosts, UNC/SMB/device/verbatim paths,
/// NUL/control/Bidi/unsafe format chars, and `[REDACTED` placeholders.
#[must_use]
pub fn sanitize_local_cwd(raw: &str) -> Option<PathBuf> {
    termoth_daemon::normalize_local_cwd(raw).map(PathBuf::from)
}

fn is_filesystem_root(path: &Path) -> bool {
    path.parent().is_none()
}

/// Resolves the startup working directory safely across CLI launches and macOS LaunchServices
/// (Dock/Spotlight/Finder launches where `std::env::current_dir()` defaults to `/`):
/// 1. Valid local non-root `process_cwd`
/// 2. Valid local non-root user home directory (`$HOME` / `%USERPROFILE%`)
/// 3. Valid local `process_cwd` (e.g. minimal container without `$HOME`)
/// 4. Platform root directory fallback
#[must_use]
pub fn resolve_startup_cwd(process_cwd: Option<&Path>, home_dir: Option<&str>) -> PathBuf {
    let valid_process_cwd = process_cwd
        .and_then(Path::to_str)
        .and_then(sanitize_local_cwd);
    if let Some(ref cwd) = valid_process_cwd
        && !is_filesystem_root(cwd)
    {
        return cwd.clone();
    }
    if let Some(home) = home_dir.and_then(sanitize_local_cwd)
        && !is_filesystem_root(&home)
    {
        return home;
    }
    if let Some(cwd) = valid_process_cwd {
        return cwd;
    }
    #[cfg(windows)]
    {
        PathBuf::from(r"C:\")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/")
    }
}

/// Derives a friendly default workspace name from `path` (never `"/"` or lowercase
/// `"workspace"`): maps the user's home directory to `"Home"`, uses the directory basename when
/// present (e.g. `"termoth"`), and falls back to `"Workspace"`.
#[must_use]
pub fn default_workspace_name(path: &Path, home: Option<&str>) -> String {
    if collapse_home_prefix(&path.to_string_lossy(), home) == "~" {
        return "Home".to_owned();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "/" && *name != "\\")
        .map(str::to_owned)
        .unwrap_or_else(|| "Workspace".to_owned())
}

fn default_tab_fallback_title(path: &Path, home: Option<&str>) -> String {
    if collapse_home_prefix(&path.to_string_lossy(), home) == "~" {
        return "~".to_owned();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "/" && *name != "\\")
        .map(str::to_owned)
        .unwrap_or_else(|| "Shell".to_owned())
}

/// Resolves the secondary muted sidebar subline `(git_branch, detail_text)` without repeating
/// `display_title` directly beneath itself (e.g. avoids showing `"~"` below `"~"` or `"/"` below
/// `"/"` by falling back to the clean active shell/process name or badge label).
#[must_use]
pub fn resolve_tab_subline(
    display_title: &str,
    git_branch: Option<&str>,
    folded_path: &str,
    foreground_process: Option<&str>,
    badge: SessionBadgeKind,
) -> (Option<SharedString>, SharedString) {
    if let Some(branch) = git_branch.map(str::trim).filter(|b| !b.is_empty()) {
        return (
            Some(SharedString::from(branch.to_owned())),
            SharedString::from(folded_path.to_owned()),
        );
    }

    let title_trimmed = display_title.trim();
    let path_trimmed = folded_path.trim();
    if !path_trimmed.is_empty() && !path_trimmed.eq_ignore_ascii_case(title_trimmed) {
        return (None, SharedString::from(path_trimmed.to_owned()));
    }

    if let Some(proc_name) = foreground_process {
        let base = proc_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(proc_name)
            .trim_start_matches('-')
            .trim();
        if !base.is_empty() && !base.eq_ignore_ascii_case(title_trimmed) {
            return (None, SharedString::from(base.to_owned()));
        }
    }

    let badge_label = badge.label();
    if !badge_label.eq_ignore_ascii_case(title_trimmed) {
        (None, SharedString::from(badge_label))
    } else {
        (None, SharedString::from("Shell"))
    }
}

/// Resolves the initial working directory for a Quick Terminal (and new-tab / split actions)
/// using strict priority after validating every candidate through [`sanitize_local_cwd`]:
/// 1. Live valid local CWD of the last active pane
/// 2. Active workspace project's valid local root path
/// 3. User's valid local home directory (`$HOME` / `%USERPROFILE%`)
/// 4. Fallback directory
#[must_use]
pub fn resolve_quick_terminal_cwd(
    active_pane_cwd: Option<&str>,
    active_project_root: Option<&Path>,
    home_dir: Option<&str>,
    fallback_cwd: &Path,
) -> PathBuf {
    if let Some(cwd) = active_pane_cwd.and_then(sanitize_local_cwd) {
        return cwd;
    }
    if let Some(root) = active_project_root
        .and_then(Path::to_str)
        .and_then(sanitize_local_cwd)
    {
        return root;
    }
    if let Some(home) = home_dir.and_then(sanitize_local_cwd) {
        return home;
    }
    fallback_cwd.to_path_buf()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveDragKind {
    Workspace(ProjectId),
    Tab(TabId),
    Pane { tab_id: TabId, pane_id: PaneId },
}

struct LiveDragState {
    kind: LiveDragKind,
    pre_drag_workspace: WorkspaceTree,
    last_pointer_y: Option<f32>,
    mutated: bool,
}

impl fmt::Debug for LiveDragState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveDragState")
            .field("kind", &self.kind)
            .field("mutated", &self.mutated)
            .finish_non_exhaustive()
    }
}

/// Wall clock in milliseconds, comparable with the daemon's event times.
pub(crate) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default()
}

mod notifications;
mod reduced_motion;
mod waiting;

/// Asks for git information about `path`, if it is a folder on this computer.
fn watch_path(git: Option<&GitBridge>, path: &Path) {
    if let Some(git) = git
        && let Some(valid) = path.to_str().and_then(sanitize_local_cwd)
    {
        git.watch_dir(valid);
    }
}

/// The confirmation on screen.
#[derive(Debug, Clone, Copy)]
enum Confirmation {
    AppRestart,
    CloseWorkspace,
    DaemonRestart,
    ForgetPeers,
    Paste,
}

/// The view of one window: it shows the split tree the model holds for it, with live 120Hz
/// [`TerminalCanvas`] entities and canonical chrome, over what every window shares.
pub struct WorkspaceView {
    app: AppLink,
    // Handles to what `AppModel` holds.
    git: Option<Rc<GitBridge>>,
    git_snapshots: Rc<RefCell<GitSnapshotCache>>,
    monitor: Option<Rc<MonitorBridge>>,
    monitor_state: Rc<MonitorState>,
    ui_state_saver: Option<Rc<UiStateSaver>>,
    redactor: Option<Rc<Redactor>>,
    ids: Rc<Ids>,
    shared: Entity<SharedState>,
    win: WindowState,
}

impl fmt::Debug for WorkspaceView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspaceView")
            .field("shared", &self.shared)
            .field(
                "agent_view_expanded_ask_id_len",
                &self
                    .win
                    .agent_view_expanded_ask_id
                    .as_ref()
                    .map(String::len),
            )
            .field("agent_composer_focused", &self.win.agent_composer_focused)
            .field(
                "agent_composer_draft_len",
                &self.win.agent_composer_draft.len(),
            )
            .field("agent_composer_target", &self.win.agent_composer_target)
            .field(
                "has_agent_composer_notice",
                &self.win.agent_composer_notice.is_some(),
            )
            .field(
                "expanded_timeline_events_count",
                &self.win.expanded_timeline_events.len(),
            )
            .field("sidebar_open", &self.win.sidebar_open)
            .field("was_fullscreen", &self.win.was_fullscreen)
            .field("palette_open", &self.win.palette.open)
            .field("find_bar_open", &self.win.find_bar.open)
            .field("monitor_modal_open", &self.win.monitor_modal_open)
            .field("inline_rename_active", &self.win.inline_rename.is_some())
            .field("context_menu_open", &self.win.context_menu.is_some())
            .field("live_drag_active", &self.win.live_drag.is_some())
            .field("font_size", &self.win.terminal_font.saved.choice.size())
            .finish_non_exhaustive()
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.win.focus_handle.clone()
    }
}

impl WorkspaceView {
    /// Makes a window of the process's [`AppModel`]; the first one also starts the model, and
    /// with it the connection to `termothd`.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        // Forward root focus back down to the active `TerminalCanvas` whenever no modal or inline
        // editor owns keyboard input, and restore focus automatically if a focused pane unmounts
        // or the window regains OS activation so the active terminal cursor stays solid.
        let focus_sub = cx.on_focus(&focus_handle, window, |this, window, cx| {
            if !this.has_modal_or_inline_focus()
                && matches!(this.win.control_plane.surface_mode, SurfaceMode::Terminal)
                && this
                    .tree(cx)
                    .active_pane()
                    .is_some_and(|id| this.shared.read(cx).panes.contains_key(&id))
            {
                this.focus_active_canvas(window, cx);
            }
        });
        let focus_lost_sub = cx.on_focus_lost(window, |this, window, cx| {
            if window.is_window_active() {
                this.sync_focus(window, cx);
            }
        });
        let window_activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            this.win
                .enter_repeat_guard
                .release_may_be_lost(Instant::now());
            this.win.decision_key.release_may_be_lost(Instant::now());
            this.refresh_notification_choice(cx);
            let key = this.win.key;
            this.shared.update(cx, |shared, _| {
                shared
                    .notifications
                    .set_active(key, window.is_window_active());
            });
            if window.is_window_active() {
                this.app
                    .model
                    .update(cx, |model, _| model.window_activated(key));
                // The question card moves here from the window it was in.
                if this.app.model.read(cx).windows().len() > 1 {
                    cx.refresh_windows();
                }
                this.sync_focus(window, cx);
                this.look_for_update_changes(cx);
                this.recheck_notification_refusal(cx);
                this.refresh_system_motion(cx);
            } else {
                this.end_panel_drag(window, cx);
            }
            this.unsee_mthop_notice(window, cx);
            cx.notify();
        });

        // Runs on every change, drawn or not, so the exact command goes as soon as its card does.
        let exact_view_sub = cx.observe_self(|this, cx| {
            this.sync_exact_command(cx);
            this.keep_place(cx);
            this.publish_choices(cx);
        });

        // Quitting does not always drop the view, so the saver is finished here too.
        let app_quit_sub = cx.on_app_quit(|this, cx| {
            this.save_before_quit(cx);
            let taken_back = this.take_back_notifications(cx);
            async move {
                for dismissed in taken_back {
                    dismissed.await;
                }
            }
        });
        // With its window closed the view is gone before the app quits.
        cx.on_release(|this, cx| {
            let key = this.win.key;
            this.shared.update(cx, |shared, _| shared.leave_window(key));
            this.close_unused_shells(cx);
            this.save_waiting(cx);
            // After the save, which reads the tree that goes with the window.
            this.app
                .model
                .update(cx, |model, _| model.close_window(key));
            // The saver goes on for the other windows; after the last one the app quits.
            if this.app.model.read(cx).windows().is_empty()
                && let Some(saver) = this.ui_state_saver.as_deref()
            {
                saver.finish();
            }
            this.drop_window_notifications(cx);
        })
        .detach();
        // Looked for at once, so that Settings rarely opens without the shells.
        cx.defer_in(window, |this, _, cx| this.find_shells(cx));
        cx.defer_in(window, Self::attach_notifications);

        Self::quit_on_window_close(window, cx);

        let model = AppModel::shared(cx);
        cx.subscribe_in(&model, window, Self::on_model_event)
            .detach();
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let address = WindowAddress {
            handle: window.window_handle(),
            view: cx.weak_entity(),
        };
        let (key, shared) = model.update(cx, |model, cx| {
            (model.open_window(address), model.shared_state(cx))
        });
        shared.update(cx, |shared, _| shared.join_window(key));
        let saved_window = model.read(cx).opened().front_window().cloned();
        let place = WindowPlace::watch(saved_window.as_ref(), window, cx);
        let app = model.read(cx);
        let (git, git_snapshots) = (app.git(), app.git_snapshots());
        let (monitor, monitor_state) = (app.monitor(), app.monitor_state());
        let (ui_state_saver, choices) = (app.saver(), app.choices().clone());
        let (redactor, ids) = (app.redactor(), app.ids());

        let reduced_motion = Motion::new(choices.reduced_motion, cx);

        let pid_poll_task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(PID_POLL_INTERVAL).await;
                let keep_alive = this.update(cx, |view, cx| {
                    view.refresh_notification_choice(cx);
                    // Once for the app, not once for each window.
                    let windows = view.app.model.read(cx).windows();
                    if windows.receives(view.win.key, Audience::First) {
                        view.shared
                            .update(cx, |shared, _| shared.notifications.hold_front());
                        view.sync_notifications(cx);
                    }
                    view.retry_unsaved_settings(cx);
                    if matches!(
                        view.shared.read(cx).daemon_state,
                        DaemonConnectionState::Connected
                    ) {
                        let unsaved = view
                            .ui_state_saver
                            .as_deref()
                            .is_some_and(UiStateSaver::awaits_write);
                        view.poll_recall(unsaved, cx);
                        let (key, hidden) = (view.win.key, view.win.resume.is_hidden());
                        if view.shared.update(cx, |shared, _| {
                            shared
                                .control_plane
                                .poll_tick(key, hidden)
                                .is_some_and(|all_hidden| shared.resume.poll_is_due(all_hidden))
                        }) {
                            view.shared.read(cx).daemon.list_mthop_peers();
                        }
                    }
                });
                if keep_alive.is_err() {
                    break;
                }
            }
        });

        let mut view = Self {
            app: AppLink::new(model, choices.clone()),
            git,
            git_snapshots,
            monitor,
            monitor_state,
            ui_state_saver,
            redactor,
            ids,
            shared,
            win: WindowState {
                key,
                focus_handle,
                control_plane: ControlPlaneView::for_window(key),
                canvases: HashMap::new(),
                daemon_restart_dialog: None,
                notices: FooterNotices::default(),
                hook_inspector: HookInspectorState::default(),
                hook_labels_key: 0,
                asks_hub_generation: 0,
                asks_hub_deny: DenyField::default(),
                asks_hub_scroll_handle: ScrollHandle::default(),
                asks_hub_action_guard_until: None,
                agent_roster_scroll_handle: ScrollHandle::default(),
                agent_stream_scroll_handle: ScrollHandle::default(),
                agents_page: AgentsPage::default(),
                agents_page_from: None,
                agent_view_expanded_ask_id: None,
                exact_view: ExactViewState::default(),
                expanded_timeline_events: BTreeSet::new(),
                agent_composer_focused: false,
                agent_peer_filter: FindState::default(),
                agent_peer_filter_focused: false,
                agent_offline_peers_expanded: false,
                agent_peer_cursor: None,
                agent_peer_cursor_view: PeerCursorView::default(),
                peer_list_area: PeerListArea::default(),
                confirmation_scroll: ScrollHandle::default(),
                resume: ResumeView::watch(window, cx),
                mthop_notice: MthopNotice::default(),
                quota: quota::QuotaSheet::default(),
                peer_forget: PeerForget::default(),
                question_dismiss: dismiss::QuestionDismiss::default(),
                workspace_close: None,
                workspace_close_check: None,
                peer_notice: None,
                resumed_behind: None,
                peer_press: None,
                peer_cursor_aim: None,
                presses: 0,
                keyless_pane: None,
                swallow_repeat_clicks: false,
                enter_repeat_guard: EnterRepeatGuard::default(),
                decision_key: EnterRepeatGuard::default(),
                arrow_down: ArrowDown::default(),
                command_down: false,
                sidebar_scroll: ScrollHandle::new(),
                sidebar_reveal: None,
                agent_composer_draft: String::new(),
                agent_drafts: Default::default(),
                agent_row_cursor: None,
                agent_row_view: PeerCursorView::default(),
                agent_page_listed: false,
                agent_composer_target: None,
                agent_composer_notice: None,
                settings: SettingsScreen::default(),
                copied_command: None,
                _copy_reset_task: None,
                monitor_modal_open: false,
                monitor_modal_generation: 0,
                panels: PanelResize::new(choices.panels),
                forget_age: SavedForgetAge::new(choices.forget_age),
                reduced_motion,
                ask_before_closing: SavedSwitch::new(choices.ask_before_closing),
                terminal_font: TerminalFont::new(choices.terminal_font, cx),
                new_terminals: NewTerminals::new(choices.new_terminals),
                pastes: Pastes::new(choices.paste_warning),
                copy_on_select: crate::state_persist::SavedSwitch::new(choices.copy_on_select),
                clipboard_write: crate::state_persist::SavedSwitch::new(choices.clipboard_write),
                update: UpdateFlow::default(),
                hovered_sidebar_project: None,
                hovered_sidebar_tab: None,
                sidebar_open: saved_window.and_then(|saved| saved.sidebar_open) != Some(false),
                place,
                was_fullscreen: window.is_fullscreen() || window.is_simple_fullscreen(),
                palette: PaletteState::default(),
                find_bar: FindState::default(),
                find_search: find::FindSearch::for_window(key),
                inline_rename: None,
                context_menu: None,
                live_drag: None,
                last_drag_end: None,
                sidebar_clicks: Rc::default(),
                pressed_while_moving: false,
                section_motion: HashMap::new(),
                settings_motion: SectionMotion::new(false),
                _focus_sub: focus_sub,
                _focus_lost_sub: focus_lost_sub,
                _window_activation_sub: window_activation_sub,
                _exact_view_sub: exact_view_sub,
                _app_quit_sub: app_quit_sub,
                _pid_poll_task: pid_poll_task,
            },
        };
        view.join_model(cx);
        view.keep_place(cx);
        view
    }

    /// An empty layout still waiting for its panes must not replace the saved one.
    fn layout_pending(&self, cx: &App) -> bool {
        !self.shared.read(cx).persisted_hydrated && self.no_workspaces(cx)
    }

    /// Saves a change nobody made by hand.
    fn autosave_layout(&self, cx: &App) {
        if !self.shared.read(cx).hold_autosave.get() {
            self.schedule_ui_state_save(cx);
        }
    }

    /// Saves a change the person made.
    fn schedule_ui_state_save(&self, cx: &App) {
        let shared = self.shared.read(cx);
        shared.hold_autosave.set(false);
        let Some(saver) = self.ui_state_saver.as_deref() else {
            return;
        };
        if shared.leaving || self.layout_pending(cx) || shared.resume.hold_save() {
            return;
        }
        if let Some(snapshot) = self.layout_snapshot(cx) {
            saver.schedule(snapshot);
        }
    }

    /// Saves one preference. `true` when only this window holds it.
    fn save_choice(&self, choice: Choice, value: &impl serde::Serialize) -> bool {
        self.ui_state_saver
            .as_deref()
            .is_none_or(|saver| !saver.save_choice(choice, value))
    }

    const fn is_approval_surface_visible(&self) -> bool {
        self.win.control_plane.asks_hub.open
            || matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
    }

    fn blur_agent_composer(&mut self) -> bool {
        let changed = self.win.agent_composer_focused
            || self.win.agent_composer_notice.is_some()
            || self.win.agent_peer_filter_focused;
        self.win.agent_composer_focused = false;
        self.win.agent_peer_filter_focused = false;
        self.win.agent_composer_notice = None;
        changed
    }

    fn clear_agent_composer(&mut self) {
        self.win.agent_composer_focused = false;
        self.win.agent_composer_draft.clear();
        self.win.agent_composer_target = None;
        self.win.agent_composer_notice = None;
    }

    /// A reconnect keeps the draft on its terminal while the same daemon still has it. One
    /// written for a terminal that is gone goes with it, so that no other receives it.
    fn carry_agent_composer_draft(
        &mut self,
        pinned: Option<PaneId>,
        same_daemon: bool,
        live: &HashSet<PaneId>,
        cx: &mut App,
    ) {
        self.blur_agent_composer();
        self.win.agent_composer_target =
            carried_draft_target(pinned, same_daemon, live).filter(|target| {
                !self.win.agent_composer_draft.is_empty()
                    && self.edit_tree(cx, |tree| tree.select_pane(*target)).is_ok()
            });
        if pinned.is_some() && self.win.agent_composer_target.is_none() {
            self.win.agent_composer_draft.clear();
        }
    }

    fn reconcile_agent_composer_target(&mut self, cx: &App) {
        // Nothing can be sent until a daemon answers, which decides where the draft goes.
        if !matches!(
            self.shared.read(cx).daemon_state,
            DaemonConnectionState::Connected
        ) {
            return;
        }
        if let Some(page) = self.agent_page_pane(cx) {
            self.move_agent_draft(Some(page));
        }
        let pinned = self.win.agent_composer_target;
        let lives = pinned.is_some_and(|pane| self.tree(cx).contains_pane(pane));
        let resolved = self.resolve_agent_composer_target_pane(cx);
        match draft_target(pinned, resolved, lives) {
            DraftTarget::Pinned(None) if pinned.is_some() => self.clear_agent_composer(),
            DraftTarget::Pinned(Some(_)) => {}
            // The box goes where the person went; each terminal's text waits for it.
            DraftTarget::Pinned(None) | DraftTarget::MovedAway => {
                let shown = self.win.control_plane.surface_mode == SurfaceMode::AgentView;
                self.move_agent_draft(resolved.filter(|_| shown));
            }
        }
    }

    fn reset_peer_list_state(&mut self) {
        self.win.agent_peer_filter_focused = false;
        self.win.agent_peer_cursor = None;
    }

    fn leave_agent_view_surface(&mut self, cx: &mut App) {
        self.clear_agent_composer();
        self.reset_peer_list_state();
        self.win.quota.close_sheet();
        self.win.agent_view_expanded_ask_id = None;
        self.win
            .control_plane
            .set_surface_mode(SurfaceMode::Terminal);
        if !self.is_approval_surface_visible() {
            self.win.asks_hub_action_guard_until = None;
        }
        self.sync_control_plane_active(cx);
    }

    fn cleanup_closed_pane_control_plane(&mut self, pane_id: PaneId, cx: &mut App) {
        let before = self
            .shared
            .update(cx, |shared, _| shared.forget_pane(pane_id));
        self.after_pane_forgotten(pane_id, &before, cx);
        self.tell_asks_changed(before, cx);
    }

    /// The window's part of a terminal that is gone; `before` is the order of the blocking asks
    /// while it was there.
    fn after_pane_forgotten(&mut self, pane_id: PaneId, before: &[String], cx: &App) {
        // A restarted terminal is still in the tree here, so the reconcile cannot tell. Its
        // draft waits for the composer to be focused again; a closed one's is gone.
        if self.tree(cx).contains_pane(pane_id) {
            if self.win.agent_composer_target == Some(pane_id) {
                self.move_agent_draft(None);
            }
        } else {
            self.win.agent_drafts.forget(pane_id);
            if self.win.agent_composer_target == Some(pane_id) {
                self.clear_agent_composer();
            }
        }
        if self
            .win
            .control_plane
            .pane_gone(&self.shared.read(cx).control_plane, pane_id)
        {
            self.win.expanded_timeline_events.clear();
        } else {
            self.prune_expanded_timeline_events(cx);
        }
        self.reconcile_agent_composer_target(cx);
        self.prune_agent_view_expanded_ask(cx);
        self.arm_asks_hub_action_guard_if_shifted(Some(before), cx);
        let _ = self.sync_asks_hub_deny_reason_editing(cx);
    }

    fn sanitize_path(&self, raw: &str, cx: &App) -> String {
        format_display_path(
            self.redactor.as_deref(),
            raw,
            self.shared.read(cx).home_dir.as_deref(),
            DEFAULT_MAX_DISPLAY_CHARS,
        )
    }

    fn sanitized_tab_fallback_title(&self, path: &Path, cx: &App) -> String {
        let shared = self.shared.read(cx);
        shared.sanitize(&default_tab_fallback_title(
            path,
            shared.home_dir.as_deref(),
        ))
    }

    fn sanitize_git_snapshot(&self, snapshot: &RepoSnapshot, cx: &App) -> SanitizedGitSummary {
        let shared = self.shared.read(cx);
        let head_label = SharedString::from(shared.sanitize(&format_head_ref(&snapshot.head_ref)));
        let worktree_tag = match &snapshot.worktree_kind {
            WorktreeKind::Main => None,
            WorktreeKind::Linked { name } => {
                Some(SharedString::from(format!("wt:{}", shared.sanitize(name))))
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
        watch_path(self.git.as_deref(), path);
    }

    fn git_snapshot_for_path(&self, path: &Path, cx: &App) -> Option<SanitizedGitSummary> {
        self.git_snapshots
            .borrow()
            .lookup(path)
            .map(|snap| self.sanitize_git_snapshot(snap, cx))
    }

    fn has_modal_or_inline_focus(&self) -> bool {
        self.win.inline_rename.is_some() || self.has_overlay() || self.win.find_bar.open
    }

    /// A menu or modal layered over the chrome.
    fn has_overlay(&self) -> bool {
        self.overlays().contains(&true)
    }

    /// Each menu or modal, whether it is open. A new one goes here: it then takes the focus
    /// from the terminal, and a held key that closes it stops there.
    fn overlays(&self) -> [bool; 12] {
        [
            self.win.context_menu.is_some(),
            self.win.palette.open,
            self.win.monitor_modal_open,
            self.win.control_plane.asks_hub.open,
            self.win.control_plane.settings_shown,
            self.win.control_plane.inspector_open,
            self.win.daemon_restart_dialog.is_some(),
            self.win.peer_forget.dialog.is_some(),
            self.win.update.dialog_open(),
            self.win.quota.sheet_open(),
            self.win.workspace_close.is_some(),
            self.win.pastes.dialog.is_some(),
        ]
    }

    /// Everything a key can close or answer: the overlays and what is not one of them.
    fn open_to_keys(&self) -> impl Iterator<Item = bool> + use<> {
        self.overlays().into_iter().chain([
            self.win.inline_rename.is_some(),
            self.win.find_bar.open,
            self.win.live_drag.is_some(),
            // Over the asks list, and in it.
            self.dismiss_dialog_open(),
            self.win.asks_hub_deny.editing().is_some(),
            // What `Escape` clears in the Agent View, one at a time.
            self.win.agent_peer_cursor.is_some(),
            !self.win.agent_peer_filter.query.is_empty(),
            self.win.agent_peer_filter_focused,
            // And a terminal's page, its opened card, the row cursor and the message box.
            matches!(self.win.agents_page, AgentsPage::Agent(_)),
            self.win.agent_view_expanded_ask_id.is_some(),
            self.win.agent_row_cursor.is_some(),
            self.win.agent_composer_focused,
        ])
    }

    /// Whether a dialog stays open for an answer still to come. What is not a key press and
    /// can remove it runs inside `watch_awaited_dialog`.
    fn awaits_answer(&self) -> bool {
        (self.win.workspace_close.is_some() && self.win.workspace_close_check.is_some())
            || self.win.quota.awaits_answer()
    }

    /// Runs `change`, and notes a dialog that awaited an answer and that it removed, as a
    /// press may still be on its way to it.
    fn watch_awaited_dialog(&mut self, change: impl FnOnce(&mut Self)) {
        let awaited = self.awaits_answer();
        change(self);
        self.note_dialog_gone(awaited);
    }

    /// The other half of [`Self::watch_awaited_dialog`], with what was `awaited` before.
    fn note_dialog_gone(&mut self, awaited: bool) {
        if awaited && self.win.workspace_close.is_none() && !self.win.quota.sheet_open() {
            self.win.enter_repeat_guard.closed_on_answer(Instant::now());
        }
    }

    fn focus_active_canvas(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane_id) = self.tree(cx).active_pane()
            && self.win.keyless_pane != Some(pane_id)
            && let Some(entry) = self.shared.read(cx).panes.get(&pane_id)
        {
            let handle = entry.canvas.read(cx).focus_handle();
            window.focus(&handle, cx);
        } else {
            window.focus(&self.win.focus_handle, cx);
        }
    }

    fn sync_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_or_inline_focus()
            || matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
        {
            window.focus(&self.win.focus_handle, cx);
        } else {
            self.focus_active_canvas(window, cx);
        }
    }

    fn close_transient_overlays(&mut self, cx: &mut Context<Self>) {
        self.win.context_menu = None;
        self.win.quota.close_sheet();
        self.win.palette.close();
        self.win.daemon_restart_dialog = None;
        self.win.peer_forget.dialog = None;
        self.win.workspace_close = None;
        self.win.workspace_close_check = None;
        self.win.update.close_dialog();
        self.win.pastes.dialog = None;
        self.win.monitor_modal_open = false;
        self.win.inline_rename = None;
        // A list of Settings floats above everything else.
        self.show_list(None, cx);
        self.blur_agent_composer();
        if self.win.find_bar.open {
            self.end_find(cx);
        }
        self.win.question_dismiss.close_dialog();
        if self.win.control_plane.asks_hub.open {
            self.cancel_asks_hub_deny_reason_editing();
            self.win.control_plane.close_asks_hub();
            if !self.is_approval_surface_visible() {
                self.win.asks_hub_action_guard_until = None;
            }
        }
        self.release_hook_inspector(cx);
        self.sync_control_plane_active(cx);
    }

    fn pane_badge(&self, pane_id: PaneId, cx: &App) -> SessionBadgeKind {
        let entry = self.shared.read(cx).panes.get(&pane_id);
        let osc_title = entry.and_then(|e| e.title.as_deref());
        let proc_name = self.monitor_state.foreground_process(pane_id);
        detect_session_badge(osc_title, proc_name)
    }

    fn tab_badge(&self, tab: &TabState, cx: &App) -> SessionBadgeKind {
        let active_badge = self.pane_badge(tab.active_pane, cx);
        if active_badge != SessionBadgeKind::Shell {
            return active_badge;
        }
        let mut best: Option<(usize, SessionBadgeKind)> = None;
        for pane_id in tab.root.pane_ids() {
            let badge = self.pane_badge(pane_id, cx);
            if badge == SessionBadgeKind::Shell {
                continue;
            }
            let rank = SessionBadgeKind::ALL
                .iter()
                .position(|&k| k == badge)
                .unwrap_or(usize::MAX);
            if best.is_none_or(|(cur, _)| rank < cur) {
                best = Some((rank, badge));
            }
        }
        best.map_or(SessionBadgeKind::Shell, |(_, badge)| badge)
    }

    fn pane_auto_display_title(&self, pane_id: PaneId, cx: &App) -> String {
        let shared = self.shared.read(cx);
        let entry = shared.panes.get(&pane_id);
        let osc = entry
            .and_then(|e| e.title.as_deref())
            .map(|raw| shared.sanitize(raw));
        let cwd = entry
            .and_then(|e| e.cwd.as_deref())
            .map(|raw| self.sanitize_path(raw, cx));
        let fallback = self
            .tree(cx)
            .projects()
            .iter()
            .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
            .map(|p| self.sanitized_tab_fallback_title(&p.root_path, cx))
            .unwrap_or_else(|| "Shell".to_owned());
        smart_session_title(
            self.resumed_name(pane_id, cx),
            osc.as_deref(),
            cwd.as_deref(),
            &fallback,
        )
    }

    fn pane_display_title(&self, pane_id: PaneId, cx: &App) -> String {
        if let Some(custom) = self
            .tree(cx)
            .pane_custom_title(pane_id)
            .map(|raw| self.shared.read(cx).sanitize(raw))
            .filter(|s| !s.trim().is_empty())
        {
            return smart_session_title(Some(&custom), None, None, "Shell");
        }
        self.pane_auto_display_title(pane_id, cx)
    }

    fn tab_auto_display_title(&self, tab: &TabState, project: &ProjectState, cx: &App) -> String {
        let shared = self.shared.read(cx);
        let entry = shared.panes.get(&tab.active_pane);
        let osc = entry
            .and_then(|e| e.title.as_deref())
            .map(|raw| shared.sanitize(raw));
        let cwd = entry
            .and_then(|e| e.cwd.as_deref())
            .map(|raw| self.sanitize_path(raw, cx));
        let fallback = if !tab.title.trim().is_empty() && tab.title.trim() != "/" {
            shared.sanitize(&tab.title)
        } else {
            self.sanitized_tab_fallback_title(&project.root_path, cx)
        };
        smart_session_title(
            self.resumed_name(tab.active_pane, cx),
            osc.as_deref(),
            cwd.as_deref(),
            &fallback,
        )
    }

    fn tab_display_title(&self, tab: &TabState, project: &ProjectState, cx: &App) -> String {
        if let Some(custom) = tab
            .custom_title
            .as_deref()
            .map(|raw| self.shared.read(cx).sanitize(raw))
            .filter(|s| !s.trim().is_empty())
        {
            return smart_session_title(Some(&custom), None, None, "Shell");
        }
        self.tab_auto_display_title(tab, project, cx)
    }

    fn pane_cwd_or_project(&self, pane_id: PaneId, project: &ProjectState, cx: &App) -> PathBuf {
        if let Some(cwd) = self
            .shared
            .read(cx)
            .panes
            .get(&pane_id)
            .and_then(|e| e.cwd.as_deref())
            .and_then(sanitize_local_cwd)
        {
            return cwd;
        }
        project.root_path.clone()
    }

    fn start_inline_rename(
        &mut self,
        target: RenameTarget,
        surface: RenameSurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.redactor.is_none() {
            return;
        }
        self.close_transient_overlays(cx);
        // A pane header is not on screen under Settings.
        if surface == RenameSurface::PaneHeader {
            self.leave_settings(window, cx);
        }
        let (initial, placeholder) = match target {
            RenameTarget::Workspace(project_id) => {
                let current = self
                    .tree(cx)
                    .projects()
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| self.shared.read(cx).sanitize(&p.name))
                    .unwrap_or_default();
                (current.clone(), current)
            }
            RenameTarget::Tab(tab_id) => self
                .tree(cx)
                .projects()
                .iter()
                .find_map(|project| {
                    project.tabs.iter().find(|t| t.id == tab_id).map(|tab| {
                        let custom = tab
                            .custom_title
                            .as_deref()
                            .map(|raw| self.shared.read(cx).sanitize(raw));
                        let auto_title = self.tab_auto_display_title(tab, project, cx);
                        resolve_inline_rename_seed(custom.as_deref(), &auto_title)
                    })
                })
                .unwrap_or_default(),
            RenameTarget::Pane(pane_id) => {
                let custom = self
                    .tree(cx)
                    .pane_custom_title(pane_id)
                    .map(|raw| self.shared.read(cx).sanitize(raw));
                let auto_title = self.pane_auto_display_title(pane_id, cx);
                resolve_inline_rename_seed(custom.as_deref(), &auto_title)
            }
        };
        self.win.inline_rename = Some(InlineRenameState::start(
            target,
            surface,
            &initial,
            &placeholder,
        ));
        self.sync_focus(window, cx);
    }

    fn commit_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.win.inline_rename.take() else {
            return;
        };
        if self.redactor.is_none() {
            self.sync_focus(window, cx);
            return;
        }
        let sanitized = state
            .trimmed_draft()
            .map(|draft| self.shared.read(cx).sanitize(&draft))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        match state.target {
            RenameTarget::Workspace(project_id) => {
                if let Some(name) = sanitized {
                    let prev_name = self
                        .tree(cx)
                        .projects()
                        .iter()
                        .find(|p| p.id == project_id)
                        .map(|p| p.name.clone());
                    if self
                        .edit_tree(cx, |tree| tree.rename_project(project_id, name))
                        .is_ok()
                    {
                        let tree = self.tree(cx);
                        let next_name = tree
                            .projects()
                            .iter()
                            .find(|p| p.id == project_id)
                            .map(|p| p.name.as_str());
                        if prev_name.as_deref() != next_name {
                            self.schedule_ui_state_save(cx);
                        }
                    }
                }
            }
            RenameTarget::Tab(tab_id) => {
                let prev_title = self
                    .tree(cx)
                    .projects()
                    .iter()
                    .flat_map(|p| p.tabs.iter())
                    .find(|t| t.id == tab_id)
                    .and_then(|t| t.custom_title.clone());
                if self
                    .edit_tree(cx, |tree| tree.rename_tab(tab_id, sanitized))
                    .is_ok()
                {
                    let tree = self.tree(cx);
                    let next_title = tree
                        .projects()
                        .iter()
                        .flat_map(|p| p.tabs.iter())
                        .find(|t| t.id == tab_id)
                        .and_then(|t| t.custom_title.as_deref());
                    if prev_title.as_deref() != next_title {
                        self.schedule_ui_state_save(cx);
                    }
                }
            }
            RenameTarget::Pane(pane_id) => {
                let prev_title = self.tree(cx).pane_custom_title(pane_id).map(str::to_owned);
                if self
                    .edit_tree(cx, |tree| tree.rename_pane(pane_id, sanitized))
                    .is_ok()
                    && prev_title.as_deref() != self.tree(cx).pane_custom_title(pane_id)
                {
                    self.schedule_ui_state_save(cx);
                }
            }
        }
        self.sync_focus(window, cx);
    }

    fn cancel_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.inline_rename = None;
        self.sync_focus(window, cx);
    }

    fn dismiss_inline_rename_if_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.win.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
            cx.notify();
        }
    }

    fn cancel_or_commit_rename_before_close(
        &mut self,
        closing_project: Option<ProjectId>,
        closing_tab: Option<TabId>,
        closing_pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rename) = self.win.inline_rename.as_ref() else {
            return;
        };
        let targets_closing = match rename.target {
            RenameTarget::Workspace(pid) => closing_project == Some(pid),
            RenameTarget::Tab(tid) => {
                closing_tab == Some(tid)
                    || closing_project.is_some_and(|pid| {
                        self.tree(cx)
                            .projects()
                            .iter()
                            .find(|p| p.id == pid)
                            .is_some_and(|p| p.tabs.iter().any(|t| t.id == tid))
                    })
                    || closing_pane.is_some_and(|pane_id| {
                        self.tree(cx)
                            .projects()
                            .iter()
                            .flat_map(|p| p.tabs.iter())
                            .find(|t| t.id == tid)
                            .is_some_and(|t| t.root.contains_pane(pane_id) && t.pane_count() <= 1)
                    })
            }
            RenameTarget::Pane(pane_id) => {
                closing_pane == Some(pane_id)
                    || closing_tab.is_some_and(|tid| {
                        self.tree(cx)
                            .projects()
                            .iter()
                            .flat_map(|p| p.tabs.iter())
                            .find(|t| t.id == tid)
                            .is_some_and(|t| t.root.contains_pane(pane_id))
                    })
                    || closing_project.is_some_and(|pid| {
                        self.tree(cx)
                            .projects()
                            .iter()
                            .find(|p| p.id == pid)
                            .is_some_and(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
                    })
            }
        };
        if targets_closing {
            self.win.inline_rename = None;
        } else {
            self.commit_inline_rename(window, cx);
        }
    }

    fn prune_stale_overlays(&mut self, cx: &App) {
        self.prune_workspace_close(cx);
        if let Some(rename) = self.win.inline_rename.as_ref() {
            let valid = match (rename.target, rename.surface) {
                (RenameTarget::Workspace(pid), RenameSurface::Sidebar) => {
                    self.win.sidebar_open && self.tree(cx).projects().iter().any(|p| p.id == pid)
                }
                (RenameTarget::Workspace(_), _) => false,
                (RenameTarget::Tab(tid), RenameSurface::Sidebar) => {
                    self.win.sidebar_open
                        && self
                            .tree(cx)
                            .projects()
                            .iter()
                            .any(|p| !p.collapsed && p.tabs.iter().any(|t| t.id == tid))
                }
                (RenameTarget::Tab(_), RenameSurface::PaneHeader) => false,
                (RenameTarget::Pane(pane_id), RenameSurface::Sidebar) => {
                    self.win.sidebar_open
                        && self.tree(cx).projects().iter().any(|p| {
                            !p.collapsed
                                && p.tabs
                                    .iter()
                                    .any(|t| t.pane_count() > 1 && t.root.contains_pane(pane_id))
                        })
                }
                (RenameTarget::Pane(pane_id), RenameSurface::PaneHeader) => {
                    self.tree(cx).active_tab().is_some_and(|t| {
                        t.root.contains_pane(pane_id)
                            && (t.pane_count() >= 2 || t.zoomed_pane == Some(pane_id))
                    })
                }
            };
            if !valid {
                self.win.inline_rename = None;
            }
        }

        if let Some(menu) = self.win.context_menu.as_ref() {
            let valid = match menu.kind {
                ContextMenuKind::Workspace { project_id, .. } => {
                    self.tree(cx).projects().iter().any(|p| p.id == project_id)
                }
                ContextMenuKind::Notices => true,
                ContextMenuKind::Tab {
                    project_id, tab_id, ..
                } => self
                    .tree(cx)
                    .projects()
                    .iter()
                    .any(|p| p.id == project_id && p.tabs.iter().any(|t| t.id == tab_id)),
                ContextMenuKind::Pane {
                    tab_id, pane_id, ..
                }
                | ContextMenuKind::Terminal {
                    tab_id, pane_id, ..
                } => self
                    .tree(cx)
                    .projects()
                    .iter()
                    .flat_map(|p| p.tabs.iter())
                    .any(|t| t.id == tab_id && t.root.contains_pane(pane_id)),
            };
            if !valid {
                self.win.context_menu = None;
            }
        }
    }

    fn start_live_drag(&mut self, kind: LiveDragKind, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        // A drag from the second press of a name double-click undoes the first click's toggle,
        // before the snapshot a cancelled drag returns to.
        if let (_, Some((project_id, true))) = self.win.sidebar_clicks.get().release()
            && self
                .edit_tree(cx, |tree| tree.toggle_project_collapsed(project_id))
                .is_ok()
        {
            self.schedule_ui_state_save(cx);
        }
        self.forget_sidebar_clicks();
        self.win.live_drag = Some(LiveDragState {
            kind,
            pre_drag_workspace: self.tree(cx).as_ref().clone(),
            last_pointer_y: None,
            mutated: false,
        });
    }

    fn forget_sidebar_clicks(&self) {
        self.win
            .sidebar_clicks
            .set(self.win.sidebar_clicks.get().forget());
    }

    fn is_post_drop_click_suppressed(&self) -> bool {
        should_suppress_post_drop_click(self.win.last_drag_end, Instant::now())
    }

    /// A click aimed at a sliding row can hit its neighbour, whether the rows were moving at the
    /// press or are moving at the release.
    fn is_row_target_unsettled(&self) -> bool {
        self.win.pressed_while_moving || self.is_accordion_animating()
    }

    /// Rows slide while a section or the Settings row opens or closes.
    fn is_accordion_animating(&self) -> bool {
        let now = Instant::now();
        self.win.section_motion.values().any(|m| m.is_running(now))
            || self.win.settings_motion.is_running(now)
    }

    /// Records section open/close changes, whatever caused them, before the sidebar renders.
    fn sync_section_motion(&mut self, animate: bool, cx: &App) {
        let now = Instant::now();
        let settings_open = self.win.control_plane.settings_open;
        self.win
            .settings_motion
            .observe(settings_open, animate, now);
        let tree = self.tree(cx);
        let projects = tree.projects();
        self.win
            .section_motion
            .retain(|id, _| projects.iter().any(|p| p.id == *id));
        if let Some(ClickTarget::WorkspaceName(id)) = self.win.sidebar_clicks.get().origin()
            && !projects.iter().any(|p| p.id == id)
        {
            self.win
                .sidebar_clicks
                .set(self.win.sidebar_clicks.get().forget());
        }
        for project in projects {
            let open = !project.collapsed;
            self.win
                .section_motion
                .entry(project.id)
                .or_insert_with(|| SectionMotion::new(open))
                .observe(open, animate, now);
        }
    }

    fn ensure_live_drag(&mut self, kind: LiveDragKind, cx: &mut Context<Self>) {
        if self.win.live_drag.is_none() {
            self.start_live_drag(kind, cx);
        }
    }

    fn locate_tab(&self, tab_id: TabId, cx: &App) -> Option<(ProjectId, usize, bool)> {
        for project in self.tree(cx).projects() {
            if let Some((idx, tab)) = project
                .tabs
                .iter()
                .enumerate()
                .find(|(_, tab)| tab.id == tab_id)
            {
                return Some((project.id, idx, tab.pinned));
            }
        }
        None
    }

    fn clamp_tab_destination(
        &self,
        tab_id: TabId,
        tab_pinned: bool,
        target_project_id: ProjectId,
        raw_index: usize,
        cx: &App,
    ) -> Option<usize> {
        let tree = self.tree(cx);
        let project = tree.projects().iter().find(|p| p.id == target_project_id)?;
        let already_in_target = project.tabs.iter().any(|t| t.id == tab_id);
        let post_len = if already_in_target {
            project.tabs.len().saturating_sub(1)
        } else {
            project.tabs.len()
        };
        let pinned_other = project
            .tabs
            .iter()
            .filter(|t| t.id != tab_id && t.pinned)
            .count();
        if tab_pinned {
            Some(raw_index.min(pinned_other))
        } else {
            Some(raw_index.clamp(pinned_other, post_len))
        }
    }

    fn handle_live_workspace_drag_move(
        &mut self,
        mv: SidebarWorkspaceDragMove,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ensure_live_drag(LiveDragKind::Workspace(mv.dragged_project_id), cx);
        let current_idx = self
            .tree(cx)
            .projects()
            .iter()
            .position(|p| p.id == mv.dragged_project_id);
        let last_y = self.win.live_drag.as_ref().and_then(|d| d.last_pointer_y);
        if let Some(drag) = self.win.live_drag.as_mut() {
            drag.last_pointer_y = Some(mv.pointer_y);
        }
        let Some(dest_idx) = compute_live_reorder_target(
            current_idx,
            mv.target_index,
            mv.pointer_y,
            last_y,
            mv.bounds_top,
            mv.bounds_height,
        ) else {
            return false;
        };
        if current_idx == Some(dest_idx) {
            return false;
        }
        if self
            .edit_tree(cx, |tree| {
                tree.reorder_project(mv.dragged_project_id, dest_idx)
            })
            .is_ok()
        {
            if let Some(drag) = self.win.live_drag.as_mut() {
                drag.mutated = true;
            }
            return true;
        }
        false
    }

    fn handle_live_workspace_drag_to_end(
        &mut self,
        dragged_project_id: ProjectId,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ensure_live_drag(LiveDragKind::Workspace(dragged_project_id), cx);
        let last_slot = self.tree(cx).projects().len().saturating_sub(1);
        let current_idx = self
            .tree(cx)
            .projects()
            .iter()
            .position(|p| p.id == dragged_project_id);
        if current_idx.is_none_or(|idx| idx >= last_slot) {
            return false;
        }
        if self
            .edit_tree(cx, |tree| {
                tree.reorder_project(dragged_project_id, last_slot)
            })
            .is_ok()
        {
            if let Some(drag) = self.win.live_drag.as_mut() {
                drag.mutated = true;
            }
            return true;
        }
        false
    }

    fn handle_live_sidebar_tab_drag_move(
        &mut self,
        mv: SidebarTabDragMove,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ensure_live_drag(LiveDragKind::Tab(mv.dragged_tab_id), cx);
        let Some((cur_pid, cur_idx, tab_pinned)) = self.locate_tab(mv.dragged_tab_id, cx) else {
            return false;
        };
        let same_project_idx = if cur_pid == mv.target_project_id {
            Some(cur_idx)
        } else {
            None
        };
        let last_y = self.win.live_drag.as_ref().and_then(|d| d.last_pointer_y);
        if let Some(drag) = self.win.live_drag.as_mut() {
            drag.last_pointer_y = Some(mv.pointer_y);
        }
        let Some(raw_dest) = compute_live_reorder_target(
            same_project_idx,
            mv.target_index,
            mv.pointer_y,
            last_y,
            mv.bounds_top,
            mv.bounds_height,
        ) else {
            return false;
        };
        let Some(dest_idx) = self.clamp_tab_destination(
            mv.dragged_tab_id,
            tab_pinned,
            mv.target_project_id,
            raw_dest,
            cx,
        ) else {
            return false;
        };
        if cur_pid == mv.target_project_id && cur_idx == dest_idx {
            return false;
        }
        if self
            .edit_tree(cx, |tree| {
                tree.reorder_tab(mv.dragged_tab_id, mv.target_project_id, dest_idx)
            })
            .is_ok()
        {
            let _ = self.edit_tree(cx, |tree| {
                tree.set_project_collapsed(mv.target_project_id, false)
            });
            if let Some(drag) = self.win.live_drag.as_mut() {
                drag.mutated = true;
            }
            return true;
        }
        false
    }

    fn handle_live_sidebar_section_enter(
        &mut self,
        tab_id: TabId,
        target_project_id: ProjectId,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ensure_live_drag(LiveDragKind::Tab(tab_id), cx);
        let Some((cur_pid, _, tab_pinned)) = self.locate_tab(tab_id, cx) else {
            return false;
        };
        if cur_pid == target_project_id {
            return false;
        }
        let Some(dest_idx) =
            self.clamp_tab_destination(tab_id, tab_pinned, target_project_id, 0, cx)
        else {
            return false;
        };
        if self
            .edit_tree(cx, |tree| {
                tree.reorder_tab(tab_id, target_project_id, dest_idx)
            })
            .is_ok()
        {
            let _ = self.edit_tree(cx, |tree| {
                tree.set_project_collapsed(target_project_id, false)
            });
            if let Some(drag) = self.win.live_drag.as_mut() {
                drag.mutated = true;
            }
            return true;
        }
        false
    }

    fn finish_live_drag(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(drag) = self.win.live_drag.take() else {
            return;
        };
        self.win.last_drag_end = Some(Instant::now());
        if drag.mutated {
            self.evict_hidden_tab_images(window.as_deref_mut(), cx);
            self.resync_visible_kitty_images(cx);
            self.schedule_ui_state_save(cx);
        }
        if let Some(win) = window {
            self.sync_focus(win, cx);
        }
    }

    fn finish_live_drag_from_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.win.live_drag.take() else {
            return;
        };
        self.win.last_drag_end = Some(Instant::now());
        if drag.mutated {
            self.schedule_ui_state_save(cx);
            let view = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.evict_hidden_tab_images(Some(window), cx);
                    this.resync_visible_kitty_images(cx);
                    this.sync_focus(window, cx);
                    cx.notify();
                });
            });
        }
    }

    fn cancel_live_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.win.live_drag.take() else {
            return;
        };
        self.win.last_drag_end = Some(Instant::now());
        cx.stop_active_drag(window);
        if drag.mutated {
            // Non-destructive rollback: restore project order, collapsed flags, and surviving tab
            // placement without replacing `self.workspace`, preserving async status/title updates
            // or spawned/exited panes that arrived mid-drag.
            let mut proj_dest_idx = 0usize;
            for saved_proj in drag.pre_drag_workspace.projects() {
                if self
                    .edit_tree(cx, |tree| {
                        tree.reorder_project(saved_proj.id, proj_dest_idx)
                    })
                    .is_ok()
                {
                    proj_dest_idx = proj_dest_idx.saturating_add(1);
                }
                let _ = self.edit_tree(cx, |tree| {
                    tree.set_project_collapsed(saved_proj.id, saved_proj.collapsed)
                });
                let mut tab_dest_idx = 0usize;
                for saved_tab in &saved_proj.tabs {
                    if self.tree(cx).contains_tab(saved_tab.id)
                        && self
                            .edit_tree(cx, |tree| {
                                tree.reorder_tab(saved_tab.id, saved_proj.id, tab_dest_idx)
                            })
                            .is_ok()
                    {
                        tab_dest_idx = tab_dest_idx.saturating_add(1);
                    }
                }
            }
            let fallback_active_project = self.tree(cx).active_project_id();
            for saved_proj in drag.pre_drag_workspace.projects() {
                let _ = self.edit_tree(cx, |tree| {
                    tree.select_tab(saved_proj.id, saved_proj.active_tab)
                });
            }
            let restored_active_project = drag
                .pre_drag_workspace
                .active_project_id()
                .filter(|&pid| self.edit_tree(cx, |tree| tree.select_project(pid)).is_ok());
            if restored_active_project.is_none()
                && let Some(fallback_pid) = fallback_active_project
            {
                let _ = self.edit_tree(cx, |tree| tree.select_project(fallback_pid));
            }
            self.reconcile_agent_composer_target(cx);
            self.evict_hidden_tab_images(Some(window), cx);
            self.resync_visible_kitty_images(cx);
            self.sync_focus(window, cx);
        }
    }

    fn save_panel_width(&mut self, panel: Panel) {
        let widths = self.win.panels.widths;
        let (choice, width) = match panel {
            Panel::Sidebar => (Choice::SidebarWidth, widths.sidebar_width),
            Panel::AgentRoster => (Choice::AgentRosterWidth, widths.agent_roster_width),
            Panel::SettingsNav => (Choice::SettingsNavWidth, widths.settings_nav_width),
        };
        if self.save_choice(choice, &width) {
            self.win.panels.keep_over_load();
        }
    }

    /// Saves the age chosen in Settings or in the open confirmation, which follows it.
    fn choose_forget_age(&mut self, age: ForgetAge) {
        if let Some(dialog) = self.win.peer_forget.dialog.as_mut()
            && dialog.age.is_some()
        {
            dialog.set_age(age);
            self.win
                .confirmation_scroll
                .set_offset(gpui::point(px(0.0), px(0.0)));
        }
        self.win.forget_age.age = age;
        if self.save_choice(Choice::ForgetAge, &age) {
            self.win.forget_age.keep_over_load();
        }
    }

    /// Ends a border drag that no button-up is going to end.
    fn end_panel_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.win.panels.dragged() {
            cx.stop_active_drag(window);
            if self.win.panels.finish() {
                self.save_panel_width(panel);
            }
        }
    }

    /// Logical pixels a panel shares with what is on its right, and its default width.
    fn panel_room(&self, panel: Panel, window: &Window, cx: &App) -> (f32, f32) {
        let sidebar_default = f32::from(cx.global::<TermothTheme>().geometry.sidebar_width);
        let window_width = f32::from(window.viewport_size().width);
        match panel {
            Panel::Sidebar => (sidebar_default, window_width),
            Panel::AgentRoster | Panel::SettingsNav => {
                let sidebar = if self.win.sidebar_open {
                    self.win
                        .panels
                        .widths
                        .shown(Panel::Sidebar, sidebar_default, window_width)
                } else {
                    0.0
                };
                let default = if panel == Panel::AgentRoster {
                    AGENT_ROSTER_WIDTH_PX
                } else {
                    SETTINGS_NAV_WIDTH_PX
                };
                (default, window_width - sidebar)
            }
        }
    }

    fn drag_panel(&mut self, panel: Panel, pointer: f32, window: &Window, cx: &mut Context<Self>) {
        let (default, room) = self.panel_room(panel, window, cx);
        let started = self.win.panels.dragged().is_none();
        if self.win.panels.drag_to(panel, pointer, default, room) {
            if started && panel == Panel::Sidebar {
                self.hold_resizes_while_sidebar_drags(cx);
            }
            cx.notify();
        }
    }

    /// Keeps the resize hold open for as long as the drag lasts, pauses included, so shells get
    /// one settled size after the release.
    fn hold_resizes_while_sidebar_drags(&self, cx: &mut Context<Self>) {
        self.shared
            .read(cx)
            .daemon
            .hold_resizes_for(SIDEBAR_TOGGLE_RESIZE_SETTLE);
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor()
                    .timer(SIDEBAR_TOGGLE_RESIZE_SETTLE / 2)
                    .await;
                let held = this.update(cx, |view, cx| {
                    let held =
                        view.win.panels.dragged() == Some(Panel::Sidebar) && cx.has_active_drag();
                    if held {
                        view.shared
                            .read(cx)
                            .daemon
                            .hold_resizes_for(SIDEBAR_TOGGLE_RESIZE_SETTLE);
                    }
                    held
                });
                if !held.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    fn set_sidebar_open(&mut self, open: bool, cx: &App) {
        if self.win.sidebar_open != open {
            self.shared
                .read(cx)
                .daemon
                .hold_resizes_for(SIDEBAR_TOGGLE_RESIZE_SETTLE);
            self.win.sidebar_open = open;
            self.forget_sidebar_clicks();
            if !open {
                self.win.hovered_sidebar_project = None;
                self.win.hovered_sidebar_tab = None;
            }
        }
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.win.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        // The panels move under the pointer.
        self.end_panel_drag(window, cx);
        self.set_sidebar_open(!self.win.sidebar_open, cx);
        self.sync_focus(window, cx);
    }

    fn toggle_collapse_workspace(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.win.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        if self
            .edit_tree(cx, |tree| tree.toggle_project_collapsed(project_id))
            .is_ok()
        {
            self.schedule_ui_state_save(cx);
        }
        self.sync_focus(window, cx);
    }

    fn switch_workspace(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_settings(window, cx);
        self.dismiss_inline_rename_if_active(window, cx);
        self.blur_agent_composer();
        let prev_pane = self.tree(cx).active_pane();
        let _ = self.edit_tree(cx, |tree| tree.select_project(project_id));
        self.reconcile_agent_composer_target(cx);
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        cx.notify();
    }

    fn click_workspace_header(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_post_drop_click_suppressed() {
            return;
        }
        let Some(empty) = self
            .tree(cx)
            .projects()
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| p.tabs.is_empty())
        else {
            return;
        };
        // With no tab row to click, the header is also how an empty workspace gets selected; and
        // from Settings it shows the workspace's terminal.
        let from_settings = self.win.control_plane.settings_shown;
        if empty || from_settings {
            self.switch_workspace(project_id, window, cx);
        }
        if from_settings {
            self.set_surface_mode(SurfaceMode::Terminal, window, cx);
        }
        let open_already = self
            .tree(cx)
            .projects()
            .iter()
            .any(|p| p.id == project_id && !p.collapsed);
        if from_settings && open_already {
            cx.notify();
            return;
        }
        self.toggle_collapse_workspace(project_id, window, cx);
        self.win
            .sidebar_clicks
            .set(self.win.sidebar_clicks.get().toggled(project_id));
        cx.notify();
    }

    fn double_click_workspace_name(
        &mut self,
        project_id: ProjectId,
        reverse_toggle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_post_drop_click_suppressed() {
            return;
        }
        if reverse_toggle {
            self.toggle_collapse_workspace(project_id, window, cx);
        }
        self.start_inline_rename(
            RenameTarget::Workspace(project_id),
            RenameSurface::Sidebar,
            window,
            cx,
        );
        cx.notify();
    }

    fn is_pane_pinned_single_tab(&self, pane_id: PaneId, cx: &App) -> bool {
        self.tree(cx)
            .projects()
            .iter()
            .flat_map(|p| p.tabs.iter())
            .find(|t| t.root.contains_pane(pane_id))
            .is_some_and(|t| t.pinned && t.pane_count() <= 1)
    }

    fn open_context_menu(
        &mut self,
        kind: ContextMenuKind,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_transient_overlays(cx);
        self.win.context_menu = Some(ContextMenuState { kind, position });
        self.sync_focus(window, cx);
    }

    fn dismiss_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.context_menu = None;
        self.sync_focus(window, cx);
    }

    fn toggle_monitor_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.win.monitor_modal_open {
            self.win.monitor_modal_open = false;
        } else {
            self.close_transient_overlays(cx);
            self.win.monitor_modal_open = true;
            self.win.monitor_modal_generation = self.win.monitor_modal_generation.wrapping_add(1);
            if matches!(
                self.shared.read(cx).daemon_state,
                DaemonConnectionState::Connected
            ) {
                self.shared.read(cx).daemon.list_pane_pids();
            }
            if let Some(monitor) = self.monitor.as_ref() {
                monitor.refresh_now();
            }
        }
        self.sync_focus(window, cx);
    }

    fn arm_approval_surface_mount_guard(&mut self, cx: &App) {
        if !self.is_approval_surface_visible() {
            self.win.asks_hub_action_guard_until = None;
            return;
        }
        if self.shared.read(cx).control_plane.blocking_ask_count() > 0 {
            let target = Instant::now() + ASKS_HUB_REORDER_ACTION_GUARD;
            let next = self
                .win
                .asks_hub_action_guard_until
                .map_or(target, |existing| existing.max(target));
            self.win.asks_hub_action_guard_until = Some(next);
        }
    }

    fn arm_asks_hub_action_guard_if_shifted(&mut self, before: Option<&[String]>, cx: &App) {
        if !self.is_approval_surface_visible() {
            return;
        }
        let Some(before) = before else {
            return;
        };
        let after = self.shared.read(cx).blocking_ask_order();
        if before != after.as_slice() {
            let target = Instant::now() + ASKS_HUB_REORDER_ACTION_GUARD;
            let next = self
                .win
                .asks_hub_action_guard_until
                .map_or(target, |existing| existing.max(target));
            self.win.asks_hub_action_guard_until = Some(next);
        }
    }

    fn toggle_agent_view_inspect_ask(&mut self, ask_id: &str, cx: &App) {
        if self.win.agent_view_expanded_ask_id.as_deref() == Some(ask_id) {
            self.win.agent_view_expanded_ask_id = None;
            return;
        }
        let valid = self
            .shared
            .read(cx)
            .control_plane
            .pending_asks
            .iter()
            .any(|ask| ask.ask_id == ask_id && is_ask_resolvable(ask));
        if valid {
            self.win.agent_view_expanded_ask_id = Some(ask_id.to_owned());
        }
    }

    fn prune_agent_view_expanded_ask(&mut self, cx: &App) {
        if let Some(expanded_id) = self.win.agent_view_expanded_ask_id.as_deref() {
            let still_valid = self
                .shared
                .read(cx)
                .control_plane
                .pending_asks
                .iter()
                .any(|ask| ask.ask_id == expanded_id && is_ask_resolvable(ask));
            if !still_valid {
                self.win.agent_view_expanded_ask_id = None;
            }
        }
    }

    /// Requests the exact command of the card now open, and drops any other.
    fn sync_exact_command(&mut self, cx: &App) {
        let shared = self.shared.read(cx);
        let target = self.win.control_plane.exact_target(
            &shared.control_plane,
            self.win.agent_view_expanded_ask_id.as_deref(),
        );
        if let Some(target) = self.win.exact_view.sync(target) {
            shared.daemon.request_exact_command(target);
        }
    }

    fn prune_expanded_timeline_events(&mut self, cx: &App) {
        self.win.expanded_timeline_events.retain(|id| {
            self.shared
                .read(cx)
                .control_plane
                .timeline
                .iter()
                .any(|ev| ev.event_id == *id)
        });
    }

    fn set_timeline_filter(&mut self, pane_id: Option<PaneId>, cx: &mut App) {
        let target = pane_id.filter(|pid| self.tree(cx).contains_pane(*pid));
        let win = &mut self.win.control_plane;
        if self.shared.update(cx, |shared, _| {
            win.set_timeline_filter_pane(&mut shared.control_plane, target)
        }) {
            self.win.expanded_timeline_events.clear();
            self.reconcile_agent_composer_target(cx);
            self.shared.read(cx).list_held_timeline();
        }
    }

    fn toggle_timeline_event_expanded(&mut self, event_id: &str, cx: &App) {
        if event_id.is_empty() {
            return;
        }
        if self.win.expanded_timeline_events.remove(event_id) {
            return;
        }
        let has_detail = self
            .shared
            .read(cx)
            .control_plane
            .timeline
            .iter()
            .any(|ev| ev.event_id == event_id && !ev.summary.trim().is_empty());
        if !has_detail {
            return;
        }
        if self.win.expanded_timeline_events.len() >= MAX_TIMELINE_EVENTS {
            self.prune_expanded_timeline_events(cx);
            if self.win.expanded_timeline_events.len() >= MAX_TIMELINE_EVENTS {
                let _ = self.win.expanded_timeline_events.pop_first();
            }
        }
        self.win
            .expanded_timeline_events
            .insert(event_id.to_owned());
    }

    fn resolve_agent_composer_target_pane(&self, cx: &App) -> Option<PaneId> {
        self.agent_page_pane(cx)
            .or_else(|| {
                self.win
                    .control_plane
                    .timeline_filter_pane
                    .filter(|pid| self.tree(cx).contains_pane(*pid))
            })
            .or_else(|| {
                self.tree(cx)
                    .active_pane()
                    .filter(|pid| self.tree(cx).contains_pane(*pid))
            })
    }

    fn focus_agent_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_or_inline_focus()
            || !matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
            || !matches!(
                self.shared.read(cx).daemon_state,
                DaemonConnectionState::Connected
            )
            || self.redactor.is_none()
        {
            self.win.agent_composer_focused = false;
            return;
        }
        let Some(target) = self.resolve_agent_composer_target_pane(cx) else {
            self.win.agent_composer_focused = false;
            return;
        };
        // Brings back what was set aside for this terminal.
        self.move_agent_draft(Some(target));
        self.win.agent_peer_filter_focused = false;
        // `Enter` is the composer's from here, also after it loses focus on its own.
        self.win.agent_peer_cursor = None;
        self.win.agent_composer_focused = true;
        self.win.agent_composer_target = Some(target);
        self.win.agent_composer_notice = None;
        window.focus(&self.win.focus_handle, cx);
    }

    fn focus_agent_peer_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blur_agent_composer();
        if !self.has_modal_or_inline_focus() {
            self.show_agents_page(AgentsPage::Peers, cx);
            self.win.agent_peer_filter_focused = true;
            window.focus(&self.win.focus_handle, cx);
        }
    }

    /// Whether typing goes to the peer filter.
    fn agent_peer_filter_captures_keys(&self) -> bool {
        self.win.agent_peer_filter_focused
    }

    fn paste_into_agent_composer(&mut self, cx: &App) -> bool {
        if !self.win.agent_composer_focused
            || !matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
            || !matches!(
                self.shared.read(cx).daemon_state,
                DaemonConnectionState::Connected
            )
            || self.redactor.is_none()
        {
            return false;
        }
        self.reconcile_agent_composer_target(cx);
        if !self.win.agent_composer_focused || self.win.agent_composer_target.is_none() {
            return true;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return false;
        };
        match append_composer_paste(&mut self.win.agent_composer_draft, &text) {
            Ok(_) => {
                self.win.agent_composer_notice = None;
                true
            }
            Err(ComposerPasteError::ExceedsLimit) => {
                self.win.agent_composer_notice = Some(SharedString::from(
                    "Paste rejected: exceeds 4 KiB composer limit",
                ));
                true
            }
            Err(ComposerPasteError::Empty) => false,
        }
    }

    fn send_agent_composer_input(
        &mut self,
        expected_target: PaneId,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
            || self.has_modal_or_inline_focus()
        {
            return false;
        }
        if !matches!(
            self.shared.read(cx).daemon_state,
            DaemonConnectionState::Connected
        ) || self.redactor.is_none()
        {
            self.blur_agent_composer();
            return true;
        }
        // A send drawn before a reconnect: the draft has no terminal until focused again.
        if self.win.agent_composer_target.is_none() {
            return false;
        }
        let current_resolved = self.resolve_agent_composer_target_pane(cx);
        let pane_exists = self.tree(cx).contains_pane(expected_target);
        if !validate_composer_send_target(
            self.win.agent_composer_target,
            current_resolved,
            expected_target,
            pane_exists,
        ) {
            self.move_agent_draft(None);
            return true;
        }
        let cleaned =
            sanitize_composer_input(&self.win.agent_composer_draft, MAX_COMPOSER_DRAFT_BYTES);
        if cleaned.trim().is_empty() {
            return false;
        }
        let mut bytes = Vec::with_capacity(cleaned.len().saturating_add(1));
        bytes.extend_from_slice(cleaned.as_bytes());
        bytes.push(b'\r');
        let sent = self.shared.update(cx, |shared, cx| {
            shared.resume.memory.note_input(expected_target);
            if let Some(entry) = shared.panes.get(&expected_target) {
                entry
                    .canvas
                    .update(cx, |canvas, _| canvas.forget_pending_scrolls());
            }
            shared.daemon.send_input_async(expected_target, bytes)
        });
        if sent {
            self.win.agent_composer_draft.clear();
            self.win.agent_composer_notice = None;
        } else {
            self.win.agent_composer_notice =
                Some(SharedString::from("Terminal input queue busy — try again"));
        }
        true
    }

    fn scroll_asks_hub_to_selected(&self, cx: &App) {
        let shared = self.shared.read(cx);
        if let Some(selected_id) = self.win.control_plane.asks_hub.selected_ask_id.as_deref()
            && let Some(idx) = shared
                .control_plane
                .pending_asks
                .iter()
                .position(|ask| ask.ask_id == selected_id)
        {
            // The first ask sits under its group heading: scroll to the top so both show.
            let child = if idx == 0 {
                0
            } else {
                ask_list_child_index(&shared.control_plane.pending_asks, idx)
            };
            self.win.asks_hub_scroll_handle.scroll_to_item(child);
        }
    }

    fn ask_is_actionable(&self, ask_id: &str, cx: &App) -> bool {
        let plane = &self.shared.read(cx).control_plane;
        plane
            .pending_asks
            .iter()
            .find(|ask| ask.ask_id == ask_id)
            .is_some_and(|ask| {
                let in_flight = ask
                    .approval_id
                    .is_some_and(|id| plane.is_resolution_in_flight(id));
                can_resolve_ask(ask, in_flight)
            })
    }

    /// Closes the deny field for anything but the person ending it.
    fn cancel_asks_hub_deny_reason_editing(&mut self) {
        self.win
            .asks_hub_deny
            .close(&self.win.control_plane.asks_hub.deny_reason_draft);
        self.win.control_plane.asks_hub.clear_deny_reason_draft();
    }

    fn end_asks_hub_deny_reason_editing(&mut self) {
        self.win.asks_hub_deny.end();
        self.win.control_plane.asks_hub.clear_deny_reason_draft();
    }

    fn payload_of(&self, ask_id: &str, cx: &App) -> Option<[u8; 32]> {
        self.shared
            .read(cx)
            .control_plane
            .pending_asks
            .iter()
            .find(|ask| ask.ask_id == ask_id)
            .and_then(|ask| ask.payload_sha256)
    }

    /// A click on an ask. On another one it closes the field, and the shortcuts then wait for
    /// one more act.
    fn act_on_ask(&mut self, ask_id: &str) {
        match self.win.asks_hub_deny.editing() {
            Some(editing) if editing != ask_id => self.cancel_asks_hub_deny_reason_editing(),
            _ => self.win.asks_hub_deny.act(),
        }
    }

    /// Only the person asks for the field: "Deny with reason…".
    fn begin_deny_reason(&mut self, ask_id: String, cx: &App) {
        self.act_on_ask(&ask_id);
        if !self
            .win
            .control_plane
            .select_ask(&self.shared.read(cx).control_plane, &ask_id)
            || !self.ask_is_actionable(&ask_id, cx)
            || self.win.asks_hub_deny.editing() == Some(ask_id.as_str())
        {
            return;
        }
        self.win.control_plane.asks_hub.clear_deny_reason_draft();
        let payload = self.payload_of(&ask_id, cx);
        if let Some(kept) = self.win.asks_hub_deny.open(ask_id, payload) {
            self.win.control_plane.asks_hub.set_deny_reason_draft(&kept);
        }
    }

    /// Run after every change to the pending asks: a field and a kept text go with their
    /// approval and its command.
    fn sync_asks_hub_deny_reason_editing(&mut self, cx: &App) -> Option<String> {
        let shared = self.shared.read(cx);
        let editing = self.win.asks_hub_deny.editing().map(str::to_owned);
        let editing = editing.filter(|id| {
            let still_valid = self.win.control_plane.asks_hub.selected_ask_id.as_deref()
                == Some(id.as_str())
                && self.ask_is_actionable(id, cx)
                && self.payload_of(id, cx) == self.win.asks_hub_deny.payload_sha256();
            if !still_valid {
                self.cancel_asks_hub_deny_reason_editing();
            }
            still_valid
        });
        // Until the first snapshot of a connection an approval not listed may still be open.
        if shared.control_plane.has_snapshot() {
            let asks = &shared.control_plane.pending_asks;
            self.win.asks_hub_deny.forget_unless(|ask_id, payload| {
                asks.iter()
                    .any(|ask| ask.ask_id == ask_id && ask.payload_sha256 == payload)
            });
        }
        editing
    }

    fn open_asks_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        self.win
            .control_plane
            .open_asks_hub(&self.shared.read(cx).control_plane);
        self.win.asks_hub_generation = self.win.asks_hub_generation.wrapping_add(1);
        self.win
            .asks_hub_deny
            .list_opened(&self.win.control_plane.asks_hub.deny_reason_draft);
        self.win.control_plane.asks_hub.clear_deny_reason_draft();
        self.arm_approval_surface_mount_guard(cx);
        self.scroll_asks_hub_to_selected(cx);
        self.dismiss_on_hub_opened(cx);
        self.sync_control_plane_active(cx);
        self.refresh_control_plane(cx);
        self.sync_focus(window, cx);
    }

    fn close_asks_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_asks_hub_deny_reason_editing();
        self.win.control_plane.close_asks_hub();
        if !self.is_approval_surface_visible() {
            self.win.asks_hub_action_guard_until = None;
        }
        self.sync_control_plane_active(cx);
        self.sync_focus(window, cx);
    }

    fn toggle_asks_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.win.control_plane.asks_hub.open {
            self.close_asks_hub(window, cx);
        } else {
            self.open_asks_hub(window, cx);
        }
    }

    fn set_surface_mode(&mut self, mode: SurfaceMode, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_inline_rename_if_active(window, cx);
        // Asking for a surface leaves Settings, which covers it.
        self.leave_settings(window, cx);
        if self.win.control_plane.surface_mode == mode {
            self.sync_focus(window, cx);
            return;
        }
        if matches!(mode, SurfaceMode::AgentView) && self.win.find_bar.open {
            self.end_find(cx);
        }
        self.win.control_plane.set_surface_mode(mode);
        self.win.quota.close_sheet();
        if matches!(mode, SurfaceMode::AgentView) {
            self.read_quota(false, cx);
        }
        if matches!(mode, SurfaceMode::Terminal) {
            self.clear_agent_composer();
            self.reset_peer_list_state();
            self.win.agent_view_expanded_ask_id = None;
            self.win.agents_page_from = None;
            if !self.is_approval_surface_visible() {
                self.win.asks_hub_action_guard_until = None;
            }
        } else {
            self.arm_approval_surface_mount_guard(cx);
        }
        self.sync_control_plane_active(cx);
        if matches!(mode, SurfaceMode::AgentView) {
            self.refresh_control_plane(cx);
        }
        self.sync_focus(window, cx);
    }

    fn toggle_surface_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.win.control_plane.surface_mode {
            SurfaceMode::Terminal => SurfaceMode::AgentView,
            SurfaceMode::AgentView => SurfaceMode::Terminal,
        };
        self.set_surface_mode(next, window, cx);
    }

    fn resolve_ask_decision(&mut self, ask_id: &str, decision: ApprovalDecision, cx: &mut App) {
        // The exact command arriving can resize its card under the pointer, like a reorder.
        if self
            .win
            .asks_hub_action_guard_until
            .is_some_and(|until| Instant::now() < until)
            || self
                .win
                .exact_view
                .resized_within(ASKS_HUB_REORDER_ACTION_GUARD)
            || self.followed_ask_unseen()
        {
            return;
        }
        // Only preserve the deny-reason draft when actively editing the exact target ask.
        if self.win.asks_hub_deny.editing() != Some(ask_id) {
            self.cancel_asks_hub_deny_reason_editing();
        }
        let _ = self
            .win
            .control_plane
            .select_ask(&self.shared.read(cx).control_plane, ask_id);
        let win = &mut self.win.control_plane;
        let Some(req) = self.shared.update(cx, |shared, _| {
            win.begin_resolution(&mut shared.control_plane, ask_id, decision)
        }) else {
            return;
        };
        // Sent from its own field.
        if self.win.asks_hub_deny.editing().is_some() {
            self.win.asks_hub_deny.end();
        }
        let reason = match req.decision {
            ApprovalDecision::Approve => None,
            ApprovalDecision::Deny => req.reason.and_then(|raw| {
                self.redactor
                    .as_ref()
                    .map(|redactor| {
                        redactor.redact_and_sanitize(&raw, true, MAX_DENY_REASON_DRAFT_BYTES)
                    })
                    .filter(|s| !s.trim().is_empty())
            }),
        };
        self.shared.read(cx).daemon.resolve_approval(
            req.approval_id,
            req.expected_payload_sha256,
            req.decision,
            reason,
        );
        // Their buttons and deny field for this ask close while it is in flight.
        let before = self.shared.read(cx).blocking_ask_order();
        self.tell_asks_changed(before, cx);
    }

    fn jump_to_pane(
        &mut self,
        pane_id: PaneId,
        trigger: JumpTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree(cx).contains_pane(pane_id) {
            return;
        }
        match trigger {
            JumpTrigger::Enter => self.win.enter_repeat_guard.arm(Instant::now()),
            JumpTrigger::Pointer => self.win.swallow_repeat_clicks = true,
            JumpTrigger::Direct => {}
        }
        self.leave_settings(window, cx);
        self.win.keyless_pane = None;
        self.win.resumed_behind.take_if(|behind| *behind == pane_id);
        self.release_hook_inspector(cx);
        self.cancel_asks_hub_deny_reason_editing();
        self.win.control_plane.close_asks_hub();
        self.clear_agent_composer();
        self.reset_peer_list_state();
        self.win.quota.close_sheet();
        self.win.agent_view_expanded_ask_id = None;
        self.win
            .control_plane
            .set_surface_mode(SurfaceMode::Terminal);
        if !self.is_approval_surface_visible() {
            self.win.asks_hub_action_guard_until = None;
        }
        self.sync_control_plane_active(cx);
        let prev_pane = self.tree(cx).active_pane();
        let target_project = self
            .tree(cx)
            .projects()
            .iter()
            .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
            .map(|p| (p.id, p.collapsed));
        if let Some((project_id, true)) = target_project {
            let _ = self.edit_tree(cx, |tree| tree.set_project_collapsed(project_id, false));
            self.schedule_ui_state_save(cx);
        }
        let _ = self.edit_tree(cx, |tree| tree.select_pane(pane_id));
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn open_hook_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        self.win.control_plane.inspector_open = true;
        self.win
            .hook_inspector
            .reset(!cx.global::<TermothTheme>().source.reduced_motion);
        self.win.hook_labels_key = 0;
        let key = self.win.key;
        self.shared
            .update(cx, |shared, _| shared.control_plane.inspector_opened(key));
        self.refresh_hook_inspector_rows(cx);
        self.sync_control_plane_active(cx);
        self.shared
            .read(cx)
            .daemon
            .reload_hook_events(Some(u32::try_from(MAX_HOOK_EVENTS).unwrap_or(u32::MAX)));
        self.sync_focus(window, cx);
    }

    /// Closes the panel and returns the history poll to its small page.
    fn release_hook_inspector(&mut self, cx: &mut App) {
        if !self.win.control_plane.inspector_open {
            return;
        }
        self.win.control_plane.inspector_open = false;
        let key = self.win.key;
        self.shared.update(cx, |shared, _| {
            if shared.control_plane.inspector_closed(key) {
                shared
                    .daemon
                    .list_hook_events(Some(DEFAULT_HOOK_EVENTS_LIMIT));
            }
        });
    }

    fn close_hook_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_hook_inspector(cx);
        self.sync_control_plane_active(cx);
        self.sync_focus(window, cx);
    }

    /// Redacts the titles of the named panes again only when a raw title changed.
    fn sync_hook_pane_labels(&mut self, cx: &App) {
        if !self.win.control_plane.inspector_open {
            return;
        }
        let open: Vec<PaneId> = self
            .win
            .hook_inspector
            .named_panes()
            .iter()
            .copied()
            .filter(|pane_id| self.tree(cx).contains_pane(*pane_id))
            .collect();
        let mut hasher = DefaultHasher::new();
        for pane_id in &open {
            let entry = self.shared.read(cx).panes.get(pane_id);
            (
                pane_id.0,
                self.tree(cx).pane_custom_title(*pane_id),
                entry.and_then(|e| e.title.as_deref()),
                entry.and_then(|e| e.cwd.as_deref()),
                // The fallback title comes from the project holding the pane.
                self.tree(cx)
                    .projects()
                    .iter()
                    .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(*pane_id)))
                    .map(|p| &p.root_path),
            )
                .hash(&mut hasher);
        }
        let key = hasher.finish();
        if key == self.win.hook_labels_key {
            return;
        }
        self.win.hook_labels_key = key;
        let labels = open
            .into_iter()
            .map(|pane_id| {
                (
                    pane_id,
                    SharedString::from(self.pane_display_title(pane_id, cx)),
                )
            })
            .collect();
        self.win.hook_inspector.set_pane_labels(labels);
    }

    fn refresh_hook_inspector_rows(&mut self, cx: &App) {
        let shared = self.shared.read(cx);
        if self.win.control_plane.inspector_open {
            self.win.hook_inspector.set_events(
                &shared.control_plane.hook_events,
                shared.control_plane.hook_instance,
            );
            self.win
                .hook_inspector
                .set_decisions(&shared.control_plane.hook_deciders);
            self.sync_hook_pane_labels(cx);
        }
    }

    fn apply_hook_inspector_filters(&mut self) {
        self.win.hook_inspector.apply_filters();
    }

    fn clear_hook_inspector_filters(&mut self) {
        self.win.hook_inspector.filters = Filters::default();
        self.apply_hook_inspector_filters();
    }

    /// The inspector captures every key while it is open.
    fn handle_hook_inspector_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let mods = &ks.modifiers;
        let key = ks.key.as_str();
        let focus = self.win.hook_inspector.focus;
        let command = mods.platform || mods.control;
        match key {
            "escape" => self.close_hook_inspector(window, cx),
            _ if is_hook_inspector_shortcut(mods, key) => self.close_hook_inspector(window, cx),
            "tab" => self.win.hook_inspector.focus_step(!mods.shift),
            // With a row open, `Shift` reads its detail instead of moving the selection.
            "up" | "down" | "pageup" | "pagedown" | "home" | "end"
                if mods.shift && self.win.hook_inspector.has_open_detail() =>
            {
                self.win.hook_inspector.scroll_detail(match key {
                    "up" => SelectionMove::Up(1),
                    "down" => SelectionMove::Down(1),
                    "pageup" => SelectionMove::Up(0),
                    "pagedown" => SelectionMove::Down(0),
                    "home" => SelectionMove::First,
                    _ => SelectionMove::Last,
                });
            }
            "up" => self.win.hook_inspector.move_selection(SelectionMove::Up(1)),
            "down" => self
                .win
                .hook_inspector
                .move_selection(SelectionMove::Down(1)),
            // A step of zero is one page.
            "pageup" => self.win.hook_inspector.move_selection(SelectionMove::Up(0)),
            "pagedown" => self
                .win
                .hook_inspector
                .move_selection(SelectionMove::Down(0)),
            "home" => self.win.hook_inspector.move_selection(SelectionMove::First),
            "end" => self.win.hook_inspector.move_selection(SelectionMove::Last),
            "enter" if event.is_held => {}
            "enter" if command => {
                if let Some(pane_id) = self.win.hook_inspector.selected_pane() {
                    self.jump_to_pane(pane_id, JumpTrigger::Enter, window, cx);
                }
            }
            "enter" | "space" | "right" if focus.is_chip() => {
                self.win.hook_inspector.cycle_focused(true);
                self.apply_hook_inspector_filters();
            }
            "left" if focus.is_chip() => {
                self.win.hook_inspector.cycle_focused(false);
                self.apply_hook_inspector_filters();
            }
            "enter" if self.win.hook_inspector.has_no_match() => {
                self.clear_hook_inspector_filters()
            }
            "enter" => self.win.hook_inspector.toggle_selected_detail(),
            "backspace" | "delete" => {
                if command {
                    self.win.hook_inspector.filters.text.clear();
                } else {
                    self.win.hook_inspector.pop_char();
                }
                self.apply_hook_inspector_filters();
            }
            _ if is_text_paste_shortcut(mods, key) => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.win.hook_inspector.push_text(&text);
                    self.apply_hook_inspector_filters();
                }
            }
            _ => {
                let typed = ks.key_char.as_deref().filter(|text| {
                    !command && !mods.alt && !text.chars().all(is_disallowed_ui_char)
                });
                if let Some(text) = typed {
                    self.win.hook_inspector.push_text(text);
                    self.apply_hook_inspector_filters();
                }
            }
        }
        if !ks.is_modifier_key() {
            cx.stop_propagation();
        }
        cx.notify();
    }

    fn build_hook_inspector_actions(&self, view: WeakEntity<Self>) -> HookInspectorActions {
        HookInspectorActions {
            on_dismiss: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.close_hook_inspector(window, cx);
                        cx.notify();
                    });
                })
            },
            on_focus: {
                let view = view.clone();
                Rc::new(move |focus, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.hook_inspector.focus = focus;
                        cx.notify();
                    });
                })
            },
            on_cycle: {
                let view = view.clone();
                Rc::new(move |focus, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.hook_inspector.focus = focus;
                        this.win.hook_inspector.cycle_focused(true);
                        this.apply_hook_inspector_filters();
                        cx.notify();
                    });
                })
            },
            on_sort: {
                let view = view.clone();
                Rc::new(move |sort, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.hook_inspector.sort = sort;
                        this.apply_hook_inspector_filters();
                        cx.notify();
                    });
                })
            },
            on_clear_filters: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.clear_hook_inspector_filters();
                        cx.notify();
                    });
                })
            },
            on_toggle_row: {
                let view = view.clone();
                Rc::new(move |id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.hook_inspector.focus = InspectorFocus::List;
                        this.win.hook_inspector.toggle_detail(id);
                        cx.notify();
                    });
                })
            },
            on_go_to_pane: Rc::new(move |pane_id, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.jump_to_pane(pane_id, JumpTrigger::Pointer, window, cx);
                    cx.notify();
                });
            }),
        }
    }

    fn copy_command(&mut self, command: &'static str, cx: &mut Context<Self>) {
        self.copy_text(command.to_owned(), command, cx);
    }

    /// Copies `text` and marks the button named `key` as used for a moment.
    fn copy_text(&mut self, text: String, key: &'static str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.win.copied_command = Some(key);
        self.win._copy_reset_task = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = this.update(cx, |view, cx| {
                view.win.copied_command = None;
                cx.notify();
            });
        }));
    }

    fn append_deny_reason_text(&mut self, text: &str) -> bool {
        let bounded = bounded_utf8_prefix(text, termoth_ui::MAX_PASTE_BYTES);
        let filtered: String = bounded
            .chars()
            .filter(|&ch| !is_disallowed_ui_char(ch))
            .collect();
        if filtered.is_empty() {
            return false;
        }
        let mut next = self.win.control_plane.asks_hub.deny_reason_draft.clone();
        next.push_str(&filtered);
        self.win.control_plane.asks_hub.set_deny_reason_draft(&next);
        true
    }

    fn pop_deny_reason_char(&mut self) -> bool {
        let mut next = self.win.control_plane.asks_hub.deny_reason_draft.clone();
        if next.pop().is_some() {
            self.win.control_plane.asks_hub.set_deny_reason_draft(&next);
            true
        } else {
            false
        }
    }

    fn request_reconnect(&mut self, cx: &mut App) {
        if !matches!(
            self.shared.read(cx).daemon_state,
            DaemonConnectionState::Disconnected
        ) {
            return;
        }
        self.shared.update(cx, |shared, _| {
            shared.daemon_state = DaemonConnectionState::Reconnecting;
            shared.daemon_error = None;
            shared.daemon.reconnect();
        });
    }

    /// After `daemon_build` was set for a new or lost connection.
    fn apply_daemon_build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.palette.offer_daemon_restart = self.shared.read(cx).daemon_build.offers_restart();
        // A confirmation never carries over to another connection.
        self.dismiss_on_connection_change(cx);
        let forget = self.win.peer_forget.dialog.take();
        let app_restart = self.win.update.dialog.take();
        let quitting = self.is_quit_under_way();
        let close = self.win.workspace_close.take();
        self.win.workspace_close_check = None;
        if quitting {
            // It asks again, or goes on without a connection. An unanswered question is dropped
            // below and the app stays.
            cx.defer_in(window, Self::quit_from_window);
        }
        if self.win.daemon_restart_dialog.take().is_some()
            || forget.is_some()
            || app_restart.is_some()
            || close.is_some()
        {
            self.sync_focus(window, cx);
        }
    }

    /// Goes to the pane of a peer. Only focuses: nothing is typed or sent.
    fn open_peer_pane(
        &mut self,
        pane_id: PaneId,
        trigger: JumpTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tree(cx).contains_pane(pane_id) {
            self.jump_to_pane(pane_id, trigger, window, cx);
        } else {
            if trigger == JumpTrigger::Enter {
                self.win.enter_repeat_guard.arm(Instant::now());
            }
            let name = self.session_name_in(pane_id, cx);
            self.win.peer_notice = Some(PeerNotice {
                text: naming(name, "That pane has closed").into(),
                expiry: None,
            });
            self.shared.read(cx).daemon.list_mthop_peers();
        }
    }

    /// Does what a peer row showed.
    fn run_peer_action(
        &mut self,
        action: PeerAction,
        trigger: JumpTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PeerAction::Go(pane_id) => self.open_peer_pane(pane_id, trigger, window, cx),
            PeerAction::Resume(session) => self.resume_peer(session, trigger, cx),
        }
    }

    fn person_at(&self, cx: &App) -> PersonAt {
        PersonAt {
            window: self.win.key,
            surface: self.win.control_plane.surface_mode,
            project: self.tree(cx).active_project_id(),
            pane: self.tree(cx).active_pane(),
            presses: self.win.presses,
        }
    }

    /// Asks for a new tab that resumes a closed session, as the row showed it.
    fn resume_peer(
        &mut self,
        session: MthopResumeRequest,
        trigger: JumpTrigger,
        cx: &mut Context<Self>,
    ) {
        if trigger == JumpTrigger::Enter {
            // The new tab takes the focus: a held `Enter` must not reach its terminal.
            self.win.enter_repeat_guard.arm(Instant::now());
        }
        self.send_peer_resume(session, None, cx);
    }

    /// Asks the daemon to resume from the peer list, on `account` when one was chosen, unless
    /// a resume is running. `true` once asked.
    fn send_peer_resume(
        &mut self,
        session: MthopResumeRequest,
        account: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.shared.read(cx).peer_resume.is_some() || self.refuse_while_disconnected(cx) {
            return false;
        }
        self.win.peer_notice = None;
        let size = self.default_terminal_size(cx);
        let sent = match account {
            Some(account) => self
                .shared
                .read(cx)
                .daemon
                .resume_mthop_session_on(session, size, account),
            None => self
                .shared
                .read(cx)
                .daemon
                .resume_mthop_session(session, size),
        };
        if sent {
            let asked = self.person_at(cx);
            self.shared.update(cx, |shared, _| {
                shared.peer_resume = Some(PendingResume {
                    key: session.key,
                    asked,
                    slot: None,
                })
            });
        }
        sent
    }

    /// Says something about a resume where the person can see it: over the peer list, or in the
    /// footer, which stays until dismissed.
    fn say_about_resume(&mut self, text: impl Into<SharedString>, cx: &App) {
        let text = text.into();
        if self.peers_on_screen() {
            self.win.peer_notice = Some(PeerNotice { text, expiry: None });
            // The notice stays until a few seconds after the new list is in.
            self.shared.read(cx).daemon.list_mthop_peers();
        } else {
            self.win.notices.resume = Some(text.into());
        }
    }

    /// The connection a resume was asked on is gone, so its pane, if any, has to be looked for.
    fn find_unheard_resume(&mut self, cx: &mut App) {
        if self.shared.read(cx).daemon.accepts_pane_ops() {
            self.shared.read(cx).daemon.list_panes();
            self.say_about_resume(RECONNECTED_RESUMING, cx);
        } else {
            self.shared
                .update(cx, |shared, _| shared.resume_unheard = true);
        }
    }

    /// The pane a resume from the peer list opened, or why there is none.
    fn read_resume_outcome(
        &mut self,
        outcome: Result<MthopResumeOutcome, String>,
        pane: &ResumedPane,
        cx: &mut App,
    ) -> Result<PaneId, SharedString> {
        match outcome {
            Ok(MthopResumeOutcome::Started(pane_id))
            | Ok(MthopResumeOutcome::Refused(MthopResumeRefusal::AlreadyResuming(Some(pane_id)))) => {
                Ok(pane_id)
            }
            Ok(MthopResumeOutcome::Refused(why)) => Err(resume_refusal_text(why).into()),
            Ok(MthopResumeOutcome::Failed(reason)) => {
                Err(self.shared.read(cx).sanitize(&reason).into())
            }
            Err(reason) => {
                // The request may have gone through all the same.
                self.shared.read(cx).daemon.list_panes();
                // On a lost connection that list is dropped: list again after the next one.
                self.shared.update(cx, |shared, _| {
                    shared.resume_unheard |= matches!(pane, ResumedPane::Lost)
                });
                Err(self.shared.read(cx).sanitize(&reason).into())
            }
        }
    }

    /// Gives a resumed pane its tab, once, in the workspace it was asked from, and goes to it
    /// only if the person is still there.
    fn show_resumed(
        &mut self,
        PendingResume { key, asked, .. }: PendingResume,
        pane_id: PaneId,
        pane: ResumedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Judged before the tab is added, which may make it the active one.
        let follow =
            resume_takes_focus(asked, self.person_at(cx), self.has_modal_or_inline_focus());
        if self.is_held_elsewhere(pane_id, cx) {
            // Raising it takes the keyboard from whatever window the person is in.
            if follow && window.is_window_active() {
                self.show_where_held(pane_id, cx);
            }
            return;
        }
        if !self.tree(cx).contains_pane(pane_id) {
            let summary = match pane {
                ResumedPane::Listed(summary) => summary,
                ResumedPane::Gone => {
                    let name = self.session_name(key, cx);
                    self.say_about_resume(naming(name, "That pane has closed"), cx);
                    return;
                }
                ResumedPane::Unlisted | ResumedPane::Lost => {
                    self.shared.read(cx).daemon.list_panes();
                    let name = self.session_name(key, cx);
                    self.say_about_resume(
                        naming(name, "Could not look up the resumed terminal"),
                        cx,
                    );
                    return;
                }
            };
            let keep = Selection::held(&self.tree(cx));
            if let Some(project_id) = asked.project {
                let cwd = summary
                    .cwd
                    .as_deref()
                    .and_then(sanitize_local_cwd)
                    .unwrap_or_else(|| self.shared.read(cx).default_cwd.clone());
                let title = self.initial_title_for_summary(Some(&summary), &cwd, cx);
                let tab_id = self.alloc_tab_id();
                self.edit_tree(cx, |tree| {
                    add_tab_behind(tree, project_id, tab_id, title, pane_id)
                });
            }
            self.sync_panes(vec![summary], keep, false, window, cx);
            self.shared.read(cx).daemon.list_pane_pids();
            self.schedule_ui_state_save(cx);
        }
        if follow {
            self.jump_to_pane(pane_id, JumpTrigger::Pointer, window, cx);
        } else {
            self.win.resumed_behind = Some(pane_id);
        }
    }

    /// Fades a success notice out after a while, unless the pointer is over the list. Dropping
    /// the task cancels.
    fn dismiss_peer_report_later(&self, window: &Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let mut wait = PEER_FORGOTTEN_LINGER;
            let fade = loop {
                cx.background_executor().timer(wait).await;
                let fade = this.update_in(cx, |view, window, cx| {
                    let held =
                        view.peers_on_screen() && view.win.peer_list_area.holds_pointer(window);
                    (!held).then(|| {
                        view.win.peer_forget.fading = true;
                        cx.notify();
                        let theme = cx.global::<TermothTheme>();
                        if theme.source.reduced_motion {
                            Duration::ZERO
                        } else {
                            theme.motion.surface
                        }
                    })
                });
                match fade {
                    Ok(Some(fade)) => break fade,
                    Ok(None) => wait = PEER_FORGOTTEN_HELD_RECHECK,
                    Err(_) => return,
                }
            };
            cx.background_executor().timer(fade).await;
            let _ = this.update(cx, |view, cx| {
                view.win.peer_forget.report = None;
                view.win.peer_forget.fading = false;
                cx.notify();
            });
        })
    }

    fn expire_peer_notice(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = self.win.peer_notice.as_mut() else {
            return;
        };
        if notice.expiry.is_some() {
            return;
        }
        notice.expiry = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor()
                .timer(PEER_CLOSED_NOTICE_LINGER)
                .await;
            let _ = this.update(cx, |view, cx| {
                // Off the list it is read in the footer, until its `×`.
                if view.peers_on_screen() {
                    view.win.peer_notice = None;
                } else if let Some(notice) = view.win.peer_notice.as_mut() {
                    notice.expiry = None;
                }
                cx.notify();
            });
        }));
    }

    /// Arrows, Enter and Escape on the peer list. `false` leaves the key to whoever else wants it.
    fn handle_peer_cursor_key(
        &mut self,
        key: &str,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let peers = self.agent_peer_items(cx);
        let filter = effective_peer_filter(&self.win.agent_peer_filter.query);
        let offline_shown = offline_group_shown(self.win.agent_offline_peers_expanded, filter);
        let keys = clickable_peer_keys(&group_peers(&peers, filter), offline_shown);
        match key {
            "escape" => {
                let on_screen = self
                    .win
                    .agent_peer_cursor
                    .is_some_and(|cursor| keys.contains(&cursor));
                if on_screen {
                    self.win.agent_peer_cursor = None;
                }
                on_screen
            }
            "up" | "down" => {
                self.win.agent_peer_cursor =
                    step_peer_cursor(&keys, self.win.agent_peer_cursor, key == "down");
                self.win.agent_peer_cursor_view.reveal();
                self.win.peer_cursor_aim = peers
                    .iter()
                    .find(|peer| Some(peer.key) == self.win.agent_peer_cursor)
                    .and_then(|peer| peer_action(peer, self.shared.read(cx).peer_resume.is_some()));
                self.win.agent_peer_cursor.is_some()
            }
            "enter" => {
                let selected = peers.iter().find(|peer| {
                    Some(peer.key) == self.win.agent_peer_cursor && keys.contains(&peer.key)
                });
                let Some(selected) = selected else {
                    return false;
                };
                // A row scrolled out of view is shown first; the next press goes to it.
                let reveal = self.win.agent_peer_cursor_view.is_out_of_view();
                if !held {
                    let shown = peer_action(selected, self.shared.read(cx).peer_resume.is_some());
                    // A row that changed under the cursor only shows what it does now.
                    let aimed = std::mem::replace(&mut self.win.peer_cursor_aim, shown);
                    if reveal {
                        self.win.agent_peer_cursor_view.reveal();
                    } else if let Some(action) = shown.filter(|_| aimed == shown) {
                        self.run_peer_action(action, JumpTrigger::Enter, window, cx);
                    }
                }
                true
            }
            "right" => {
                let selected = peers.iter().find(|peer| {
                    Some(peer.key) == self.win.agent_peer_cursor && keys.contains(&peer.key)
                });
                let Some(selected) = selected.filter(|peer| offers_account_resume(peer)) else {
                    return false;
                };
                if self.shared.read(cx).daemon.takes_quota()
                    && self.shared.read(cx).peer_resume.is_none()
                {
                    let request = MthopResumeRequest {
                        key: selected.key,
                        last_used_at_ms: selected.last_used_at_ms,
                    };
                    self.choose_account(request, window, cx);
                }
                true
            }
            _ => false,
        }
    }

    /// An open confirmation captures every key; Enter acts on the focused button. `false` with
    /// none open.
    fn handle_confirmation_key(
        &mut self,
        key: &str,
        shift: bool,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let button = |confirm| {
            if confirm {
                DialogFocus::Confirm
            } else {
                DialogFocus::Cancel
            }
        };
        let mut age = None;
        let mut can_confirm = true;
        let (open, focus) = if let Some(dialog) = self.win.update.dialog.as_ref() {
            (Confirmation::AppRestart, button(dialog.restart_focused))
        } else if let Some(dialog) = self.win.workspace_close.as_ref() {
            let focus = button(dialog.confirm_focused);
            (Confirmation::CloseWorkspace, focus)
        } else if let Some(dialog) = self.win.daemon_restart_dialog.as_ref() {
            (Confirmation::DaemonRestart, button(dialog.restart_focused))
        } else if let Some(dialog) = self.win.peer_forget.dialog.as_ref() {
            age = dialog.age;
            can_confirm = dialog.plan().is_some();
            (Confirmation::ForgetPeers, dialog.focus)
        } else if let Some(dialog) = self.win.pastes.dialog.as_ref() {
            (Confirmation::Paste, button(dialog.confirm_focused))
        } else {
            return false;
        };
        let confirm = match key {
            "escape" => false,
            "enter" | "space" if !held => {
                // On the age they answer nothing.
                if focus == DialogFocus::Age {
                    return true;
                }
                focus == DialogFocus::Confirm
            }
            "left" | "right" if focus == DialogFocus::Age => {
                if let Some(age) = age {
                    self.choose_forget_age(age.step(key == "right"));
                }
                return true;
            }
            "tab" => {
                let step = if shift {
                    DialogFocus::previous
                } else {
                    DialogFocus::next
                };
                self.focus_confirmation(step(focus, can_confirm, age.is_some()));
                return true;
            }
            "left" | "right" => {
                self.focus_confirmation(match focus {
                    DialogFocus::Cancel if can_confirm => DialogFocus::Confirm,
                    _ => DialogFocus::Cancel,
                });
                return true;
            }
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                scroll_by_key(&self.win.confirmation_scroll, key);
                return true;
            }
            _ => return true,
        };
        match (open, confirm) {
            (Confirmation::AppRestart, true) => self.confirm_app_restart(window, cx),
            (Confirmation::AppRestart, false) => self.cancel_app_restart(window, cx),
            (Confirmation::CloseWorkspace, true) => self.confirm_workspace_close(window, cx),
            (Confirmation::CloseWorkspace, false) => self.cancel_workspace_close(window, cx),
            (Confirmation::DaemonRestart, true) => self.confirm_daemon_restart(window, cx),
            (Confirmation::DaemonRestart, false) => self.cancel_daemon_restart(window, cx),
            (Confirmation::ForgetPeers, true) => self.confirm_forget_peers(window, cx),
            (Confirmation::ForgetPeers, false) => self.cancel_forget_peers(window, cx),
            (Confirmation::Paste, true) => self.confirm_paste(window, cx),
            (Confirmation::Paste, false) => self.cancel_paste(window, cx),
        }
        true
    }

    /// Only one confirmation is open at a time.
    fn focus_confirmation(&mut self, focus: DialogFocus) {
        let confirm = focus == DialogFocus::Confirm;
        if let Some(dialog) = self.win.update.dialog.as_mut() {
            dialog.restart_focused = confirm;
        } else if let Some(dialog) = self.win.workspace_close.as_mut() {
            dialog.confirm_focused = confirm;
        } else if let Some(dialog) = self.win.daemon_restart_dialog.as_mut() {
            dialog.restart_focused = confirm;
        } else if let Some(dialog) = self.win.peer_forget.dialog.as_mut() {
            dialog.focus = focus;
        } else if let Some(dialog) = self.win.pastes.dialog.as_mut() {
            dialog.confirm_focused = confirm;
        }
    }

    /// `age` is `None` for one row, which is asked about whatever its age.
    fn ask_forget_peers(
        &mut self,
        keys: &[u64],
        age: Option<ForgetAge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shared.read(cx).forgetting.is_some()
            || !self.shared.read(cx).control_plane.mthop_can_forget
        {
            return;
        }
        let peers = self.agent_peer_items(cx);
        let targets = keys
            .iter()
            .filter_map(|key| {
                peers
                    .iter()
                    .find(|peer| peer.key == *key && peer.forgettable)
            })
            .map(|peer| ForgetTarget {
                name: peer.name.to_string(),
                request: MthopForgetRequest {
                    key: peer.key,
                    last_used_at_ms: peer.last_used_at_ms,
                    pending_messages: peer.pending_messages,
                },
            })
            .collect();
        let presses = PressGuard::new(Instant::now());
        let Some(dialog) = ForgetDialog::new(targets, age, unix_now_ms(), presses) else {
            return;
        };
        self.close_transient_overlays(cx);
        self.win.confirmation_scroll = ScrollHandle::new();
        self.win.peer_forget.dialog = Some(dialog);
        self.sync_focus(window, cx);
    }

    fn cancel_forget_peers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.peer_forget.dialog = None;
        self.sync_focus(window, cx);
    }

    /// Runs only from the confirmation dialog.
    fn confirm_forget_peers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self
            .win
            .peer_forget
            .dialog
            .as_ref()
            .and_then(ForgetDialog::plan)
        else {
            return;
        };
        self.win.peer_forget.dialog = None;
        self.sync_focus(window, cx);
        if self.shared.read(cx).forgetting.is_some() {
            return;
        }
        self.win.peer_forget.leaving = None;
        self.win.peer_forget.fading = false;
        if self
            .shared
            .read(cx)
            .daemon
            .forget_mthop_sessions(plan.requests())
        {
            self.win.peer_forget.report = None;
            self.shared.update(cx, |shared, _| {
                shared.forgetting = Some((self.win.key, plan))
            });
        } else {
            self.win.peer_forget.report = Some(ForgetReport::nothing_forgotten(
                "Nothing was forgotten: the daemon is not connected.",
            ));
        }
    }

    fn open_daemon_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shared.read(cx).daemon_build.offers_restart() {
            return;
        }
        self.close_transient_overlays(cx);
        self.win.confirmation_scroll = ScrollHandle::new();
        self.win.daemon_restart_dialog = Some(DaemonRestartDialog::open(Instant::now()));
        self.sync_focus(window, cx);
    }

    fn cancel_daemon_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.daemon_restart_dialog = None;
        self.sync_focus(window, cx);
    }

    /// Runs only from the confirmation dialog. The layout stays until another daemon answers.
    fn confirm_daemon_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.win.daemon_restart_dialog.take().is_none() {
            return;
        }
        let shared = self.shared.read(cx);
        if shared.daemon_embedded || shared.daemon_state != DaemonConnectionState::Connected {
            self.sync_focus(window, cx);
            return;
        }
        self.shared.update(cx, |shared, _| {
            shared.daemon_state = DaemonConnectionState::Reconnecting;
            shared.daemon_build = DaemonBuild::Current;
            shared.dismiss.connection_changed();
        });
        self.apply_daemon_build(window, cx);
        self.win.notices.retry_restart();
        self.cancel_asks_hub_deny_reason_editing();
        self.win.asks_hub_action_guard_until = None;
        self.win.agent_view_expanded_ask_id = None;
        // Blurred only: the draft outlives the restart.
        self.blur_agent_composer();
        self.win.expanded_timeline_events.clear();
        self.shared.update(cx, |shared, _| {
            shared.truncated_ask_ids.clear();
            shared.control_plane.on_disconnected();
            shared.question_texts.clear();
        });
        self.win.control_plane.connection_reset();
        self.refresh_hook_inspector_rows(cx);
        self.sync_all_pane_attention(cx);
        let from = self.win.key;
        self.tell_other_windows(ModelEvent::ConnectionReset { from }, cx);
        self.shared.update(cx, |shared, cx| {
            shared.reset_connection_tracking(cx);
            shared.daemon.restart_daemon();
        });
        self.sync_focus(window, cx);
    }

    /// Discards the tree so hydration rebuilds it from the newest saved layout: a window that
    /// was away must not bring back an older one. Returns what is saved now, or the error that
    /// left it unknown; the tree then comes from memory.
    fn reload_layout(
        &mut self,
        daemon: DaemonStamp,
        restarted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<LatestLayout, StatePersistError> {
        if !self.tree(cx).projects().is_empty() {
            self.close_transient_overlays(cx);
            self.win.live_drag = None;
        }
        let kept = self
            .shared
            .update(cx, |shared, _| shared.kept_layout.take());
        let mut mine = kept.unwrap_or_else(|| self.layout_in_memory(cx));
        mine.keep_choices_of(&self.shared.read(cx).persisted_ui);
        // Before reading, so that no other window goes on from what is read here.
        let has_turn = self.shared.update(cx, |shared, _| {
            shared.resume.take_claim(self.ui_state_saver.as_deref())
        });
        let saved = self.ui_state_saver.as_deref().map_or(
            Ok(LatestLayout {
                state: None,
                superseded: false,
            }),
            UiStateSaver::latest,
        );
        let file = saved.as_ref().ok().and_then(|latest| latest.state.as_ref());
        self.shared.update(cx, |shared, _| {
            shared.persisted_ui = layout_for_connection(mine, file, daemon, restarted)
        });
        // Without a file this window's choices are the only ones.
        if let Some(saver) = self.ui_state_saver.as_deref() {
            let choices = saver.with_choices(&self.shared.read(cx).persisted_ui);
            self.win.panels.load(choices.panels);
            self.win.forget_age.load(choices.forget_age);
            self.win.reduced_motion.load(choices.reduced_motion, cx);
            self.win.ask_before_closing.load(choices.ask_before_closing);
            self.win.terminal_font.saved.load(&choices.terminal_font);
            self.win.new_terminals.saved.load(&choices.new_terminals);
            self.win.pastes.warning.load(choices.paste_warning);
            self.win.copy_on_select.load(choices.copy_on_select);
            self.win.clipboard_write.load(choices.clipboard_write);
            self.apply_copy_on_select(cx);
        }
        self.apply_terminal_font(cx);
        let panes = self.shared.update(cx, |shared, _| {
            shared.persisted_hydrated = false;
            shared.agent_bar = AgentBar::default();
            std::mem::take(&mut shared.panes)
        });
        for removed in panes.into_values() {
            removed
                .canvas
                .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
        }
        self.win.canvases.clear();
        self.edit_tree(cx, |tree| *tree = WorkspaceTree::new());
        // What closed windows held is in `mine`.
        self.app
            .model
            .update(cx, |model, _| model.forget_left_windows());
        // The terminals were listed before this window had the turn, so what the file says was
        // opened is looked at once more, with a new list.
        self.shared.update(cx, |shared, _| {
            let mut recall = shared
                .persisted_ui
                .workspaces
                .iter()
                .flat_map(|ws| &ws.recall);
            let settled = recall.all(|tab| tab.opened.is_empty() && tab.asked.is_empty());
            shared.resume.reset(has_turn && settled);
        });
        self.win.section_motion.clear();
        self.win.hovered_sidebar_project = None;
        self.win.hovered_sidebar_tab = None;
        saved
    }

    /// Selects the workspace this window had active, matched by folder and preferably name.
    fn reselect_workspace(&mut self, name: &str, root_path: &Path, cx: &mut App) -> bool {
        let tree = self.tree(cx);
        let projects = tree.projects();
        let found = projects
            .iter()
            .find(|p| p.root_path == root_path && p.name == name)
            .or_else(|| projects.iter().find(|p| p.root_path == root_path))
            .map(|p| p.id);
        found.is_some_and(|id| self.edit_tree(cx, |tree| tree.select_project(id)).is_ok())
    }

    /// Moves off a workspace with no terminal, now or on its way, when another one has some.
    fn select_workspace_with_tabs(&mut self, cx: &mut App) {
        if self
            .tree(cx)
            .active_project()
            .is_some_and(|p| !p.tabs.is_empty() || self.shared.read(cx).resume.has_recall(p.id))
        {
            return;
        }
        let tree = self.tree(cx);
        let with_tabs = tree.projects().iter().find(|p| !p.tabs.is_empty());
        if let Some(id) = with_tabs.map(|p| p.id) {
            let _ = self.edit_tree(cx, |tree| tree.select_project(id));
        }
    }

    fn handle_canvas_event(
        &mut self,
        pane_id: PaneId,
        canvas: &Entity<TerminalCanvas>,
        event: &TerminalCanvasEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TerminalCanvasEvent::Input(bytes) => {
                // Until `Connected` is handled, a canvas may hold another daemon's pane id.
                if !matches!(
                    self.shared.read(cx).daemon_state,
                    DaemonConnectionState::Connected
                ) || self.has_modal_or_inline_focus()
                    || matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
                {
                    return;
                }
                self.shared.update(cx, |shared, _| {
                    shared.resume.memory.note_input(pane_id);
                    shared.daemon.send_input_async(pane_id, bytes.clone());
                });
            }
            TerminalCanvasEvent::Paste(bytes) => self.send_pasted(pane_id, bytes, cx),
            TerminalCanvasEvent::CopyAll => self.copy_all(pane_id, cx),
            TerminalCanvasEvent::ConfirmPaste(text) => {
                if self.takes_paste(cx) {
                    self.ask_paste(canvas, text, window, cx);
                }
            }
            TerminalCanvasEvent::Resize(size) => {
                // Only the window that shows a terminal sizes it.
                if !self.tree(cx).contains_pane(pane_id) {
                    return;
                }
                let prev = self
                    .shared
                    .read(cx)
                    .last_reported_sizes
                    .get(&pane_id)
                    .copied();
                if prev != Some(*size) {
                    let immediate = prev.is_none();
                    self.shared.update(cx, |shared, _| {
                        shared.last_reported_sizes.insert(pane_id, *size);
                        shared.daemon.resize_pane(pane_id, *size, immediate);
                    });
                }
            }
            TerminalCanvasEvent::Focused(focused_pane_id) => {
                let focused = *focused_pane_id;
                let prev_pane = self.tree(cx).active_pane();
                let changed = prev_pane != Some(focused);
                if changed {
                    let _ = self.edit_tree(cx, |tree| tree.select_pane(focused));
                    self.reconcile_agent_composer_target(cx);
                    self.sync_find_after_pane_switch(prev_pane, cx);
                    cx.notify();
                }
                if self.win.inline_rename.is_some() {
                    self.commit_inline_rename(window, cx);
                    cx.notify();
                } else if changed || self.has_modal_or_inline_focus() {
                    self.sync_focus(window, cx);
                }
            }
            TerminalCanvasEvent::OpenHyperlink(uri) => {
                if let Some(address) = address_to_open(uri) {
                    cx.open_url(&address);
                } else {
                    tracing::debug!("blocked disallowed OSC 8 hyperlink URI");
                }
            }
            TerminalCanvasEvent::FindPath(path) => self.find_path(pane_id, path, None, cx),
            TerminalCanvasEvent::OpenPath { path, shown } => {
                self.find_path(pane_id, path, Some(shown.clone()), cx);
            }
            TerminalCanvasEvent::ScrollLines(lines) => {
                if self.win.palette.open
                    || self.win.monitor_modal_open
                    || self.win.control_plane.asks_hub.open
                    || self.win.control_plane.settings_shown
                    || self.win.control_plane.inspector_open
                    || self.win.context_menu.is_some()
                    || self.win.daemon_restart_dialog.is_some()
                    || self.win.peer_forget.dialog.is_some()
                    || self.win.update.dialog_open()
                    || self.win.workspace_close.is_some()
                    || self.win.pastes.dialog.is_some()
                    || self.win.quota.sheet_open()
                    || matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
                {
                    return;
                }
                self.handle_canvas_scroll(pane_id, *lines, cx);
            }
            TerminalCanvasEvent::Scroll(to) => {
                self.shared.read(cx).daemon.scroll_pane(pane_id, *to)
            }
            TerminalCanvasEvent::ContextMenu(position) => {
                if !self.has_overlay()
                    && !matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
                {
                    self.open_terminal_menu(pane_id, *position, window, cx);
                }
            }
            TerminalCanvasEvent::Mouse(input) => {
                let covered = self.has_overlay()
                    || matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView);
                if !covered || matches!(input, MouseInput::Release { .. }) {
                    if matches!(input, MouseInput::Press { .. } | MouseInput::Wheel { .. }) {
                        self.shared
                            .update(cx, |shared, _| shared.resume.memory.note_input(pane_id));
                    }
                    self.shared.read(cx).daemon.mouse_input(pane_id, *input);
                }
            }
        }
    }

    fn handle_canvas_scroll(&mut self, pane_id: PaneId, lines: i32, cx: &mut Context<Self>) {
        if lines == 0 {
            return;
        }
        let Some(entry) = self.shared.read(cx).panes.get(&pane_id) else {
            return;
        };
        let viewport = entry.canvas.read(cx).viewport();
        if !viewport.alt_screen() {
            let canvas = entry.canvas.clone();
            canvas.update(cx, |canvas, cx| {
                canvas.scroll_by(lines.saturating_neg(), cx)
            });
            return;
        }
        if self.shared.read(cx).daemon.takes_mouse() {
            // The daemon makes the arrow keys, from the modes the program has when they get there.
            // One that tracks the mouse keeps them: with Shift held there is no history to move.
            if !viewport.key_mode_state().mouse_tracking {
                let input = MouseInput::Wheel {
                    rows: lines,
                    at: MousePosition::default(),
                    mods: KeyModifiers::default(),
                };
                self.shared.update(cx, |shared, _| {
                    shared.resume.memory.note_input(pane_id);
                    shared.daemon.mouse_input(pane_id, input);
                });
            }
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
        self.shared.update(cx, |shared, _| {
            shared.resume.memory.note_input(pane_id);
            shared.daemon.send_input_async(pane_id, bytes);
        });
    }

    fn sync_existing_panes(
        &mut self,
        existing: Vec<PaneSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `None` on an empty tree, where the saved layout picks the selection.
        let keep = Selection::held(&self.tree(cx));
        self.sync_panes(existing, keep, true, window, cx);
    }

    /// Gives each unknown pane a tab, then selects `keep` again, or else what was selected.
    fn sync_panes(
        &mut self,
        existing: Vec<PaneSummary>,
        keep: Option<Selection>,
        for_waiting_tabs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut summary_by_id: HashMap<PaneId, PaneSummary> =
            HashMap::with_capacity(existing.len());
        let mut ordered_ids: Vec<PaneId> = Vec::with_capacity(existing.len());
        let nothing_listed = existing.is_empty();

        for summary in existing {
            let pane_id = summary.pane_id;
            let cols = summary.size.cols.max(1);
            let rows = summary.size.rows.max(1);
            let status = summary.status;
            let elsewhere = self.is_held_elsewhere(pane_id, cx);
            let target_canvas = if elsewhere {
                // Bound and drawn by the window that holds it.
                let panes = &self.shared.read(cx).panes;
                panes.get(&pane_id).map(|entry| entry.canvas.clone())
            } else {
                self.ensure_pane_entry(pane_id, cols, rows, window, cx)
            };
            let effective_status = self.shared.update(cx, |shared, _| {
                if let Some(entry) = shared.panes.get_mut(&pane_id) {
                    entry.status = status;
                    entry.title = summary.title.clone();
                    entry.cwd = summary.cwd.clone();
                }
                shared.effective_pane_status(pane_id)
            });
            if let Some(canvas) = target_canvas {
                canvas.update(cx, |canvas, cx| {
                    canvas.set_pane_status(effective_status, cx);
                });
            }
            if let Some(cwd) = summary.cwd.as_deref() {
                self.watch_path(Path::new(cwd));
            }
            if elsewhere {
                let daemon = &self.shared.read(cx).daemon;
                daemon.attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
                continue;
            }
            ordered_ids.push(pane_id);
            summary_by_id.insert(pane_id, summary);
        }

        // First hydration on connect restores persisted workspace order, colors, collapse flags,
        // pinned tabs, and custom tab/pane names for live panes.
        let mut hydrated_panes: HashSet<PaneId> = HashSet::new();
        if !self.shared.read(cx).persisted_hydrated && self.no_workspaces(cx) {
            let saved_workspaces = self.shared.read(cx).persisted_ui.workspaces.clone();
            let mut saved_active = SavedActive::default();
            for ws in saved_workspaces {
                let key = self.window_for(ws.window, cx);
                let shown = saved_active.shows(key, &self.shared.read(cx).persisted_ui, &ws);
                let ws_color = ws.resolved_color();
                let ws_collapsed = ws.collapsed;
                let mut matched_tabs: Vec<(crate::state_persist::PersistedTab, Vec<PaneId>)> =
                    Vec::new();
                for tab in ws.tabs {
                    let live_panes: Vec<PaneId> = tab
                        .pane_ids
                        .iter()
                        .map(|&raw| PaneId(raw))
                        .filter(|id| summary_by_id.contains_key(id) && !hydrated_panes.contains(id))
                        .collect();
                    if !live_panes.is_empty() {
                        for &id in &live_panes {
                            hydrated_panes.insert(id);
                        }
                        matched_tabs.push((tab, live_panes));
                    }
                }
                let root_path = sanitize_local_cwd(&ws.root_path)
                    .or_else(|| {
                        matched_tabs
                            .first()
                            .and_then(|(_, ids)| ids.first())
                            .and_then(|id| summary_by_id.get(id))
                            .and_then(|s| s.cwd.as_deref())
                            .and_then(sanitize_local_cwd)
                    })
                    .unwrap_or_else(|| self.shared.read(cx).default_cwd.clone());
                self.watch_path(&root_path);
                let ws_name = if !ws.name.trim().is_empty() && ws.name.trim() != "/" {
                    ws.name.clone()
                } else {
                    default_workspace_name(&root_path, self.shared.read(cx).home_dir.as_deref())
                };

                let Some(project_id) =
                    self.add_empty_workspace(key, &ws_name, root_path.clone(), cx)
                else {
                    continue;
                };
                let _ = self.edit_tree_of(key, cx, |tree| {
                    tree.set_project_color(project_id, ws_color)?;
                    tree.set_project_collapsed(project_id, ws_collapsed)
                });
                saved_active.take(key, project_id, ws.active, shown);

                let mut pinned_tab_ids: Vec<TabId> = Vec::new();
                let mut selected_tab = None;
                for (persisted_tab, live_panes) in matched_tabs {
                    self.shared.update(cx, |shared, _| {
                        shared.resume.adopt_tab(&persisted_tab, &live_panes)
                    });
                    let Some(&first_pane) = live_panes.first() else {
                        continue;
                    };
                    let tab_id = self.alloc_tab_id();
                    let initial_title = self.initial_title_for_summary(
                        summary_by_id.get(&first_pane),
                        &root_path,
                        cx,
                    );
                    let live = live_panes.iter().map(|&pane| (pane.0, pane)).collect();
                    if let Some(root) = split_of(&persisted_tab, &live) {
                        // Its terminals then get a tab each, below.
                        if let Err(err) = self.edit_tree_of(key, cx, |tree| {
                            add_split_tab(tree, project_id, tab_id, initial_title, &root)
                        }) {
                            tracing::warn!(error = %err, "could not restore a tab");
                        }
                    }

                    if let Some(custom) = persisted_tab.custom_title {
                        let _ = self
                            .edit_tree_of(key, cx, |tree| tree.rename_tab(tab_id, Some(custom)));
                    }
                    for (raw_pane_id, custom_pane_title) in persisted_tab.pane_titles {
                        let pid = PaneId(raw_pane_id);
                        if live_panes.contains(&pid) {
                            let _ = self.edit_tree_of(key, cx, |tree| {
                                tree.rename_pane(pid, Some(custom_pane_title))
                            });
                        }
                    }
                    if persisted_tab.pinned {
                        pinned_tab_ids.push(tab_id);
                    }
                    if persisted_tab.selected {
                        selected_tab = Some(tab_id);
                    }
                }
                for pinned_id in pinned_tab_ids {
                    let _ = self.edit_tree_of(key, cx, |tree| tree.toggle_pin_tab(pinned_id));
                }
                if let Some(tab_id) = selected_tab {
                    let _ = self.edit_tree_of(key, cx, |tree| tree.select_tab(project_id, tab_id));
                }
                self.queue_recall(project_id, ws.recall, cx);
            }
            self.show_restored(saved_active, cx);
            self.shared
                .update(cx, |shared, _| shared.persisted_hydrated = true);
        }

        if for_waiting_tabs {
            let recorded = self.adopt_recorded(&summary_by_id, cx);
            ordered_ids.retain(|pane_id| !recorded.contains(pane_id));
            let windows = self.app.model.read(cx);
            let placed = |pane| windows.windows().is_placed(pane);
            let unplaced: HashSet<PaneId> = ordered_ids
                .iter()
                .copied()
                .filter(|pane| !placed(*pane))
                .collect();
            self.shared.update(cx, |shared, _| {
                shared
                    .resume
                    .hold_unrecorded(&mut ordered_ids, |pane| !unplaced.contains(&pane))
            });
        }

        if nothing_listed {
            if self.no_workspaces(cx) {
                let cwd =
                    self.new_terminal_cwd(self.shared.read(cx).default_cwd.clone(), None, None, cx);
                self.spawn_pane_request(cwd, None, SpawnPurpose::Initial, cx);
            }
            return;
        }

        let keep = keep.or_else(|| Selection::of(&self.tree(cx)));
        let mut attached_any = false;
        for pane_id in ordered_ids {
            let Some(summary) = summary_by_id.get(&pane_id) else {
                continue;
            };
            let pane_cwd = summary
                .cwd
                .as_deref()
                .and_then(sanitize_local_cwd)
                .unwrap_or_else(|| self.shared.read(cx).default_cwd.clone());

            if !self.is_placed(pane_id, cx) {
                // One learned from the daemon goes by its folder; a resumed one stays with the
                // window that asked.
                let home = if for_waiting_tabs {
                    self.home_of(&pane_cwd, cx)
                } else {
                    self.win.key
                };
                let held = (home != self.win.key)
                    .then(|| Selection::of(&self.tree_of(home, cx)))
                    .flatten();
                let tab_title = self.initial_title_for_summary(Some(summary), &pane_cwd, cx);
                let found = self.find_project_by_path(home, &pane_cwd, cx);
                if let Some(existing_project_id) = found {
                    self.add_tab_to(home, existing_project_id, &tab_title, pane_id, cx);
                } else {
                    let saved_meta = self
                        .shared
                        .read(cx)
                        .persisted_ui
                        .find_workspace_by_root(&pane_cwd)
                        .cloned();
                    let project_name = saved_meta
                        .as_ref()
                        .filter(|ws| !ws.name.trim().is_empty() && ws.name.trim() != "/")
                        .map(|ws| ws.name.clone())
                        .unwrap_or_else(|| {
                            default_workspace_name(
                                &pane_cwd,
                                self.shared.read(cx).home_dir.as_deref(),
                            )
                        });
                    let added =
                        self.add_workspace(home, &project_name, &pane_cwd, &tab_title, pane_id, cx);
                    if let Some((project_id, ws)) = added.zip(saved_meta) {
                        let _ = self.edit_tree_of(home, cx, |tree| {
                            tree.set_project_color(project_id, ws.resolved_color())
                        });
                        let _ = self.edit_tree_of(home, cx, |tree| {
                            tree.set_project_collapsed(project_id, ws.collapsed)
                        });
                    }
                }
                if home != self.win.key {
                    let keyless = held
                        .and_then(|held| self.edit_tree_of(home, cx, |tree| held.restore(tree)));
                    let placed = ModelEvent::Placed {
                        window: home,
                        keyless,
                    };
                    self.tell_other_windows(placed, cx);
                }
            }

            self.refresh_tab_metadata_for_pane(pane_id, cx);
            self.shared
                .read(cx)
                .daemon
                .attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
            attached_any = true;
        }
        if let Some(keep) = keep
            && let Some(pane_id) = self.edit_tree(cx, |tree| keep.restore(tree))
        {
            self.win.keyless_pane = Some(pane_id);
        }
        if for_waiting_tabs {
            self.show_ready_recalls(true, window, cx);
        }

        if attached_any {
            self.reconcile_agent_composer_target(cx);
            self.sync_focus(window, cx);
        }
    }

    fn initial_title_for_summary(
        &self,
        summary: Option<&PaneSummary>,
        fallback_cwd: &Path,
        cx: &App,
    ) -> String {
        let osc = summary
            .and_then(|s| s.title.as_deref())
            .map(|raw| self.shared.read(cx).sanitize(raw));
        let cwd = summary
            .and_then(|s| s.cwd.as_deref())
            .map(|raw| self.sanitize_path(raw, cx));
        let fallback = self.sanitized_tab_fallback_title(fallback_cwd, cx);
        smart_session_title(None, osc.as_deref(), cwd.as_deref(), &fallback)
    }

    fn find_project_by_path(&self, key: WindowKey, path: &Path, cx: &App) -> Option<ProjectId> {
        self.tree_of(key, cx)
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalCanvas>> {
        if let Some(entry) = self.shared.read(cx).panes.get(&pane_id) {
            let canvas = entry.canvas.clone();
            self.bind_canvas(pane_id, &canvas, window, cx);
            return Some(canvas);
        }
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
            self.win.terminal_font.apply_to(&mut canvas, cx);
            canvas.set_copy_on_select(
                self.win
                    .copy_on_select
                    .choice
                    .unwrap_or(text_keys::COPY_ON_SELECT_DEFAULT),
            );
            canvas
        });
        self.bind_canvas(pane_id, &canvas, window, cx);
        let entry = PaneEntry {
            canvas: canvas.clone(),
            told_cwd: false,
            status: PaneStatus::Idle,
            title: None,
            cwd: None,
            last_exit_code: None,
            last_applied_seq: None,
        };
        self.shared
            .update(cx, |shared, _| shared.panes.insert(pane_id, entry));
        Some(canvas)
    }

    fn on_pane_spawned(
        &mut self,
        pane_id: PaneId,
        purpose: SpawnPurpose,
        initial_size: TerminalSize,
        initial_cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.win.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        // A list of terminals may have been faster and given it to another window.
        if !matches!(purpose, SpawnPurpose::Recall { .. }) {
            self.take_from_other_windows(pane_id, cx);
        }
        if matches!(purpose, SpawnPurpose::Recall { .. }) {
            self.place_recalled(pane_id, initial_size, initial_cwd, window, cx);
            return;
        }
        if let SpawnPurpose::Reopen { dead, .. } = purpose {
            self.place_reopened(dead, pane_id, initial_size, initial_cwd, window, cx);
            return;
        }
        let prev_pane = self.tree(cx).active_pane();
        let cols = initial_size.cols.max(1);
        let rows = initial_size.rows.max(1);
        let valid_initial_cwd = initial_cwd
            .as_deref()
            .and_then(Path::to_str)
            .and_then(sanitize_local_cwd);
        self.ensure_pane_entry(pane_id, cols, rows, window, cx);
        self.shared.update(cx, |shared, _| {
            shared.fill_cwd(pane_id, valid_initial_cwd.as_deref())
        });
        if let Some(cwd) = valid_initial_cwd.as_ref() {
            self.watch_path(cwd);
        }

        let effective_cwd =
            valid_initial_cwd.unwrap_or_else(|| self.shared.read(cx).default_cwd.clone());

        match purpose {
            SpawnPurpose::Initial => {
                let saved_meta = (!self.shared.read(cx).persisted_hydrated)
                    .then(|| {
                        self.shared
                            .read(cx)
                            .persisted_ui
                            .find_workspace_by_root(&effective_cwd)
                            .cloned()
                    })
                    .flatten();
                let default_ws_name = default_workspace_name(
                    &effective_cwd,
                    self.shared.read(cx).home_dir.as_deref(),
                );
                let default_tab_title = self.sanitized_tab_fallback_title(&effective_cwd, cx);
                let project_name = saved_meta
                    .as_ref()
                    .filter(|ws| !ws.name.trim().is_empty() && ws.name.trim() != "/")
                    .map(|ws| ws.name.clone())
                    .unwrap_or(default_ws_name);
                let added = self.add_workspace(
                    self.win.key,
                    &project_name,
                    &effective_cwd,
                    &default_tab_title,
                    pane_id,
                    cx,
                );
                if let Some((project_id, ws)) = added.zip(saved_meta) {
                    let _ = self.edit_tree(cx, |tree| {
                        tree.set_project_color(project_id, ws.resolved_color())
                    });
                    let _ = self.edit_tree(cx, |tree| {
                        tree.set_project_collapsed(project_id, ws.collapsed)
                    });
                }
                self.shared
                    .update(cx, |shared, _| shared.persisted_hydrated = true);
            }
            SpawnPurpose::NewTab { project_id } => {
                let tab_title = self.sanitized_tab_fallback_title(&effective_cwd, cx);
                if self.add_tab_to(self.win.key, project_id, &tab_title, pane_id, cx) {
                    let _ =
                        self.edit_tree(cx, |tree| tree.set_project_collapsed(project_id, false));
                } else {
                    let ws_name = default_workspace_name(
                        &effective_cwd,
                        self.shared.read(cx).home_dir.as_deref(),
                    );
                    self.add_workspace(
                        self.win.key,
                        &ws_name,
                        &effective_cwd,
                        &tab_title,
                        pane_id,
                        cx,
                    );
                }
            }
            SpawnPurpose::Split { target_pane, axis } => {
                if self
                    .edit_tree(cx, |tree| tree.split_pane(target_pane, axis, pane_id))
                    .is_err()
                {
                    let tab_title = self.sanitized_tab_fallback_title(&effective_cwd, cx);
                    if let Some(project_id) = self.tree(cx).active_project_id() {
                        self.add_tab_to(self.win.key, project_id, &tab_title, pane_id, cx);
                    } else {
                        let ws_name = default_workspace_name(
                            &effective_cwd,
                            self.shared.read(cx).home_dir.as_deref(),
                        );
                        self.add_workspace(
                            self.win.key,
                            &ws_name,
                            &effective_cwd,
                            &tab_title,
                            pane_id,
                            cx,
                        );
                    }
                }
            }
            SpawnPurpose::NewWorkspace { name, root_path } => {
                self.watch_path(&root_path);
                let tab_title = self.sanitized_tab_fallback_title(&root_path, cx);
                self.add_workspace(self.win.key, &name, &root_path, &tab_title, pane_id, cx);
            }
            SpawnPurpose::Recall { .. } | SpawnPurpose::Reopen { .. } => {}
            SpawnPurpose::Restart { replacing_pane } => {
                self.cleanup_closed_pane_control_plane(replacing_pane, cx);
                if self
                    .edit_tree(cx, |tree| {
                        tree.split_pane(replacing_pane, SplitAxis::Horizontal, pane_id)
                    })
                    .is_ok()
                {
                    self.replace_agent_terminal(replacing_pane, pane_id);
                    let close_outcome = self.edit_tree(cx, |tree| tree.close_pane(replacing_pane));
                    self.discard_pane(replacing_pane, window, cx);
                    if let Ok(ClosePaneOutcome::Promoted {
                        new_active_pane, ..
                    }) = close_outcome
                    {
                        self.refresh_tab_metadata_for_pane(new_active_pane, cx);
                    }
                    self.shared
                        .read(cx)
                        .daemon
                        .close_pane(replacing_pane, false);
                    self.prune_stale_overlays(cx);
                } else {
                    let tab_title = self.sanitized_tab_fallback_title(&effective_cwd, cx);
                    if let Some(project_id) = self.tree(cx).active_project_id() {
                        self.add_tab_to(self.win.key, project_id, &tab_title, pane_id, cx);
                    } else {
                        let ws_name = default_workspace_name(
                            &effective_cwd,
                            self.shared.read(cx).home_dir.as_deref(),
                        );
                        self.add_workspace(
                            self.win.key,
                            &ws_name,
                            &effective_cwd,
                            &tab_title,
                            pane_id,
                            cx,
                        );
                    }
                }
            }
        }

        self.reconcile_agent_composer_target(cx);
        self.evict_hidden_tab_images(Some(window), cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.shared
            .read(cx)
            .daemon
            .attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
        self.shared.read(cx).daemon.list_pane_pids();
        let hold = self
            .shared
            .update(cx, |shared, _| std::mem::take(&mut shared.hold_spawn_save));
        if !hold {
            self.schedule_ui_state_save(cx);
        }
    }

    fn sync_pane_attention(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        let effective = self.shared.read(cx).effective_pane_status(pane_id);
        if let Some(canvas) = self
            .shared
            .read(cx)
            .panes
            .get(&pane_id)
            .map(|entry| entry.canvas.clone())
        {
            canvas.update(cx, |canvas, cx| {
                canvas.set_pane_status(effective, cx);
            });
        }
        self.refresh_tab_metadata_for_pane(pane_id, cx);
    }

    fn sync_all_pane_attention(&mut self, cx: &mut Context<Self>) {
        let pane_ids: Vec<PaneId> = self.shared.read(cx).panes.keys().copied().collect();
        for pane_id in pane_ids {
            self.sync_pane_attention(pane_id, cx);
        }
    }

    fn refresh_tab_metadata_for_pane(&mut self, pane_id: PaneId, cx: &mut App) {
        self.forget_ended_wait(pane_id, cx);
        let target_tab = self
            .tree(cx)
            .projects()
            .iter()
            .flat_map(|project| project.tabs.iter())
            .find(|tab| tab.root.contains_pane(pane_id))
            .map(|tab| (tab.id, tab.active_pane, tab.root.pane_ids()));

        let Some((tab_id, tab_active_pane, tab_pane_ids)) = target_tab else {
            return;
        };

        let cursor_state = aggregate_cursor_state(tab_pane_ids.iter().map(|id| {
            pane_status_to_cursor_state(self.shared.read(cx).effective_pane_status(*id))
        }));

        let resolved_title = self
            .shared
            .read(cx)
            .panes
            .get(&tab_active_pane)
            .and_then(|entry| {
                let osc = entry
                    .title
                    .as_deref()
                    .map(|raw| self.shared.read(cx).sanitize(raw));
                let cwd = entry.cwd.as_deref().map(|raw| self.sanitize_path(raw, cx));
                let resumed = self.resumed_name(tab_active_pane, cx);
                let resolved = smart_session_title(resumed, osc.as_deref(), cwd.as_deref(), "");
                (!resolved.is_empty()).then_some(resolved)
            });

        let _ = self.edit_tree(cx, |tree| {
            tree.set_tab_metadata(tab_id, resolved_title, cursor_state)
        });
    }

    fn active_cwd(&self, cx: &App) -> PathBuf {
        let shared = self.shared.read(cx);
        let pane_cwd = self
            .tree(cx)
            .active_pane()
            .and_then(|pane_id| shared.panes.get(&pane_id))
            .and_then(|p| p.cwd.as_deref());
        let tree = self.tree(cx);
        let project_root = tree.active_project().map(|p| p.root_path.as_path());
        resolve_quick_terminal_cwd(
            pane_cwd,
            project_root,
            shared.home_dir.as_deref(),
            &shared.default_cwd,
        )
    }

    fn pane_cwd_for(&self, pane_id: PaneId, cx: &App) -> PathBuf {
        let shared = self.shared.read(cx);
        let pane_cwd = shared.panes.get(&pane_id).and_then(|p| p.cwd.as_deref());
        let tree = self.tree(cx);
        let project_root = tree
            .projects()
            .iter()
            .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
            .map(|p| p.root_path.as_path());
        resolve_quick_terminal_cwd(
            pane_cwd,
            project_root,
            shared.home_dir.as_deref(),
            &shared.default_cwd,
        )
    }

    fn default_terminal_size(&self, cx: &App) -> TerminalSize {
        if let Some(pane_id) = self.tree(cx).active_pane()
            && let Some(entry) = self.shared.read(cx).panes.get(&pane_id)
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
        let shared = self.shared.read(cx);
        let size = self.default_terminal_size(cx);
        let validated_cwd = cwd
            .to_str()
            .and_then(sanitize_local_cwd)
            .or_else(|| shared.default_cwd.to_str().and_then(sanitize_local_cwd));
        let request = SpawnPaneRequest {
            cwd: validated_cwd.map(|p| p.to_string_lossy().into_owned()),
            shell: self.shell_for_new_terminal(),
            args: Vec::new(),
            env: Vec::new(),
            size,
        };
        shared
            .daemon
            .spawn_pane(request, title, purpose, self.win.key);
    }

    fn action_quick_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_settings(window, cx);
        self.blur_agent_composer();
        self.reconcile_agent_composer_target(cx);
        let project = self.tree(cx).active_project_id();
        let from = self.tree(cx).active_pane();
        let cwd = self.new_terminal_cwd(self.active_cwd(cx), from, project, cx);
        if let Some(project_id) = project {
            self.spawn_pane_request(cwd, None, SpawnPurpose::NewTab { project_id }, cx);
        } else {
            self.spawn_pane_request(cwd, None, SpawnPurpose::Initial, cx);
        }
    }

    fn action_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.action_quick_terminal(window, cx);
    }

    fn action_new_tab_in_project(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_settings(window, cx);
        self.spawn_tab_in_project(project_id, cx);
    }

    /// Asks for the tab and nothing else: a reconnect does this without the person.
    fn spawn_tab_in_project(&mut self, project_id: ProjectId, cx: &mut App) {
        self.blur_agent_composer();
        self.reconcile_agent_composer_target(cx);
        let _ = self.edit_tree(cx, |tree| tree.set_project_collapsed(project_id, false));
        let shared = self.shared.read(cx);
        let active = self.tree(cx).active_project_id() == Some(project_id);
        let from = self.tree(cx).active_pane().filter(|_| active);
        let cwd = if active {
            self.active_cwd(cx)
        } else {
            let tree = self.tree(cx);
            let project_root = tree
                .projects()
                .iter()
                .find(|p| p.id == project_id)
                .map(|p| p.root_path.as_path());
            resolve_quick_terminal_cwd(
                None,
                project_root,
                shared.home_dir.as_deref(),
                &shared.default_cwd,
            )
        };
        let cwd = self.new_terminal_cwd(cwd, from, Some(project_id), cx);
        self.spawn_pane_request(cwd, None, SpawnPurpose::NewTab { project_id }, cx);
    }

    /// Whether a terminal action must be dropped, saying why in the footer.
    fn refuse_while_disconnected(&mut self, cx: &mut Context<Self>) -> bool {
        if self.shared.read(cx).daemon.accepts_pane_ops() {
            return false;
        }
        self.win.notices.offline = true;
        cx.notify();
        true
    }

    fn action_split(&mut self, axis: SplitAxis, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target_pane) = self.tree(cx).active_pane() else {
            self.action_new_tab(window, cx);
            return;
        };
        self.action_split_pane(target_pane, axis, window, cx);
    }

    fn action_split_pane(
        &mut self,
        target_pane: PaneId,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_while_disconnected(cx) {
            return;
        }
        self.leave_settings(window, cx);
        let cwd = self.pane_cwd_for(target_pane, cx);
        self.spawn_pane_request(cwd, None, SpawnPurpose::Split { target_pane, axis }, cx);
    }

    fn action_close_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // On screen, Settings is the active tab: closing closes it, not a terminal under it.
        if self.win.control_plane.settings_shown {
            self.close_settings_tab(window, cx);
            return;
        }
        // Protect single-pane pinned tabs from accidental close until unpinned.
        if let Some(tab) = self.tree(cx).active_tab()
            && tab.pinned
            && tab.pane_count() <= 1
        {
            return;
        }
        let Some(pane_id) = self.tree(cx).active_pane() else {
            return;
        };
        self.request_close(CloseTarget::Pane(pane_id), window, cx);
    }

    fn action_close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(is_pinned) = self
            .tree(cx)
            .projects()
            .iter()
            .flat_map(|p| p.tabs.iter())
            .find(|t| t.id == tab_id)
            .map(|t| t.pinned)
        else {
            return;
        };
        // Protect pinned tabs from accidental close until explicitly unpinned.
        if !is_pinned {
            self.request_close(CloseTarget::Tab(tab_id), window, cx);
        }
    }

    /// Ends every terminal of the tab; whoever calls has asked where asking was due.
    fn close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane_ids) = self
            .tree(cx)
            .projects()
            .iter()
            .flat_map(|p| p.tabs.iter())
            .find(|t| t.id == tab_id)
            .map(|t| t.root.pane_ids())
        else {
            return;
        };
        self.cancel_or_commit_rename_before_close(None, Some(tab_id), None, window, cx);
        let prev_pane = self.tree(cx).active_pane();
        if self.win.hovered_sidebar_tab == Some(tab_id) {
            self.win.hovered_sidebar_tab = None;
        }
        for pane_id in pane_ids {
            let _ = self.edit_tree(cx, |tree| tree.close_pane(pane_id));
            self.discard_pane(pane_id, window, cx);
            self.cleanup_closed_pane_control_plane(pane_id, cx);
            self.shared.read(cx).daemon.close_pane(pane_id, false);
        }
        self.prune_stale_overlays(cx);
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.shared.read(cx).daemon.list_pane_pids();
        self.schedule_ui_state_save(cx);
    }

    fn action_close_workspace(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A workspace without terminals asks nothing of the daemon.
        let has_panes = self
            .tree(cx)
            .projects()
            .iter()
            .any(|p| p.id == project_id && !p.tabs.is_empty())
            || self.shared.read(cx).resume.has_shells(project_id);
        if !has_panes {
            self.close_workspace(project_id, window, cx);
        } else {
            self.request_close(CloseTarget::Workspace(project_id), window, cx);
        }
    }

    /// Ends everything in the workspace; whoever calls has asked where asking was due.
    fn close_workspace(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_or_commit_rename_before_close(Some(project_id), None, None, window, cx);
        if self.win.hovered_sidebar_project == Some(project_id) {
            self.win.hovered_sidebar_project = None;
        }
        let prev_pane = self.tree(cx).active_pane();
        let key = self.win.key;
        let taken = self.app.model.update(cx, |model, cx| {
            self.shared.update(cx, |shared, _| {
                model.edit_tree(key, |tree| {
                    take_workspace(tree, &mut shared.resume, project_id)
                })
            })
        });
        let Some(pane_ids) = taken else {
            return;
        };
        for pane_id in pane_ids {
            self.discard_pane(pane_id, window, cx);
            self.cleanup_closed_pane_control_plane(pane_id, cx);
            self.shared.read(cx).daemon.close_pane(pane_id, false);
        }
        self.prune_stale_overlays(cx);
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.shared.read(cx).daemon.list_pane_pids();
        self.schedule_ui_state_save(cx);
    }

    fn close_pane_local_and_remote(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_while_disconnected(cx) {
            return;
        }
        self.cancel_or_commit_rename_before_close(None, None, Some(pane_id), window, cx);
        let prev_pane = self.tree(cx).active_pane();
        let close_outcome = self.edit_tree(cx, |tree| tree.close_pane(pane_id));
        self.discard_pane(pane_id, window, cx);
        self.cleanup_closed_pane_control_plane(pane_id, cx);
        if let Ok(ClosePaneOutcome::Promoted {
            new_active_pane, ..
        }) = close_outcome
        {
            self.refresh_tab_metadata_for_pane(new_active_pane, cx);
        }
        self.shared.read(cx).daemon.close_pane(pane_id, false);
        self.prune_stale_overlays(cx);
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.shared.read(cx).daemon.list_pane_pids();
        self.schedule_ui_state_save(cx);
    }

    fn action_toggle_pin_tab(&mut self, tab_id: TabId, cx: &mut App) {
        if self
            .edit_tree(cx, |tree| tree.toggle_pin_tab(tab_id))
            .is_ok()
        {
            self.schedule_ui_state_save(cx);
        }
    }

    fn action_toggle_zoom_pane(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_settings(window, cx);
        if self
            .edit_tree(cx, |tree| tree.toggle_zoom_pane(tab_id, pane_id))
            .is_ok()
        {
            self.reconcile_agent_composer_target(cx);
            self.sync_focus(window, cx);
        }
    }

    fn action_toggle_active_pane_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tree(cx).active_tab() {
            let tab_id = tab.id;
            let pane_id = tab.active_pane;
            self.action_toggle_zoom_pane(tab_id, pane_id, window, cx);
        }
    }

    fn action_cycle_workspace_color(&mut self, cx: &mut App) {
        let tree = self.tree(cx);
        let Some(project) = tree.active_project() else {
            return;
        };
        let project_id = project.id;
        let current = project.color;
        let next_idx = WorkspaceColor::ALL
            .iter()
            .position(|&c| c == current)
            .map_or(0, |idx| (idx + 1) % WorkspaceColor::ALL.len());
        if let Some(&next_color) = WorkspaceColor::ALL.get(next_idx)
            && self
                .edit_tree(cx, |tree| tree.set_project_color(project_id, next_color))
                .is_ok()
        {
            self.schedule_ui_state_save(cx);
        }
    }

    fn action_new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_settings(window, cx);
        self.blur_agent_composer();
        self.reconcile_agent_composer_target(cx);
        // A new workspace has no folder of its own yet.
        let from = self.tree(cx).active_pane();
        let cwd = self.new_terminal_cwd(self.active_cwd(cx), from, None, cx);
        let base_name = default_workspace_name(&cwd, self.shared.read(cx).home_dir.as_deref());
        let name = if self
            .tree(cx)
            .projects()
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&base_name))
        {
            let mut n = self.tree(cx).projects().len().saturating_add(1).max(2);
            loop {
                let candidate = format!("Workspace {n}");
                if !self
                    .tree(cx)
                    .projects()
                    .iter()
                    .any(|p| p.name.eq_ignore_ascii_case(&candidate))
                {
                    break candidate;
                }
                n = n.saturating_add(1);
            }
        } else {
            base_name
        };
        self.spawn_pane_request(
            cwd.clone(),
            None,
            SpawnPurpose::NewWorkspace {
                name,
                root_path: cwd,
            },
            cx,
        );
    }

    fn action_restart_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blur_agent_composer();
        self.reconcile_agent_composer_target(cx);
        let Some(active_pane) = self.tree(cx).active_pane() else {
            self.action_new_tab(window, cx);
            return;
        };
        self.request_close(CloseTarget::Restart(active_pane), window, cx);
    }

    fn action_focus_direction(
        &mut self,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.win.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        let prev_pane = self.tree(cx).active_pane();
        let _ = self.edit_tree(cx, |tree| tree.focus_direction(direction));
        self.reconcile_agent_composer_target(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn action_select_tab_index(
        &mut self,
        one_based_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.win.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        let prev_pane = self.tree(cx).active_pane();
        let tree = self.tree(cx);
        let Some(project) = tree.active_project() else {
            return;
        };
        let Some(idx) = one_based_index.checked_sub(1) else {
            return;
        };
        let Some(tab) = project.tabs.get(idx) else {
            return;
        };
        let (project_id, tab_id) = (project.id, tab.id);
        self.leave_settings(window, cx);
        let _ = self.edit_tree(cx, |tree| tree.select_tab(project_id, tab_id));
        self.reconcile_agent_composer_target(cx);
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn scroll_active_pane(&self, command: ScrollCommand, cx: &mut Context<Self>) -> bool {
        let Some(canvas) = self
            .tree(cx)
            .active_pane()
            .and_then(|pane_id| self.shared.read(cx).panes.get(&pane_id))
            .map(|entry| entry.canvas.clone())
        else {
            return false;
        };
        canvas.update(cx, |canvas, cx| canvas.scroll_command(command, cx))
    }

    fn action_copy_active_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(canvas) = self
            .tree(cx)
            .active_pane()
            .and_then(|id| self.shared.read(cx).panes.get(&id))
            .map(|entry| entry.canvas.clone())
        else {
            return false;
        };
        canvas.update(cx, |canvas, cx| canvas.copy_selection(cx))
    }

    fn action_paste_to_active_canvas(&self, cx: &mut Context<Self>) -> bool {
        let Some(canvas) = self
            .tree(cx)
            .active_pane()
            .and_then(|id| self.shared.read(cx).panes.get(&id))
            .map(|entry| entry.canvas.clone())
        else {
            return false;
        };
        canvas.update(cx, |canvas, cx| canvas.paste_from_clipboard(cx))
    }

    fn evict_hidden_tab_images(&self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        let visible: HashSet<PaneId> = self
            .tree(cx)
            .active_tab()
            .map(|tab| tab.root.pane_ids().into_iter().collect())
            .unwrap_or_default();
        let hidden_canvases: Vec<Entity<TerminalCanvas>> = self
            .bound_canvases(cx)
            .filter(|(pane_id, _)| !visible.contains(pane_id))
            .map(|(_, canvas)| canvas)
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
        let shared = self.shared.read(cx);
        let tree = self.tree(cx);
        let Some(tab) = tree.active_tab() else {
            return;
        };
        for pane_id in tab.root.pane_ids() {
            if let Some(entry) = shared.panes.get(&pane_id)
                && entry.canvas.read(cx).viewport().needs_kitty_resync()
            {
                shared.daemon.attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
            }
        }
    }

    fn execute_palette_command(
        &mut self,
        cmd: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.win.palette.close();
        self.leave_settings_for(&cmd, window, cx);
        match cmd {
            PaletteCommand::QuickTerminal => self.action_quick_terminal(window, cx),
            PaletteCommand::SelectAll
            | PaletteCommand::ClearTerminal
            | PaletteCommand::NextTab
            | PaletteCommand::PreviousTab
            | PaletteCommand::LastTab => self.action_palette_text_or_tab(cmd, window, cx),
            PaletteCommand::NewTab => self.action_new_tab(window, cx),
            PaletteCommand::NewWorkspace => self.action_new_workspace(window, cx),
            PaletteCommand::RenameWorkspace => {
                if let Some(project_id) = self.tree(cx).active_project_id() {
                    self.set_sidebar_open(true, cx);
                    self.start_inline_rename(
                        RenameTarget::Workspace(project_id),
                        RenameSurface::Sidebar,
                        window,
                        cx,
                    );
                    cx.notify();
                    return;
                }
            }
            PaletteCommand::RenameTab => {
                if let Some(tab) = self.tree(cx).active_tab() {
                    let tab_id = tab.id;
                    self.set_sidebar_open(true, cx);
                    if let Some(project_id) = self.tree(cx).active_project_id() {
                        let _ = self
                            .edit_tree(cx, |tree| tree.set_project_collapsed(project_id, false));
                    }
                    self.start_inline_rename(
                        RenameTarget::Tab(tab_id),
                        RenameSurface::Sidebar,
                        window,
                        cx,
                    );
                    cx.notify();
                    return;
                }
            }
            PaletteCommand::RenamePane => {
                if let Some(tab) = self.tree(cx).active_tab() {
                    let pane_id = tab.active_pane;
                    let has_pane_header = tab.pane_count() >= 2 || tab.zoomed_pane.is_some();
                    if has_pane_header {
                        self.start_inline_rename(
                            RenameTarget::Pane(pane_id),
                            RenameSurface::PaneHeader,
                            window,
                            cx,
                        );
                        cx.notify();
                        return;
                    }
                    // Single-pane unzoomed tab has no pane header bar: rename the active tab cleanly in Sidebar.
                    let tab_id = tab.id;
                    self.set_sidebar_open(true, cx);
                    if let Some(project_id) = self.tree(cx).active_project_id() {
                        let _ = self
                            .edit_tree(cx, |tree| tree.set_project_collapsed(project_id, false));
                    }
                    self.start_inline_rename(
                        RenameTarget::Tab(tab_id),
                        RenameSurface::Sidebar,
                        window,
                        cx,
                    );
                    cx.notify();
                    return;
                }
            }
            PaletteCommand::TogglePinTab => {
                if let Some(tab) = self.tree(cx).active_tab() {
                    let tab_id = tab.id;
                    self.action_toggle_pin_tab(tab_id, cx);
                }
            }
            PaletteCommand::CycleWorkspaceColor => self.action_cycle_workspace_color(cx),
            PaletteCommand::SplitRight => self.action_split(SplitAxis::Horizontal, window, cx),
            PaletteCommand::SplitDown => self.action_split(SplitAxis::Vertical, window, cx),
            PaletteCommand::TogglePaneZoom => self.action_toggle_active_pane_zoom(window, cx),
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
                self.toggle_sidebar(window, cx);
            }
            PaletteCommand::ToggleSystemMonitor => {
                self.toggle_monitor_modal(window, cx);
                cx.notify();
                return;
            }
            PaletteCommand::HookInspector => {
                self.open_hook_inspector(window, cx);
                cx.notify();
                return;
            }
            PaletteCommand::NextWaitingTab => {
                self.go_to_next_waiting(None, JumpTrigger::Enter, window, cx);
            }
            PaletteCommand::PendingAsksHub => {
                self.open_asks_hub(window, cx);
                cx.notify();
                return;
            }
            PaletteCommand::ToggleAgentView => {
                self.toggle_surface_mode(window, cx);
                cx.notify();
                return;
            }
            PaletteCommand::SettingsAndTools => {
                self.open_settings(window, cx);
                cx.notify();
                return;
            }
            PaletteCommand::ResumeHere => {
                if let Some(pane_id) = self.tree(cx).active_pane() {
                    self.resume_here(pane_id, cx);
                }
            }
            PaletteCommand::ResumeAll => self.resume_all(cx),
            PaletteCommand::DismissResume => {
                if let Some(pane_id) = self.tree(cx).active_pane() {
                    self.dismiss_resume(pane_id, cx);
                }
            }
            PaletteCommand::About => {
                self.show_about(window, cx);
            }
            PaletteCommand::RestartDaemon => {
                self.open_daemon_restart(window, cx);
                cx.notify();
                return;
            }
            PaletteCommand::ShowNotices => self.open_notices(window, cx),
            PaletteCommand::RefreshControlPlane => {
                self.refresh_control_plane(cx);
            }
            PaletteCommand::FindInTerminal => {
                if matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView) {
                    self.set_surface_mode(SurfaceMode::Terminal, window, cx);
                }
                self.open_find_bar(window, cx);
            }
            PaletteCommand::RestartShell => self.action_restart_shell(window, cx),
            PaletteCommand::BiggerText => self.run_font_command(FontCommand::Bigger, cx),
            PaletteCommand::SmallerText => self.run_font_command(FontCommand::Smaller, cx),
            PaletteCommand::DefaultTextSize => {
                self.run_font_command(FontCommand::DefaultSize, cx);
            }
        }
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// Gives a terminal shown without the keyboard the keyboard, and sends `keystroke` again so
    /// that it arrives there. `false` when that terminal is not what is on screen.
    fn hand_keyboard_over(
        &mut self,
        pane_id: PaneId,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.tree(cx).active_pane() != Some(pane_id)
            || !self.shared.read(cx).panes.contains_key(&pane_id)
            || self.has_modal_or_inline_focus()
            || !matches!(self.win.control_plane.surface_mode, SurfaceMode::Terminal)
        {
            return false;
        }
        self.focus_active_canvas(window, cx);
        let mut keystroke = keystroke.clone();
        // A shortcut never types, whatever character the platform gave its key. Windows reports
        // AltGr, which does type, as Control.
        let mods = keystroke.modifiers;
        if mods.platform || (mods.control && !cfg!(target_os = "windows")) {
            keystroke.key_char = None;
        }
        window.defer(cx, move |window, cx| {
            window.dispatch_keystroke(keystroke, cx);
        });
        true
    }

    /// Every key passes here before the terminal. One that closed or answered something, or
    /// was pressed while a dialog awaited its answer, is guarded here, so that its repeats do
    /// not reach what was behind.
    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        // A dialog that awaits an answer closed the rest, so what is open or focused now is
        // newer.
        let aimed = self.has_modal_or_inline_focus()
            || self.win.agent_composer_focused
            || self.win.agent_peer_filter_focused;
        // Aimed at a dialog that has just closed on its answer.
        if self
            .win
            .enter_repeat_guard
            .late_for_answer(key, mods, aimed, Instant::now())
        {
            self.win
                .enter_repeat_guard
                .arm_pressed(key, Instant::now(), cx.compositor_name());
            cx.stop_propagation();
            return;
        }
        let awaited = self.awaits_answer();
        let typing = self.win.agent_composer_focused;
        let open: Vec<bool> = self.open_to_keys().collect();
        self.route_key_down(event, window, cx);
        let closed = open
            .into_iter()
            .zip(self.open_to_keys())
            .any(|(was, is)| was && !is);
        if awaited || self.awaits_answer() || closed {
            self.win
                .enter_repeat_guard
                .arm_pressed(key, Instant::now(), cx.compositor_name());
        } else if !typing && self.win.agent_composer_focused {
            // The key that took the typing to the message box must not also send from it.
            self.win
                .enter_repeat_guard
                .arm_once(key, Instant::now(), cx.compositor_name());
        }
    }

    fn route_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let mods = &ks.modifiers;
        let key = ks.key.as_str();
        let arrow_repeats = self
            .win
            .arrow_down
            .repeats(key, event.is_held, Instant::now());

        // 0. Escape cancels an active live-reordering drag and restores pre-drag order cleanly.
        if key == "escape" && self.win.live_drag.is_some() {
            self.cancel_live_drag(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        let now = Instant::now();
        let closed_by_it = self.win.enter_repeat_guard.drops(key, event.is_held, now);
        if self.win.decision_key.drops(key, event.is_held, now) || closed_by_it {
            cx.stop_propagation();
            return;
        }
        // A shortcut is how the keyboard asks for a tab; plain typing is not.
        if (mods.platform || mods.control)
            && let Some(pane_id) = self.win.keyless_pane.take()
            && self.hand_keyboard_over(pane_id, &event.keystroke, window, cx)
        {
            cx.stop_propagation();
            return;
        }
        self.win.presses = self.win.presses.wrapping_add(1);

        // Holding the inspector shortcut must not open and close it over and over.
        if event.is_held && is_hook_inspector_shortcut(mods, key) {
            cx.stop_propagation();
            return;
        }

        if self.handle_dismiss_key(key, mods.shift, event.is_held, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.handle_confirmation_key(key, mods.shift, event.is_held, window, cx)
            || self.handle_quota_key(key, mods.shift, event.is_held, window, cx)
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // 1. Inline rename captures all typing, Enter, Esc, Backspace, Delete, Select All, and Paste.
        if self.win.inline_rename.is_some() {
            match key {
                "escape" => {
                    self.cancel_inline_rename(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" => {
                    self.commit_inline_rename(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "backspace" | "delete" => {
                    if let Some(rename) = self.win.inline_rename.as_mut() {
                        if mods.platform || mods.control {
                            rename.clear();
                        } else {
                            rename.pop_char();
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "left" | "right" | "home" | "end" => {
                    if let Some(rename) = self.win.inline_rename.as_mut()
                        && rename.clear_selection()
                    {
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {
                    if is_text_select_all_shortcut(mods, key) {
                        if let Some(rename) = self.win.inline_rename.as_mut()
                            && rename.select_all()
                        {
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if is_text_paste_shortcut(mods, key) {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                            && let Some(rename) = self.win.inline_rename.as_mut()
                            && rename.push_str(&text)
                        {
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                        && !text.chars().all(is_disallowed_ui_char)
                        && let Some(rename) = self.win.inline_rename.as_mut()
                        && rename.push_str(text)
                    {
                        cx.notify();
                    }
                    if !ks.is_modifier_key() {
                        cx.stop_propagation();
                    }
                    return;
                }
            }
        }

        if self.handle_notice_key(key, mods.shift, event.is_held, window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // 2. Floating context menu captures Escape and blocks stray typing into terminal.
        if self.win.context_menu.is_some() {
            if key == "escape" {
                self.dismiss_context_menu(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if !ks.is_modifier_key() {
                cx.stop_propagation();
            }
            return;
        }

        // 3. Command Palette modal captures keyboard navigation and query editing.
        if self.win.palette.open {
            if text_keys::is_palette_shortcut(mods, key) {
                self.win.palette.close();
                self.sync_focus(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            match key {
                "escape" => {
                    self.win.palette.close();
                    self.sync_focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" => {
                    self.win.palette.move_up();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" => {
                    self.win.palette.move_down();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" => {
                    if let Some(cmd) = self.win.palette.selected_command() {
                        self.execute_palette_command(cmd, window, cx);
                    } else {
                        self.win.palette.close();
                        self.sync_focus(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "backspace" => {
                    self.win.palette.pop_char();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {
                    if is_text_paste_shortcut(mods, key) {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            self.win.palette.push_str(&text);
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                        && !text.chars().all(is_disallowed_ui_char)
                    {
                        self.win.palette.push_str(text);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
            }
        }

        if self.win.control_plane.inspector_open {
            self.handle_hook_inspector_key(event, window, cx);
            return;
        }

        // Paging the exact command never moves the selection or types into the deny reason.
        if self.win.control_plane.asks_hub.open
            && matches!(key, "pageup" | "pagedown")
            && self
                .win
                .exact_view
                .scroll_page(ExactSurface::AsksHub, key == "pagedown")
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // 4. Pending Asks Hub modal captures navigation, CAS approve/deny, inspect, jump, and Esc.
        if self.win.control_plane.asks_hub.open {
            if self.win.asks_hub_deny.editing().is_some() {
                let Some(editing_ask_id) = self.sync_asks_hub_deny_reason_editing(cx) else {
                    // Target ask disappeared, changed, or became non-actionable while editing:
                    // cancel editing + clear draft and swallow this keystroke so text input never
                    // leaks into a hub shortcut (`s`/`n`/`v`/`Enter`).
                    if !ks.is_modifier_key() {
                        cx.stop_propagation();
                    }
                    cx.notify();
                    return;
                };
                match key {
                    "escape" => {
                        self.end_asks_hub_deny_reason_editing();
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "enter" => {
                        self.win.decision_key.arm_decision(
                            key,
                            Instant::now(),
                            cx.compositor_name(),
                        );
                        if !event.is_held
                            && !mods.function
                            && !mods.control
                            && !mods.platform
                            && !mods.alt
                            && !mods.shift
                            && self.win.control_plane.asks_hub.selected_ask_id.as_deref()
                                == Some(editing_ask_id.as_str())
                            && self.ask_is_actionable(&editing_ask_id, cx)
                        {
                            self.resolve_ask_decision(&editing_ask_id, ApprovalDecision::Deny, cx);
                        } else if self.win.control_plane.asks_hub.selected_ask_id.as_deref()
                            != Some(editing_ask_id.as_str())
                            || !self.ask_is_actionable(&editing_ask_id, cx)
                        {
                            self.cancel_asks_hub_deny_reason_editing();
                        }
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "backspace" | "delete" => {
                        if mods.platform || mods.control {
                            self.win.control_plane.asks_hub.clear_deny_reason_draft();
                        } else {
                            self.pop_deny_reason_char();
                        }
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    _ => {
                        if is_text_paste_shortcut(mods, key) {
                            if let Some(text) =
                                cx.read_from_clipboard().and_then(|item| item.text())
                                && self.append_deny_reason_text(&text)
                            {
                                cx.notify();
                            }
                            cx.stop_propagation();
                            return;
                        }
                        if !mods.control
                            && !mods.platform
                            && !mods.alt
                            && let Some(text) = ks.key_char.as_deref()
                            && self.append_deny_reason_text(text)
                        {
                            cx.notify();
                        }
                        if !ks.is_modifier_key() {
                            cx.stop_propagation();
                        }
                        return;
                    }
                }
            }

            if key == "escape"
                || (is_chrome_primary_modifier(mods) && key.eq_ignore_ascii_case("j"))
            {
                self.close_asks_hub(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            match key {
                "up" | "down" => {
                    if !arrow_repeats {
                        self.win.asks_hub_deny.act();
                    }
                    if key == "up" {
                        self.win
                            .control_plane
                            .select_prev_ask(&self.shared.read(cx).control_plane);
                    } else {
                        self.win
                            .control_plane
                            .select_next_ask(&self.shared.read(cx).control_plane);
                    }
                    self.scroll_asks_hub_to_selected(cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" => {
                    if self.win.asks_hub_deny.shortcut(key) == Some(HubShortcut::Jump)
                        && let Some(pane_id) = self
                            .win
                            .control_plane
                            .selected_ask(&self.shared.read(cx).control_plane)
                            .and_then(|ask| ask.pane_id)
                            .filter(|pid| self.tree(cx).contains_pane(*pid))
                    {
                        self.jump_to_pane(pane_id, JumpTrigger::Enter, window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {
                    if !event.is_held
                        && !mods.function
                        && !mods.control
                        && !mods.platform
                        && !mods.alt
                        && !mods.shift
                        && let Some(shortcut) =
                            self.win.asks_hub_deny.shortcut(&key.to_ascii_lowercase())
                    {
                        let selected = self
                            .win
                            .control_plane
                            .selected_ask(&self.shared.read(cx).control_plane)
                            .map(|a| a.ask_id.clone());
                        if matches!(shortcut, HubShortcut::Approve | HubShortcut::Deny) {
                            // Also when the decision is refused: a held key does not retry.
                            self.win.decision_key.arm_decision(
                                &key.to_ascii_lowercase(),
                                Instant::now(),
                                cx.compositor_name(),
                            );
                        }
                        match (shortcut, selected) {
                            (HubShortcut::Approve, Some(ask_id)) => {
                                self.resolve_ask_decision(&ask_id, ApprovalDecision::Approve, cx);
                            }
                            (HubShortcut::Deny, Some(ask_id)) => {
                                self.resolve_ask_decision(&ask_id, ApprovalDecision::Deny, cx);
                            }
                            (HubShortcut::Inspect, Some(ask_id)) => {
                                self.win.control_plane.toggle_inspect_ask(
                                    &self.shared.read(cx).control_plane,
                                    &ask_id,
                                );
                            }
                            (HubShortcut::Dismiss, Some(ask_id)) => {
                                self.ask_dismiss_questions(Some(&ask_id), cx);
                            }
                            (HubShortcut::DismissOld, _) => self.ask_dismiss_questions(None, cx),
                            _ => {}
                        }
                        cx.notify();
                    }
                    if !ks.is_modifier_key() {
                        cx.stop_propagation();
                    }
                    return;
                }
            }
        }

        // 5. Settings takes the keys, and gives back the shortcuts that lead elsewhere.
        if self.win.control_plane.settings_shown
            && !self.win.monitor_modal_open
            && self.handle_settings_key(ks, window, cx)
        {
            if !ks.is_modifier_key() {
                cx.stop_propagation();
            }
            cx.notify();
            return;
        }

        // 6. System Monitor modal captures Escape and toggle shortcut cleanly.
        if self.win.monitor_modal_open {
            if key == "escape"
                || (is_chrome_secondary_shift_modifier(mods) && key.eq_ignore_ascii_case("m"))
            {
                self.win.monitor_modal_open = false;
                self.sync_focus(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if !ks.is_modifier_key() {
                cx.stop_propagation();
            }
            return;
        }

        // 5. Global desktop workspace shortcuts (`Cmd` on macOS, `Ctrl+Shift` / `Ctrl+Alt` on
        // Linux/Windows so raw `Ctrl+W/D/B/F/K/T/N/C` always pass untouched to shell/tmux/vim).
        // When `AgentView` is active, terminal-pane shortcuts are strictly blocked so keystrokes
        // never mutate or paste into a hidden PTY behind the control-plane surface.
        let in_agent_view = matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView);

        if in_agent_view
            && matches!(key, "pageup" | "pagedown")
            && self
                .win
                .exact_view
                .scroll_page(ExactSurface::AgentView, key == "pagedown")
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if !in_agent_view
            && let Some(command) = scroll_shortcut(mods, key)
            && self.scroll_active_pane(command, cx)
        {
            cx.stop_propagation();
            return;
        }

        if self.handle_tab_step_key(mods, key, window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if is_chrome_focus_modifier(mods) {
            let dir = match key {
                "left" => Some(SplitDirection::Left),
                "right" => Some(SplitDirection::Right),
                "up" => Some(SplitDirection::Up),
                "down" => Some(SplitDirection::Down),
                _ => None,
            };
            if let Some(direction) = dir {
                if !in_agent_view {
                    self.action_focus_direction(direction, window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
        }

        if is_chrome_secondary_shift_modifier(mods) {
            match key.to_ascii_lowercase().as_str() {
                "d" => {
                    if !in_agent_view {
                        self.action_split(SplitAxis::Vertical, window, cx);
                        self.sync_focus(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "n" => {
                    self.action_new_workspace(window, cx);
                    self.sync_focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "r" => {
                    if !in_agent_view {
                        self.action_restart_shell(window, cx);
                        self.sync_focus(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "z" => {
                    if !in_agent_view {
                        self.action_toggle_active_pane_zoom(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "u" => {
                    if !event.is_held {
                        self.go_to_next_waiting(None, JumpTrigger::Direct, window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "m" => {
                    self.toggle_monitor_modal(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "h" => {
                    self.open_hook_inspector(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "l" if in_agent_view => {
                    self.open_quota(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "v" => {
                    // A held chord would flip the screen back and forth.
                    if !event.is_held {
                        self.toggle_surface_mode(window, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }

        // Font zoom (`Cmd/Ctrl+Plus`, `Cmd/Ctrl+Minus`, `Cmd/Ctrl+0`).
        if let Some(command) = font_zoom_command(mods, key) {
            self.run_font_command(command, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if text_keys::is_palette_shortcut(mods, key) {
            self.close_transient_overlays(cx);
            self.win.palette.open_fresh();
            self.sync_focus(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if is_chrome_primary_modifier(mods) {
            if let Some(tab_index) = parse_tab_shortcut_index(key) {
                self.action_tab_number(tab_index, window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            match key.to_ascii_lowercase().as_str() {
                "n" => {
                    self.action_quick_terminal(window, cx);
                    self.sync_focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "k" => {
                    if !in_agent_view {
                        self.action_clear(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "a" => {
                    if !in_agent_view {
                        self.action_select_all(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "j" => {
                    self.toggle_asks_hub(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                k if is_settings_shortcut_key(k) => {
                    self.toggle_settings(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "f" => {
                    if !in_agent_view {
                        self.toggle_find_bar(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "b" => {
                    self.toggle_sidebar(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "t" => {
                    self.action_new_tab(window, cx);
                    self.sync_focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "w" => {
                    if !in_agent_view {
                        self.action_close_active_pane(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "d" => {
                    if !in_agent_view {
                        self.action_split(SplitAxis::Horizontal, window, cx);
                        self.sync_focus(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "c" => {
                    if in_agent_view {
                        cx.stop_propagation();
                        return;
                    }
                    let copied = self.action_copy_active_selection(cx);
                    if copied || !cfg!(target_os = "macos") {
                        cx.stop_propagation();
                        return;
                    }
                }
                "v" => {
                    if in_agent_view {
                        if self.win.agent_composer_focused && self.paste_into_agent_composer(cx) {
                            cx.notify();
                        }
                        if self.agent_peer_filter_captures_keys()
                            && let Some(text) =
                                cx.read_from_clipboard().and_then(|item| item.text())
                            && self.win.agent_peer_filter.push_str(&text)
                        {
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if self.win.find_bar.open {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                            && self.win.find_bar.push_str(&text)
                        {
                            self.find_changed(find::When::AfterPause, cx);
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

        if in_agent_view && self.handle_agents_page_key(event, window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // The peer list keys work from the filter too, never from the composer.
        if in_agent_view
            && self.win.agents_page == AgentsPage::Peers
            && !self.win.agent_composer_focused
            && !mods.modified()
            && matches!(key, "up" | "down" | "right" | "enter" | "escape")
            && self.handle_peer_cursor_key(key, event.is_held, window, cx)
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // The Agent View peer filter captures typing only while focused.
        if in_agent_view && self.agent_peer_filter_captures_keys() {
            match key {
                "escape" => {
                    if self.win.agent_peer_filter.query.is_empty() {
                        self.win.agent_peer_filter_focused = false;
                    } else {
                        self.win.agent_peer_filter.query.clear();
                    }
                }
                "enter" | "tab" => {}
                "backspace" | "delete" => {
                    if mods.platform || mods.control {
                        self.win.agent_peer_filter.query.clear();
                    } else {
                        self.win.agent_peer_filter.pop_char();
                    }
                }
                _ => {
                    if is_text_paste_shortcut(mods, key) {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            self.win.agent_peer_filter.push_str(&text);
                        }
                    } else if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                    {
                        self.win.agent_peer_filter.push_str(text);
                    }
                    if ks.is_modifier_key() {
                        return;
                    }
                }
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // 6. Page 2 Agent View bottom composer captures typing ONLY when explicitly focused,
        // in `SurfaceMode::AgentView`, and with no transient overlay open (handled above).
        // Pasted input never auto-executes; sending requires an unmodified non-held `Enter`.
        if in_agent_view && self.win.agent_composer_focused {
            if self.redactor.is_none()
                || !matches!(
                    self.shared.read(cx).daemon_state,
                    DaemonConnectionState::Connected
                )
            {
                self.blur_agent_composer();
                if !ks.is_modifier_key() {
                    cx.stop_propagation();
                }
                cx.notify();
                return;
            }
            self.reconcile_agent_composer_target(cx);
            if !self.win.agent_composer_focused || self.win.agent_composer_target.is_none() {
                if !ks.is_modifier_key() {
                    cx.stop_propagation();
                }
                cx.notify();
                return;
            }
            match key {
                "escape" => {
                    self.blur_agent_composer();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" => {
                    if !event.is_held
                        && !mods.function
                        && !mods.control
                        && !mods.platform
                        && !mods.alt
                        && !mods.shift
                    {
                        if let Some(expected_target) = self.win.agent_composer_target {
                            if self.send_agent_composer_input(expected_target, cx) {
                                cx.notify();
                            }
                        } else {
                            self.clear_agent_composer();
                            cx.notify();
                        }
                    }
                    cx.stop_propagation();
                    return;
                }
                "backspace" | "delete" => {
                    let had_notice = self.win.agent_composer_notice.take().is_some();
                    let changed = if mods.platform || mods.control {
                        let had = !self.win.agent_composer_draft.is_empty();
                        self.win.agent_composer_draft.clear();
                        had
                    } else {
                        self.win.agent_composer_draft.pop().is_some()
                    };
                    if changed || had_notice {
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "tab" => {
                    cx.stop_propagation();
                    return;
                }
                _ => {
                    if is_text_paste_shortcut(mods, key) {
                        if self.paste_into_agent_composer(cx) {
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                    {
                        match append_composer_input(&mut self.win.agent_composer_draft, text) {
                            ComposerInputOutcome::Appended => {
                                self.win.agent_composer_notice = None;
                                cx.notify();
                            }
                            ComposerInputOutcome::LimitReached => {
                                self.win.agent_composer_notice =
                                    Some(SharedString::from("Composer limit (4 KiB) reached"));
                                cx.notify();
                            }
                            ComposerInputOutcome::Ignored => {}
                        }
                    }
                    if !ks.is_modifier_key() {
                        cx.stop_propagation();
                    }
                    return;
                }
            }
        }

        // 7. Floating terminal find bar keyboard editing when open.
        if self.win.find_bar.open {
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
                    if self.win.find_bar.pop_char() {
                        self.find_changed(find::When::AfterPause, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {
                    if is_text_paste_shortcut(mods, key) {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                            && self.win.find_bar.push_str(&text)
                        {
                            self.find_changed(find::When::AfterPause, cx);
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                        && !text.chars().all(is_disallowed_ui_char)
                        && self.win.find_bar.push_str(text)
                    {
                        self.find_changed(find::When::AfterPause, cx);
                        cx.notify();
                    }
                    if !ks.is_modifier_key() {
                        cx.stop_propagation();
                    }
                }
            }
        }

        // 7. All remaining terminal keystrokes (including IME / dead-key composition) propagate
        // untouched to the focused `TerminalCanvas`.
    }

    /// Whether the peer of that name is open; `None` when it is not in the list.
    fn peer_open(&self, name: &str, cx: &App) -> Option<bool> {
        self.shared
            .read(cx)
            .control_plane
            .mthop_peers
            .iter()
            .find(|peer| peer.name == name)
            .map(|peer| peer.status != MthopPeerStatus::Offline)
    }

    /// The peers as the Agent View shows them, sanitised.
    fn agent_peer_items(&self, cx: &App) -> Vec<AgentPeerItem> {
        let shared = self.shared.read(cx);
        let mut questions: HashMap<&str, Vec<AskedQuestion>> = HashMap::new();
        for ask in &shared.control_plane.pending_asks {
            if let Some((asker, asked)) =
                agent_question_parties(ask, &shared.control_plane.mthop_peers)
            {
                let text = shared.question_texts.get(&ask.ask_id);
                questions.entry(asker).or_default().push(AskedQuestion {
                    asked: text.map(|text| text.asked.clone()).unwrap_or_default(),
                    asked_open: self.peer_open(asked, cx),
                    sent_at_ms: ask.created_at_ms,
                    first_line: text.map(|text| text.first_line.clone()).unwrap_or_default(),
                });
            }
        }

        shared
            .control_plane
            .mthop_peers
            .iter()
            .enumerate()
            .map(|(index, peer)| {
                let sanitized_name = shared.sanitize(&peer.name);
                let name = if sanitized_name.trim().is_empty() {
                    SharedString::from("peer")
                } else {
                    SharedString::from(sanitized_name)
                };
                let agent = peer
                    .agent
                    .as_deref()
                    .map(|raw| shared.sanitize(raw))
                    .filter(|s| !s.trim().is_empty())
                    .map(SharedString::from);
                let place = shared.control_plane.mthop_places.get(index);
                let link = match place.map(|place| place.location) {
                    None => PeerLink::Unknown,
                    Some(MthopPeerLocation::InPane(pane_id))
                        if self.tree(cx).contains_pane(pane_id) =>
                    {
                        PeerLink::InPane {
                            pane_id,
                            title: SharedString::from(self.pane_display_title(pane_id, cx)),
                        }
                    }
                    Some(MthopPeerLocation::InPane(_)) => PeerLink::NotHere,
                    Some(MthopPeerLocation::Outside) => PeerLink::Outside,
                    Some(MthopPeerLocation::Closed) => match place.and_then(|place| place.resume) {
                        None => PeerLink::Closed,
                        Some(session) => session
                            .blocked
                            .map_or(PeerLink::Resumable, PeerLink::Unresumable),
                    },
                };
                let forgettable = matches!(
                    link,
                    PeerLink::Closed | PeerLink::Resumable | PeerLink::Unresumable(_)
                ) && name.as_ref() == peer.name
                    && is_forgettable_name(&peer.name);
                let asked = questions.get(peer.name.as_str()).cloned();
                let asked = asked.unwrap_or_default();
                AgentPeerItem {
                    forgettable,
                    key: place.map_or(0, |place| place.key),
                    link,
                    name,
                    agent,
                    status: peer.status,
                    pending_messages: peer.pending_messages,
                    needs_reply_count: peer.needs_reply_count,
                    awaiting_reply_count: u32::try_from(asked.len()).unwrap_or(u32::MAX),
                    asked,
                    last_used_at_ms: peer.last_used_at_ms,
                }
            })
            .collect()
    }

    fn build_tab_subline(
        &self,
        tab: &TabState,
        project: &ProjectState,
        display_title: &str,
        badge: SessionBadgeKind,
        cx: &App,
    ) -> (Option<SharedString>, SharedString) {
        let tab_cwd = self.pane_cwd_or_project(tab.active_pane, project, cx);
        let git_branch = self
            .git_snapshot_for_path(&tab_cwd, cx)
            .map(|summary| summary.head_label);
        let folded_path = self.sanitize_path(&tab_cwd.to_string_lossy(), cx);
        let foreground_proc = self
            .monitor_state
            .foreground_process(tab.active_pane)
            .map(|raw| self.shared.read(cx).sanitize(raw));
        resolve_tab_subline(
            display_title,
            git_branch.as_deref(),
            &folded_path,
            foreground_proc.as_deref(),
            badge,
        )
    }

    fn build_titlebar_state(
        &self,
        is_fullscreen: bool,
        window_width: f32,
        cx: &App,
    ) -> TitlebarState {
        let shared = self.shared.read(cx);
        let (active_workspace, active_tab) = match self.tree(cx).active_project() {
            Some(project) => {
                let ws_name = SharedString::from(shared.sanitize(&project.name));
                let tab_name = project
                    .tabs
                    .iter()
                    .find(|t| t.id == project.active_tab)
                    .map(|tab| SharedString::from(self.tab_display_title(tab, project, cx)));
                (Some(ws_name), tab_name)
            }
            None => (None, None),
        };
        // The breadcrumb names what is on screen.
        let (active_workspace, active_tab) = if self.win.control_plane.settings_shown {
            (None, Some(SharedString::from("Settings")))
        } else {
            (active_workspace, active_tab)
        };
        TitlebarState {
            sidebar_open: self.win.sidebar_open,
            waiting: self.any_pane_waiting(cx),
            is_fullscreen,
            window_width,
            active_workspace,
            active_tab,
            surface_mode: self.win.control_plane.surface_mode,
            pending_asks_count: shared.control_plane.actionable_ask_count(),
            highest_ask_priority: shared.control_plane.highest_priority(),
            asks_hub_open: self.win.control_plane.asks_hub.open,
            settings_shown: self.win.control_plane.settings_shown,
            update: self.app.model.read(cx).updates().notice(),
        }
    }

    fn build_asks_hub_item(
        &self,
        ask: &PendingAskSummary,
        selected_id: Option<&str>,
        expanded_id: Option<&str>,
        cx: &App,
    ) -> AsksHubAskItem {
        let shared = self.shared.read(cx);
        let resolvable = is_ask_resolvable(ask);
        let in_flight = ask
            .approval_id
            .is_some_and(|id| shared.control_plane.is_resolution_in_flight(id));
        let live_pane_id = ask.pane_id.filter(|pid| self.tree(cx).contains_pane(*pid));
        let pane_label =
            live_pane_id.map(|pid| SharedString::from(self.pane_display_title(pid, cx)));
        let parties = agent_question_parties(ask, &shared.control_plane.mthop_peers);
        let question = parties.map(|(asker, asked)| AgentQuestion {
            asker: SharedString::from(shared.sanitize(asker)),
            asked: SharedString::from(shared.sanitize(asked)),
            asked_open: self.peer_open(asked, cx),
            age: format_age(unix_now_ms(), ask.created_at_ms).map(SharedString::from),
        });
        let expanded = expanded_id == Some(ask.ask_id.as_str());
        let is_hook = ask.source == PendingAskSource::HookApproval;
        let text = card_text(
            |raw| shared.sanitize_control_plane_multiline(raw),
            &ask.title,
            &ask.detail,
            is_hook,
            shared.truncated_ask_ids.contains(&ask.ask_id),
        );
        // A question between agents is titled from its parties.
        let title = if question.is_some() {
            SharedString::default()
        } else if text.title.trim().is_empty() {
            SharedString::from("Pending ask")
        } else {
            SharedString::from(text.title)
        };
        // The expanded payload replaces the summary.
        let summary_detail = if expanded {
            SharedString::default()
        } else if is_hook {
            SharedString::from(text.preview)
        } else {
            SharedString::from(shared.sanitize(&ask.detail))
        };
        let reason = SharedString::from(text.reason);
        let payload_may_be_truncated = text.cut;
        let expanded_detail = if expanded {
            SharedString::from(text.detail)
        } else {
            SharedString::from("")
        };
        let sha256_short_prefix =
            format_sha256_short_prefix(ask.payload_sha256).map(SharedString::from);

        AsksHubAskItem {
            ask_id: ask.ask_id.clone(),
            priority: ask.priority,
            source: ask.source,
            risk_level: ask.risk_level,
            pane_id: live_pane_id,
            pane_label,
            title,
            reason,
            summary_detail,
            expanded_detail,
            payload_may_be_truncated,
            sha256_short_prefix,
            resolvable,
            in_flight,
            selected: selected_id == Some(ask.ask_id.as_str()),
            expanded,
            exact: ask
                .approval_id
                .filter(|_| resolvable)
                .and_then(|id| self.win.exact_view.content(id).cloned()),
            question,
        }
    }

    fn build_asks_hub_feedback(&self, cx: &App) -> Option<AsksHubFeedback> {
        self.win
            .control_plane
            .asks_hub
            .last_feedback
            .as_ref()
            .map(|fb| {
                let detail = fb
                    .detail
                    .as_deref()
                    .map(|raw| self.shared.read(cx).sanitize(raw))
                    .filter(|s| !s.trim().is_empty());
                AsksHubFeedback {
                    kind: fb.kind,
                    message: SharedString::from(detail.unwrap_or_default()),
                }
            })
    }

    fn build_asks_hub_model(&self, cx: &App) -> AsksHubModel {
        let shared = self.shared.read(cx);
        let selected_id = self.win.control_plane.asks_hub.selected_ask_id.as_deref();
        let expanded_id = self.win.control_plane.asks_hub.expanded_ask_id.as_deref();

        let items = shared
            .control_plane
            .pending_asks
            .iter()
            .map(|ask| self.build_asks_hub_item(ask, selected_id, expanded_id, cx))
            .collect();

        let feedback = self.build_asks_hub_feedback(cx);

        let deny_reason_editing = self.win.asks_hub_deny.editing().is_some_and(|editing_id| {
            selected_id == Some(editing_id) && self.ask_is_actionable(editing_id, cx)
        });
        let deny_reason_draft = if deny_reason_editing {
            SharedString::from(shared.sanitize_control_plane_text(
                &self.win.control_plane.asks_hub.deny_reason_draft,
                MAX_DENY_REASON_DRAFT_BYTES,
            ))
        } else {
            SharedString::from("")
        };

        AsksHubModel {
            level: shared.daemon.approval_level_in_force(),
            open_generation: self.win.asks_hub_generation,
            total_count: shared.control_plane.total_pending_asks(),
            blocking_count: shared.control_plane.blocking_ask_count(),
            items,
            feedback,
            deny_reason_editing,
            deny_reason_draft,
            keys_held: self.win.asks_hub_deny.keys_held(),
            dismiss: self.dismiss_view(cx),
        }
    }

    fn pane_has_hook_capability(&self, pane_id: PaneId, cx: &App) -> bool {
        let shared = self.shared.read(cx);
        shared.control_plane.hook_events.iter().any(|ev| {
            ev.event.pane_id == Some(pane_id)
                && same_run(ev.instance_id, shared.control_plane.hook_instance)
        }) || shared
            .control_plane
            .pending_asks
            .iter()
            .any(|ask| ask.source == PendingAskSource::HookApproval && ask.pane_id == Some(pane_id))
    }

    fn pane_cwd_basename(&self, pane_id: PaneId, project: &ProjectState, cx: &App) -> String {
        let cwd = self.pane_cwd_or_project(pane_id, project, cx);
        let folded = self.sanitize_path(&cwd.to_string_lossy(), cx);
        if folded == "~" {
            return "~".to_owned();
        }
        cwd.file_name()
            .and_then(|name| name.to_str())
            .map(|name| self.shared.read(cx).sanitize(name))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s != "/" && s != "\\")
            .unwrap_or(folded)
    }

    fn build_agent_view_model(&self, cx: &App) -> AgentViewModel {
        let shared = self.shared.read(cx);
        let active_pane = self
            .tree(cx)
            .active_pane()
            .filter(|pid| self.tree(cx).contains_pane(*pid));
        let timeline_filter_pane = self
            .win
            .control_plane
            .timeline_filter_pane
            .filter(|pid| self.tree(cx).contains_pane(*pid));
        let timeline_filter_label =
            timeline_filter_pane.map(|pid| SharedString::from(self.pane_display_title(pid, cx)));

        let mut sessions: Vec<AgentSessionItem> = Vec::new();
        let mut seen_panes: HashSet<PaneId> = HashSet::new();
        for project in self.tree(cx).projects() {
            for tab in &project.tabs {
                for pane_id in tab.root.pane_ids() {
                    if !seen_panes.insert(pane_id) {
                        continue;
                    }
                    let status = shared.effective_pane_status(pane_id);
                    sessions.push(AgentSessionItem {
                        pane_id,
                        title: SharedString::from(self.pane_display_title(pane_id, cx)),
                        cwd_basename: SharedString::from(
                            self.pane_cwd_basename(pane_id, project, cx),
                        ),
                        badge: self.pane_badge(pane_id, cx),
                        cursor_state: pane_status_to_cursor_state(status),
                        workspace: SharedString::from(shared.sanitize(&project.name)),
                        waiting: shared
                            .pane_waiting(pane_id)
                            .map(crate::attention::Waiting::label),
                        has_hook_capability: self.pane_has_hook_capability(pane_id, cx),
                        is_active_pane: active_pane == Some(pane_id),
                        is_timeline_filtered: timeline_filter_pane == Some(pane_id),
                    });
                }
            }
        }

        let peers = self.agent_peer_items(cx);

        let expanded_ask_id = self.win.agent_view_expanded_ask_id.as_deref();
        let inline_approvals: Vec<AsksHubAskItem> =
            filter_inline_approvals(&shared.control_plane.pending_asks)
                .into_iter()
                .map(|ask| self.build_asks_hub_item(ask, None, expanded_ask_id, cx))
                .collect();

        let redactor_available = self.redactor.is_some();
        // The held timeline is the whole one while the windows filter differently.
        let page_pane = self.agent_page_pane(cx);
        let filter = page_pane.or(self.win.control_plane.timeline_filter_pane);
        let daemon_connected = matches!(shared.daemon_state, DaemonConnectionState::Connected);
        let timeline_settled = !daemon_connected || shared.control_plane.timeline_settled();
        let timeline: Vec<AgentTimelineItem> = shared
            .control_plane
            .timeline
            .iter()
            .rev()
            // Rows left from one terminal's list are not what "All panes" holds.
            .filter(|_| timeline_settled || filter.is_some())
            .filter(|ev| filter.is_none_or(|pane| ev.pane_id == Some(pane)))
            .map(|ev| {
                let live_pane_id = ev.pane_id.filter(|pid| self.tree(cx).contains_pane(*pid));
                let pane_label =
                    live_pane_id.map(|pid| SharedString::from(self.pane_display_title(pid, cx)));
                let expanded = !ev.event_id.is_empty()
                    && self.win.expanded_timeline_events.contains(&ev.event_id);
                // `ev.kind` and `ev.summary` are already redacted and sanitized on `TimelineSnapshot`
                // ingest; avoid re-running regex redaction per frame while still failing closed if
                // the redactor is unavailable.
                let (kind, summary, detail) = if redactor_available {
                    let kind = SharedString::from(ev.kind.clone());
                    let summary = SharedString::from(collapse_presanitized_single_line(
                        &ev.summary,
                        DEFAULT_MAX_DISPLAY_CHARS,
                    ));
                    let detail = if expanded {
                        SharedString::from(ev.summary.clone())
                    } else {
                        summary.clone()
                    };
                    (kind, summary, detail)
                } else {
                    let placeholder = SharedString::from(REDACTOR_UNAVAILABLE_PLACEHOLDER);
                    (placeholder.clone(), placeholder.clone(), placeholder)
                };
                AgentTimelineItem {
                    event_id: ev.event_id.clone(),
                    pane_id: live_pane_id,
                    pane_label,
                    actor: ev.actor,
                    kind,
                    summary,
                    detail,
                    diff_origin: ev.diff_origin,
                    timestamp_ms: ev.timestamp_ms,
                    expanded,
                }
            })
            .collect();

        let composer_target_pane = self.resolve_agent_composer_target_pane(cx);
        let composer_target_label =
            composer_target_pane.map(|pid| SharedString::from(self.pane_display_title(pid, cx)));
        let composer_draft = if redactor_available {
            SharedString::from(shared.sanitize_control_plane_text(
                &self.win.agent_composer_draft,
                MAX_COMPOSER_DRAFT_BYTES,
            ))
        } else {
            SharedString::from("")
        };
        let composer_can_send = daemon_connected
            && redactor_available
            && composer_target_pane.is_some_and(|target| {
                validate_composer_send_target(
                    self.win.agent_composer_target,
                    composer_target_pane,
                    target,
                    self.tree(cx).contains_pane(target),
                )
            })
            && !self.win.agent_composer_draft.trim().is_empty();

        AgentViewModel {
            page: self.win.agents_page,
            page_from: self.win.agents_page_from,
            page_counts: page_pane
                .map(|pane| self.agent_page_counts(pane, cx))
                .unwrap_or_default(),
            row_cursor: self.win.agent_row_cursor,
            row_view: self.win.agent_row_view.clone(),
            approval_level: shared.daemon.approval_level_in_force(),
            total_panes: sessions.len(),
            total_peers: peers.len(),
            mthop_bus: shared.control_plane.mthop_bus,
            mthop_cmd_copied: self.win.copied_command == Some(MTHOP_INSTALL_COMMAND),
            total_pending_asks: shared.control_plane.total_pending_asks(),
            agent_questions_count: shared
                .control_plane
                .total_pending_asks()
                .saturating_sub(shared.control_plane.actionable_ask_count()),
            questions_need_you: self.questions_needing_you(cx),
            blocking_asks_count: shared.control_plane.blocking_ask_count(),
            now_ms: unix_now_ms(),
            peer_filter: SharedString::from(self.win.agent_peer_filter.query.clone()),
            peer_filter_focused: self.win.agent_peer_filter_focused,
            offline_expanded: self.win.agent_offline_peers_expanded,
            peer_cursor: self.win.agent_peer_cursor,
            peer_notice: self.peer_list_notice(),
            resuming: shared.peer_resume.map(|pending| pending.key),
            can_forget: shared.control_plane.mthop_can_forget,
            forget_age: self.win.forget_age.age,
            forgetting: shared.forgetting.as_ref().map(|(_, plan)| plan.clone()),
            peer_report: self.win.peer_forget.report.clone(),
            peer_report_fading: self.win.peer_forget.fading,
            peer_list_area: self.win.peer_list_area.clone(),
            dialog_open: self.win.daemon_restart_dialog.is_some()
                || self.win.peer_forget.dialog.is_some()
                || self.win.update.dialog_open()
                || self.win.workspace_close.is_some()
                || self.win.quota.sheet_open(),
            quota_low: shared.quota.low_accounts(unix_now_ms()),
            offer_account_resume: shared.daemon.takes_quota(),
            cursor_view: self.win.agent_peer_cursor_view.clone(),
            highest_ask_priority: shared.control_plane.highest_priority(),
            timeline_filter_pane,
            timeline_filter_label,
            focused_pane_id: active_pane,
            sessions,
            peers,
            inline_approvals,
            feedback: self.build_asks_hub_feedback(cx),
            timeline,
            timeline_settled,
            composer_target_pane,
            composer_target_label,
            composer_draft,
            composer_notice: self.win.agent_composer_notice.clone(),
            composer_focused: self.win.agent_composer_focused && redactor_available,
            composer_can_send,
            redactor_available,
            daemon_connected,
        }
    }

    fn build_sidebar_items(&self, cx: &App) -> Vec<SidebarProjectItem> {
        let shared = self.shared.read(cx);
        let now = Instant::now();
        // Settings is the selected entry while on screen.
        let shows_terminals = !self.win.control_plane.settings_shown;
        let active_project_id = self
            .tree(cx)
            .active_project_id()
            .filter(|_| shows_terminals);
        self.tree(cx)
            .projects()
            .iter()
            .map(|project| {
                let is_active_project = active_project_id == Some(project.id);
                let git = self.git_snapshot_for_path(&project.root_path, cx);
                let tabs = project
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(tab_idx, tab)| {
                        let panes = tab
                            .root
                            .pane_ids()
                            .into_iter()
                            .map(|pane_id| {
                                let status = shared.effective_pane_status(pane_id);
                                SidebarPaneItem {
                                    id: pane_id,
                                    label: SharedString::from(self.pane_display_title(pane_id, cx)),
                                    badge: self.pane_badge(pane_id, cx),
                                    active: is_active_project
                                        && tab.id == project.active_tab
                                        && tab.active_pane == pane_id,
                                    cursor_state: pane_status_to_cursor_state(status),
                                }
                            })
                            .collect();

                        let title = self.tab_display_title(tab, project, cx);
                        let badge = self.tab_badge(tab, cx);
                        let (subline_branch, subline_detail) =
                            self.build_tab_subline(tab, project, &title, badge, cx);
                        // The numbers work from Settings too.
                        let shortcut_hint = if self.tree(cx).active_project_id() == Some(project.id)
                        {
                            tab_shortcut_hint(tab_idx.saturating_add(1))
                        } else {
                            None
                        };

                        SidebarTabItem {
                            id: tab.id,
                            title: SharedString::from(title),
                            subline_branch,
                            subline_detail,
                            badge,
                            pinned: tab.pinned,
                            shortcut_hint,
                            active: shows_terminals && tab.id == project.active_tab,
                            hovered: self.win.hovered_sidebar_tab == Some(tab.id),
                            cursor_state: tab.cursor_state,
                            waiting: self.sidebar_waiting(tab, cx),
                            panes,
                        }
                    })
                    .collect();

                SidebarProjectItem {
                    id: project.id,
                    name: SharedString::from(shared.sanitize(&project.name)),
                    color: project.color,
                    collapsed: project.collapsed,
                    body_mounted: !project.collapsed
                        || self
                            .win
                            .section_motion
                            .get(&project.id)
                            .is_some_and(|m| m.is_running(now)),
                    active: is_active_project,
                    hovered: self.win.hovered_sidebar_project == Some(project.id),
                    git,
                    tabs,
                    closing: self.is_checking_workspace(project.id),
                }
            })
            .collect()
    }

    fn build_footer_model(&self, cx: &App) -> FooterModel {
        let shared = self.shared.read(cx);
        let cwd = self.active_cwd(cx);
        let cwd_display = format_footer_cwd(
            self.redactor.as_deref(),
            &cwd.to_string_lossy(),
            shared.home_dir.as_deref(),
        );
        let git = self.git_snapshot_for_path(&cwd, cx);

        let (cols, rows, pane_status) = match self
            .tree(cx)
            .active_pane()
            .and_then(|pane_id| shared.panes.get(&pane_id).map(|entry| (pane_id, entry)))
        {
            Some((pane_id, entry)) => {
                let viewport = entry.canvas.read(cx).viewport();
                (
                    viewport.cols(),
                    viewport.rows(),
                    matches!(shared.daemon_state, DaemonConnectionState::Connected)
                        .then(|| shared.effective_pane_status(pane_id)),
                )
            }
            None => (DEFAULT_COLS, DEFAULT_ROWS, None),
        };

        let telemetry = self.monitor_state.snapshot().map(|snap| FooterTelemetry {
            host_cpu_percent: snap.host_cpu_percent,
            host_memory_percent: snap.host_memory_percent(),
            termoth_rss_bytes: snap.total_termoth_rss_bytes(),
        });

        // Settings says nothing about a terminal it covers.
        let on_screen = !self.win.control_plane.settings_shown;
        let cwd_display = if on_screen {
            cwd_display
        } else {
            SharedString::default()
        };
        let git = git.filter(|_| on_screen);
        let pane_status = pane_status.filter(|_| on_screen);

        FooterModel {
            daemon_state: shared.daemon_state.clone(),
            cwd_display,
            git,
            size: on_screen.then_some((cols, rows)),
            pane_status,
            waiting_label: self
                .tree(cx)
                .active_pane()
                .filter(|_| on_screen)
                .and_then(|pane_id| shared.pane_waiting(pane_id))
                .map(crate::attention::Waiting::label),
            telemetry,
            monitor_open: self.win.monitor_modal_open,
            daemon_notice: match &shared.daemon_build {
                DaemonBuild::Current => None,
                DaemonBuild::Unknown => {
                    Some(SharedString::from(format!("{DAEMON_VERSION_UNKNOWN} ·")))
                }
                DaemonBuild::Older(version) => Some(SharedString::from(format!(
                    "Daemon {version}, app {} ·",
                    env!("CARGO_PKG_VERSION")
                ))),
                DaemonBuild::Newer(version) => Some(SharedString::from(format!(
                    "Daemon {version} is newer than app {}",
                    env!("CARGO_PKG_VERSION")
                ))),
            },
            daemon_restart_offered: shared.daemon_build.offers_restart(),
            resumed_behind: self.win.resumed_behind.is_some(),
            dialog_open: self.win.daemon_restart_dialog.is_some()
                || self.win.peer_forget.dialog.is_some()
                || self.win.update.dialog_open()
                || self.win.workspace_close.is_some()
                || self.win.quota.sheet_open()
                || self.notices_open(),
            notices: self.footer_notices(),
        }
    }

    fn build_pane_headers(
        &self,
        tab: &TabState,
        project: &ProjectState,
        cx: &App,
    ) -> HashMap<PaneId, PaneHeaderInfo> {
        let mut map = HashMap::new();
        let resumable = self.resumable_panes(cx);
        for pane_id in tab.root.pane_ids() {
            let status = self.shared.read(cx).effective_pane_status(pane_id);
            map.insert(
                pane_id,
                PaneHeaderInfo {
                    title: SharedString::from(self.pane_display_title(pane_id, cx)),
                    badge: self.pane_badge(pane_id, cx),
                    cursor_state: pane_status_to_cursor_state(status),
                    resume: self.resume_header(pane_id, &resumable, cx),
                    agent: self.agent_header(pane_id, tab, project, cx),
                },
            );
        }
        map
    }

    fn build_monitor_modal_model(&self, cx: &App) -> MonitorModalModel {
        let shared = self.shared.read(cx);
        let active_pane = self.tree(cx).active_pane();
        let mut rows: Vec<MonitorModalPaneRow> = Vec::new();
        let mut seen: HashSet<PaneId> = HashSet::new();

        // First include panes present in the sorted monitor snapshot (CPU desc, RSS desc).
        for usage in self.monitor_state.sorted_panes() {
            if !self.tree(cx).contains_pane(usage.pane_id) {
                continue;
            }
            seen.insert(usage.pane_id);
            let status = shared.effective_pane_status(usage.pane_id);
            rows.push(MonitorModalPaneRow {
                pane_id: usage.pane_id,
                title: SharedString::from(self.pane_display_title(usage.pane_id, cx)),
                badge: self.pane_badge(usage.pane_id, cx),
                cursor_state: pane_status_to_cursor_state(status),
                foreground_process: usage
                    .foreground_process
                    .as_deref()
                    .map(|p| SharedString::from(shared.sanitize(p))),
                process_count: usage.process_count,
                cpu_percent: usage.cpu_percent,
                rss_bytes: usage.rss_bytes,
                active: active_pane == Some(usage.pane_id),
                pinned_protected: self.is_pane_pinned_single_tab(usage.pane_id, cx),
            });
        }

        // Also include any live workspace panes not yet sampled by the monitor.
        for project in self.tree(cx).projects() {
            for tab in &project.tabs {
                for pane_id in tab.root.pane_ids() {
                    if !seen.insert(pane_id) {
                        continue;
                    }
                    let status = shared.effective_pane_status(pane_id);
                    rows.push(MonitorModalPaneRow {
                        pane_id,
                        title: SharedString::from(self.pane_display_title(pane_id, cx)),
                        badge: self.pane_badge(pane_id, cx),
                        cursor_state: pane_status_to_cursor_state(status),
                        foreground_process: None,
                        process_count: 0,
                        cpu_percent: 0.0,
                        rss_bytes: 0,
                        active: active_pane == Some(pane_id),
                        pinned_protected: self.is_pane_pinned_single_tab(pane_id, cx),
                    });
                }
            }
        }

        MonitorModalModel {
            open_generation: self.win.monitor_modal_generation,
            snapshot: self.monitor_state.snapshot().cloned(),
            panes: rows,
        }
    }

    fn build_context_menu_actions(&self, view: WeakEntity<Self>) -> ContextMenuActions {
        ContextMenuActions {
            terminal: Self::terminal_menu_actions(&view),
            on_dismiss: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        cx.notify();
                    });
                })
            },
            on_switch_workspace: {
                let view = view.clone();
                Rc::new(move |project_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.switch_workspace(project_id, window, cx);
                    });
                })
            },
            on_rename_workspace: {
                let view = view.clone();
                Rc::new(move |project_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.set_sidebar_open(true, cx);
                        this.start_inline_rename(
                            RenameTarget::Workspace(project_id),
                            RenameSurface::Sidebar,
                            window,
                            cx,
                        );
                        cx.notify();
                    });
                })
            },
            on_set_workspace_color: {
                let view = view.clone();
                Rc::new(move |project_id, color, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this
                            .edit_tree(cx, |tree| tree.set_project_color(project_id, color))
                            .is_ok()
                        {
                            this.schedule_ui_state_save(cx);
                        }
                        if let Some(menu) = this.win.context_menu.as_mut()
                            && let ContextMenuKind::Workspace {
                                project_id: menu_pid,
                                current_color,
                                ..
                            } = &mut menu.kind
                            && *menu_pid == project_id
                        {
                            *current_color = color;
                        } else {
                            this.dismiss_context_menu(window, cx);
                        }
                        cx.notify();
                    });
                })
            },
            on_new_tab_in_project: {
                let view = view.clone();
                Rc::new(move |project_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.action_new_tab_in_project(project_id, window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_collapse_workspace: {
                let view = view.clone();
                Rc::new(move |project_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.toggle_collapse_workspace(project_id, window, cx);
                        cx.notify();
                    });
                })
            },
            on_close_workspace: {
                let view = view.clone();
                Rc::new(move |project_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.action_close_workspace(project_id, window, cx);
                        cx.notify();
                    });
                })
            },
            on_rename_tab: {
                let view = view.clone();
                Rc::new(move |tab_id, surface, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.start_inline_rename(RenameTarget::Tab(tab_id), surface, window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_pin_tab: {
                let view = view.clone();
                Rc::new(move |tab_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.action_toggle_pin_tab(tab_id, cx);
                        cx.notify();
                    });
                })
            },
            on_split_tab_right: {
                let view = view.clone();
                Rc::new(move |project_id, tab_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        let _ = this.edit_tree(cx, |tree| tree.select_tab(project_id, tab_id));
                        this.reconcile_agent_composer_target(cx);
                        this.action_split(SplitAxis::Horizontal, window, cx);
                        cx.notify();
                    });
                })
            },
            on_split_tab_down: {
                let view = view.clone();
                Rc::new(move |project_id, tab_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        let _ = this.edit_tree(cx, |tree| tree.select_tab(project_id, tab_id));
                        this.reconcile_agent_composer_target(cx);
                        this.action_split(SplitAxis::Vertical, window, cx);
                        cx.notify();
                    });
                })
            },
            on_close_tab: {
                let view = view.clone();
                Rc::new(move |tab_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.action_close_tab(tab_id, window, cx);
                        cx.notify();
                    });
                })
            },
            on_rename_pane: {
                let view = view.clone();
                Rc::new(move |pane_id, surface, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.start_inline_rename(RenameTarget::Pane(pane_id), surface, window, cx);
                        cx.notify();
                    });
                })
            },
            on_split_pane_right: {
                let view = view.clone();
                Rc::new(move |pane_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.action_split_pane(pane_id, SplitAxis::Horizontal, window, cx);
                        cx.notify();
                    });
                })
            },
            on_split_pane_down: {
                let view = view.clone();
                Rc::new(move |pane_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.action_split_pane(pane_id, SplitAxis::Vertical, window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_zoom_pane: {
                let view = view.clone();
                Rc::new(move |tab_id, pane_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.action_toggle_zoom_pane(tab_id, pane_id, window, cx);
                        cx.notify();
                    });
                })
            },
            on_close_pane: {
                let view = view.clone();
                Rc::new(move |pane_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        if !this.is_pane_pinned_single_tab(pane_id, cx) {
                            this.request_close(CloseTarget::Pane(pane_id), window, cx);
                        }
                        cx.notify();
                    });
                })
            },
            resume: ResumeActions {
                on_resume: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_context_menu(window, cx);
                            this.leave_settings(window, cx);
                            this.resume_or_go(pane_id, window, cx);
                        });
                    })
                },
                on_resume_all: {
                    let view = view.clone();
                    Rc::new(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_context_menu(window, cx);
                            this.leave_settings(window, cx);
                            this.resume_all(cx);
                        });
                    })
                },
                on_dismiss: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_context_menu(window, cx);
                            this.dismiss_resume(pane_id, cx);
                        });
                    })
                },
            },
        }
    }

    fn render_empty_or_status_canvas(
        &self,
        theme: &TermothTheme,
        view: WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let shared = self.shared.read(cx);
        let (label_font, label_size, label_lh) = ui_label_font(theme);
        let (body_font, body_size, body_lh) = ui_body_font(theme);

        let content = match shared.daemon_state {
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

                if let Some(err) = shared.daemon_error.as_deref() {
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
                                this.request_reconnect(cx);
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
                            .on_click(move |_, window, cx| {
                                let _ = new_tab_view.update(cx, |this, cx| {
                                    this.action_new_tab(window, cx);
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

    fn build_agent_view_actions(&self, view: WeakEntity<Self>) -> AgentViewActions {
        AgentViewActions {
            on_open_quota: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.open_quota(window, cx);
                        cx.notify();
                    });
                })
            },
            on_choose_account: {
                let view = view.clone();
                Rc::new(move |request, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.choose_account(request, window, cx);
                        cx.notify();
                    });
                })
            },
            on_refresh: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.refresh_control_plane(cx);
                        cx.notify();
                    });
                })
            },
            on_open_asks_hub: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.open_asks_hub(window, cx);
                        cx.notify();
                    });
                })
            },
            on_copy_mthop_command: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.copy_command(MTHOP_INSTALL_COMMAND, cx);
                        cx.notify();
                    });
                })
            },
            on_set_timeline_filter: {
                let view = view.clone();
                Rc::new(move |pane_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.set_timeline_filter(pane_id, cx);
                        cx.notify();
                    });
                })
            },
            on_show_page: {
                let view = view.clone();
                Rc::new(move |page, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.show_agents_page(page, cx);
                        cx.notify();
                    });
                })
            },
            on_show_approval_level: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.show_approval_level(window, cx);
                    });
                })
            },
            on_show_terminal: {
                let view = view.clone();
                Rc::new(move |pane_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.show_terminal_page(pane_id, cx);
                        cx.notify();
                    });
                })
            },
            on_jump_to_pane: {
                let view = view.clone();
                Rc::new(move |pane_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.jump_to_pane(pane_id, JumpTrigger::Pointer, window, cx);
                        cx.notify();
                    });
                })
            },
            on_approve_ask: {
                let view = view.clone();
                Rc::new(move |ask_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.resolve_ask_decision(&ask_id, ApprovalDecision::Approve, cx);
                        cx.notify();
                    });
                })
            },
            on_deny_ask: {
                let view = view.clone();
                Rc::new(move |ask_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.resolve_ask_decision(&ask_id, ApprovalDecision::Deny, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_inspect_ask: {
                let view = view.clone();
                Rc::new(move |ask_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.toggle_agent_view_inspect_ask(&ask_id, cx);
                        cx.notify();
                    });
                })
            },
            on_dismiss_feedback: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.win.control_plane.asks_hub.clear_feedback();
                        cx.notify();
                    });
                })
            },
            on_toggle_timeline_event: {
                let view = view.clone();
                Rc::new(move |event_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.toggle_timeline_event_expanded(&event_id, cx);
                        cx.notify();
                    });
                })
            },
            on_focus_peer_filter: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.focus_agent_peer_filter(window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_offline_peers: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.agent_offline_peers_expanded =
                            !this.win.agent_offline_peers_expanded;
                        cx.notify();
                    });
                })
            },
            on_press_peer: {
                let view = view.clone();
                Rc::new(move |action, _, cx| {
                    let _ = view.update(cx, |this, _| this.win.peer_press = Some(action));
                })
            },
            on_click_peer: {
                let view = view.clone();
                Rc::new(move |action, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        // A row that changed between press and release does nothing.
                        if this.win.peer_press.take() == Some(action) {
                            this.run_peer_action(action, JumpTrigger::Pointer, window, cx);
                        }
                        cx.notify();
                    });
                })
            },
            on_ask_forget: {
                let view = view.clone();
                Rc::new(move |keys, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.ask_forget_peers(&keys, None, window, cx);
                        cx.notify();
                    });
                })
            },
            on_ask_forget_closed: {
                let view = view.clone();
                Rc::new(move |keys, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let age = Some(this.win.forget_age.age);
                        this.ask_forget_peers(&keys, age, window, cx);
                        cx.notify();
                    });
                })
            },
            on_dismiss_peer_report: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.peer_forget.report = None;
                        this.win.peer_forget.leaving = None;
                        cx.notify();
                    });
                })
            },
            on_dismiss_peer_notice: {
                let view = view.clone();
                let shown = self.peer_list_notice();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_peer_notice(shown.as_ref());
                        cx.notify();
                    });
                })
            },
            on_focus_composer: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.focus_agent_composer(window, cx);
                        cx.notify();
                    });
                })
            },
            on_blur_composer: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.blur_agent_composer() {
                            cx.notify();
                        }
                    });
                })
            },
            on_send_composer: {
                let view = view.clone();
                Rc::new(move |expected_target, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.send_agent_composer_input(expected_target, cx) {
                            cx.notify();
                        }
                    });
                })
            },
        }
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_hook_pane_labels(cx);
        self.sync_agent_page(cx);
        self.sync_exact_command(cx);
        self.sync_resume_commands(cx);
        // Safety net: if a drag ended outside any drop target (or outside the window), clean up
        // the ghost placeholder immediately on the very next frame and persist any live reorder.
        if self.win.live_drag.is_some() && !cx.has_active_drag() {
            self.finish_live_drag_from_render(window, cx);
        }

        let is_fullscreen = window.is_fullscreen() || window.is_simple_fullscreen();
        if is_fullscreen != self.win.was_fullscreen {
            self.win.was_fullscreen = is_fullscreen;
            if cfg!(target_os = "macos") {
                self.shared.read(cx).daemon.begin_fullscreen_resize_settle();
            }
            if self.win.context_menu.take().is_some() {
                let view = cx.entity().downgrade();
                window.defer(cx, move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                });
            }
        }

        if !cx.has_active_drag()
            && let Some(panel) = self.win.panels.dragged()
            && self.win.panels.finish()
        {
            self.save_panel_width(panel);
            // Nothing else may change after the release, and the other windows wait for it.
            cx.defer_in(window, |this, _, cx| this.publish_choices(cx));
        }

        let mut theme = cx.global::<TermothTheme>().clone();
        let view = cx.entity().downgrade();
        let viewport_size = window.viewport_size();
        let window_width = f32::from(viewport_size.width);
        // Everything laid out from the sidebar width follows the chosen one.
        theme.geometry.sidebar_width = px(self.win.panels.widths.shown(
            Panel::Sidebar,
            f32::from(theme.geometry.sidebar_width),
            window_width,
        ));
        let panel_actions = PanelActions {
            on_drag: {
                let view = view.clone();
                Rc::new(move |panel, pointer, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.drag_panel(panel, pointer, window, cx);
                    });
                })
            },
            on_reset: {
                let view = view.clone();
                Rc::new(move |panel, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.win.panels.reset(panel) {
                            this.save_panel_width(panel);
                            cx.notify();
                        }
                    });
                })
            },
            grab: Rc::clone(&self.win.panels.grab),
        };

        let dragging_workspace = match self.win.live_drag.as_ref().map(|d| d.kind) {
            Some(LiveDragKind::Workspace(pid)) => Some(pid),
            _ => None,
        };
        let dragging_tab = match self.win.live_drag.as_ref().map(|d| d.kind) {
            Some(LiveDragKind::Tab(tab_id)) => Some(tab_id),
            _ => None,
        };
        let dragging_pane = match self.win.live_drag.as_ref().map(|d| d.kind) {
            Some(LiveDragKind::Pane { pane_id, .. }) => Some(pane_id),
            _ => None,
        };

        let on_dismiss_rename: crate::chrome::UiAction = {
            let view = view.clone();
            Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.dismiss_inline_rename_if_active(window, cx);
                    if this.blur_agent_composer() {
                        cx.notify();
                    }
                });
            })
        };

        let on_finish_drag: crate::chrome::UiAction = {
            let view = view.clone();
            Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.finish_live_drag(Some(window), cx);
                    this.sync_focus(window, cx);
                    cx.notify();
                });
            })
        };

        // Window Command Header wiring (`40px`, sidebar-only tabs, fullscreen gutter aware).
        let titlebar_state = self.build_titlebar_state(is_fullscreen, window_width, cx);
        let titlebar_actions = TitlebarActions {
            on_dismiss_rename: Rc::clone(&on_dismiss_rename),
            on_toggle_sidebar: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.toggle_sidebar(window, cx);
                        cx.notify();
                    });
                })
            },
            on_set_surface_mode: {
                let view = view.clone();
                Rc::new(move |mode, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.set_surface_mode(mode, window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_asks_hub: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.toggle_asks_hub(window, cx);
                        cx.notify();
                    });
                })
            },
            on_split_right: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_inline_rename_if_active(window, cx);
                        this.blur_agent_composer();
                        if !this.win.control_plane.settings_shown
                            && !matches!(
                                this.win.control_plane.surface_mode,
                                SurfaceMode::AgentView
                            )
                        {
                            this.action_split(SplitAxis::Horizontal, window, cx);
                        }
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                })
            },
            on_split_down: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_inline_rename_if_active(window, cx);
                        this.blur_agent_composer();
                        if !this.win.control_plane.settings_shown
                            && !matches!(
                                this.win.control_plane.surface_mode,
                                SurfaceMode::AgentView
                            )
                        {
                            this.action_split(SplitAxis::Vertical, window, cx);
                        }
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_settings: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.toggle_settings(window, cx);
                        cx.notify();
                    });
                })
            },
            on_update: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.open_update_notice(window, cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_palette: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.win.palette.open {
                            this.win.palette.close();
                        } else {
                            this.close_transient_overlays(cx);
                            this.win.palette.open_fresh();
                        }
                        this.sync_focus(window, cx);
                        cx.notify();
                    });
                })
            },
        };
        let titlebar = render_titlebar(&theme, &titlebar_state, &titlebar_actions);

        // Sidebar wiring (always mounted inside an interruptible critically damped spring drawer).
        let sidebar_element = {
            // Settings leaves the sidebar uncovered; anything else open does not.
            let open = self.overlays().into_iter().filter(|&open| open).count();
            if open > usize::from(self.win.control_plane.settings_shown) {
                self.forget_sidebar_clicks();
            }
            // Drags snap the accordions so drop-target geometry never moves under the pointer.
            let animate_accordion = !theme.source.reduced_motion && self.win.live_drag.is_none();
            self.sync_section_motion(animate_accordion, cx);
            let sidebar_projects = self.build_sidebar_items(cx);
            let sidebar_actions = SidebarActions {
                on_toggle_collapse_project: {
                    let view = view.clone();
                    Rc::new(move |project_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.click_workspace_header(project_id, window, cx);
                        });
                    })
                },
                clicks: Rc::clone(&self.win.sidebar_clicks),
                on_press: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, _| {
                            this.win.pressed_while_moving = this.is_accordion_animating();
                        });
                    })
                },
                on_close_project: {
                    let view = view.clone();
                    Rc::new(move |project_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_row_target_unsettled() {
                                return;
                            }
                            this.action_close_workspace(project_id, window, cx);
                            cx.notify();
                        });
                    })
                },
                on_start_drag_workspace: {
                    let view = view.clone();
                    Rc::new(move |project_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.start_live_drag(LiveDragKind::Workspace(project_id), cx);
                            cx.notify();
                        });
                    })
                },
                on_drag_move_workspace: {
                    let view = view.clone();
                    Rc::new(move |mv, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.handle_live_workspace_drag_move(mv, cx) {
                                cx.notify();
                            }
                        });
                    })
                },
                on_drag_workspace_to_end: {
                    let view = view.clone();
                    Rc::new(move |project_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.handle_live_workspace_drag_to_end(project_id, cx) {
                                cx.notify();
                            }
                        });
                    })
                },
                on_double_click_workspace_name: {
                    let view = view.clone();
                    Rc::new(move |project_id, reverse_toggle, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.double_click_workspace_name(
                                project_id,
                                reverse_toggle,
                                window,
                                cx,
                            );
                        });
                    })
                },
                on_open_workspace_menu: {
                    let view = view.clone();
                    Rc::new(move |project_id, pos, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_row_target_unsettled() {
                                return;
                            }
                            if let Some(proj) =
                                this.tree(cx).projects().iter().find(|p| p.id == project_id)
                            {
                                let current_color = proj.color;
                                let active = this.tree(cx).active_project_id() == Some(project_id);
                                let collapsed = proj.collapsed;
                                this.open_context_menu(
                                    ContextMenuKind::Workspace {
                                        project_id,
                                        current_color,
                                        collapsed,
                                        active,
                                    },
                                    pos,
                                    window,
                                    cx,
                                );
                                cx.notify();
                            }
                        });
                    })
                },
                on_hover_project: {
                    let view = view.clone();
                    Rc::new(move |project_id, is_hovered, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if is_hovered {
                                if this.win.hovered_sidebar_project != Some(project_id) {
                                    this.win.hovered_sidebar_project = Some(project_id);
                                    cx.notify();
                                }
                            } else if this.win.hovered_sidebar_project == Some(project_id) {
                                this.win.hovered_sidebar_project = None;
                                cx.notify();
                            }
                        });
                    })
                },
                on_select_tab: {
                    let view = view.clone();
                    Rc::new(move |project_id, tab_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_post_drop_click_suppressed() {
                                return;
                            }
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.leave_settings(window, cx);
                            if matches!(this.win.control_plane.surface_mode, SurfaceMode::AgentView)
                            {
                                this.leave_agent_view_surface(cx);
                            }
                            let prev_pane = this.tree(cx).active_pane();
                            let _ = this.edit_tree(cx, |tree| tree.select_tab(project_id, tab_id));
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
                    Rc::new(move |tab_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_row_target_unsettled() {
                                return;
                            }
                            this.action_close_tab(tab_id, window, cx);
                            cx.notify();
                        });
                    })
                },
                on_toggle_pin_tab: {
                    let view = view.clone();
                    Rc::new(move |tab_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_row_target_unsettled() {
                                return;
                            }
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.action_toggle_pin_tab(tab_id, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_start_drag_tab: {
                    let view = view.clone();
                    Rc::new(move |tab_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.start_live_drag(LiveDragKind::Tab(tab_id), cx);
                            cx.notify();
                        });
                    })
                },
                on_drag_move_tab: {
                    let view = view.clone();
                    Rc::new(move |mv, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.handle_live_sidebar_tab_drag_move(mv, cx) {
                                cx.notify();
                            }
                        });
                    })
                },
                on_drag_enter_section: {
                    let view = view.clone();
                    Rc::new(move |tab_id, target_project_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.handle_live_sidebar_section_enter(tab_id, target_project_id, cx)
                            {
                                cx.notify();
                            }
                        });
                    })
                },
                on_finish_drag: Rc::clone(&on_finish_drag),
                on_start_rename_tab: {
                    let view = view.clone();
                    Rc::new(move |tab_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_post_drop_click_suppressed() {
                                return;
                            }
                            this.start_inline_rename(
                                RenameTarget::Tab(tab_id),
                                RenameSurface::Sidebar,
                                window,
                                cx,
                            );
                            cx.notify();
                        });
                    })
                },
                on_open_tab_menu: {
                    let view = view.clone();
                    Rc::new(move |project_id, tab_id, pos, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_row_target_unsettled() {
                                return;
                            }
                            let pinned = this
                                .tree(cx)
                                .projects()
                                .iter()
                                .flat_map(|p| p.tabs.iter())
                                .find(|t| t.id == tab_id)
                                .is_some_and(|t| t.pinned);
                            this.open_context_menu(
                                ContextMenuKind::Tab {
                                    project_id,
                                    tab_id,
                                    pinned,
                                    surface: RenameSurface::Sidebar,
                                },
                                pos,
                                window,
                                cx,
                            );
                            cx.notify();
                        });
                    })
                },
                on_hover_tab: {
                    let view = view.clone();
                    Rc::new(move |tab_id, is_hovered, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if is_hovered {
                                if this.win.hovered_sidebar_tab != Some(tab_id) {
                                    this.win.hovered_sidebar_tab = Some(tab_id);
                                    cx.notify();
                                }
                            } else if this.win.hovered_sidebar_tab == Some(tab_id) {
                                this.win.hovered_sidebar_tab = None;
                                cx.notify();
                            }
                        });
                    })
                },
                on_select_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_post_drop_click_suppressed() {
                                return;
                            }
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.leave_settings(window, cx);
                            if matches!(this.win.control_plane.surface_mode, SurfaceMode::AgentView)
                            {
                                this.leave_agent_view_surface(cx);
                            }
                            let prev_pane = this.tree(cx).active_pane();
                            let _ = this.edit_tree(cx, |tree| tree.select_pane(pane_id));
                            this.evict_hidden_tab_images(Some(window), cx);
                            this.resync_visible_kitty_images(cx);
                            this.sync_find_after_pane_switch(prev_pane, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_start_rename_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_post_drop_click_suppressed() {
                                return;
                            }
                            this.start_inline_rename(
                                RenameTarget::Pane(pane_id),
                                RenameSurface::Sidebar,
                                window,
                                cx,
                            );
                            cx.notify();
                        });
                    })
                },
                on_open_pane_menu: {
                    let view = view.clone();
                    Rc::new(move |tab_id, pane_id, pos, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_row_target_unsettled() {
                                return;
                            }
                            let (zoomed, can_zoom) = this
                                .tree(cx)
                                .projects()
                                .iter()
                                .flat_map(|p| p.tabs.iter())
                                .find(|t| t.id == tab_id)
                                .map_or((false, false), |t| {
                                    (t.zoomed_pane == Some(pane_id), t.pane_count() >= 2)
                                });
                            this.open_context_menu(
                                ContextMenuKind::Pane {
                                    tab_id,
                                    pane_id,
                                    zoomed,
                                    can_zoom,
                                    surface: RenameSurface::Sidebar,
                                },
                                pos,
                                window,
                                cx,
                            );
                            cx.notify();
                        });
                    })
                },
                on_new_tab_in_project: {
                    let view = view.clone();
                    Rc::new(move |project_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_row_target_unsettled() {
                                return;
                            }
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.action_new_tab_in_project(project_id, window, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_next_waiting: {
                    let view = view.clone();
                    Rc::new(move |project_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.go_to_next_waiting(
                                Some(project_id),
                                JumpTrigger::Direct,
                                window,
                                cx,
                            );
                            cx.notify();
                        });
                    })
                },
                on_jump_waiting: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.jump_to_waiting(pane_id, JumpTrigger::Direct, window, cx);
                            cx.notify();
                        });
                    })
                },
                list_scroll: self.win.sidebar_scroll.clone(),
                on_scroll_list: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, _| this.win.sidebar_reveal = None);
                    })
                },
                on_new_workspace: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.action_new_workspace(window, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_quick_terminal: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.action_quick_terminal(window, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_dismiss_rename: Rc::clone(&on_dismiss_rename),
                settings_tab: self.settings_tab(cx),
            };
            self.reveal_sidebar_row(&theme, &sidebar_projects, window);
            render_sidebar(
                &theme,
                &sidebar_projects,
                self.win.inline_rename.as_ref(),
                dragging_workspace,
                dragging_tab,
                animate_accordion,
                &sidebar_actions,
            )
        };

        // Gone, or on screen: nothing left to point at.
        let on_screen = (matches!(self.win.control_plane.surface_mode, SurfaceMode::Terminal)
            && !self.win.control_plane.settings_shown)
            .then(|| self.tree(cx).active_pane())
            .flatten();
        let workspace = &self.tree(cx);
        self.win
            .resumed_behind
            .take_if(|pane| on_screen == Some(*pane) || !workspace.contains_pane(*pane));

        // Footer wiring.
        // Focus moves only once the frame is done.
        cx.defer_in(window, Self::close_empty_notices);
        let footer_model = self.build_footer_model(cx);
        let footer_state = FooterState {
            is_fullscreen,
            window_width,
        };
        let footer_actions = FooterActions {
            on_go_to_resumed: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_inline_rename_if_active(window, cx);
                        if let Some(pane_id) = this.win.resumed_behind {
                            this.jump_to_pane(pane_id, JumpTrigger::Pointer, window, cx);
                        }
                        cx.notify();
                    });
                })
            },
            on_restart_daemon: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_inline_rename_if_active(window, cx);
                        this.blur_agent_composer();
                        this.open_daemon_restart(window, cx);
                        cx.notify();
                    });
                })
            },
            on_dismiss_error: {
                let view = view.clone();
                Rc::new(move |shown, window, cx| {
                    let _ = view.update(cx, |this, cx| this.dismiss_notice(shown, window, cx));
                })
            },
            on_open_notices: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_inline_rename_if_active(window, cx);
                        this.open_notices(window, cx);
                        cx.notify();
                    });
                })
            },
            on_reconnect: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_inline_rename_if_active(window, cx);
                        this.blur_agent_composer();
                        this.request_reconnect(cx);
                        cx.notify();
                    });
                })
            },
            on_toggle_monitor: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_inline_rename_if_active(window, cx);
                        this.blur_agent_composer();
                        this.toggle_monitor_modal(window, cx);
                        cx.notify();
                    });
                })
            },
        };
        let footer = render_footer(&theme, &footer_model, footer_state, &footer_actions);

        let find_actions = find::find_bar_actions(&view);

        // Active surface: 120Hz `Entity<TerminalCanvas>` split-tree or Page 2 Agent View.
        let canvas_element = if self.win.control_plane.settings_shown {
            let sidebar = if self.win.sidebar_open {
                f32::from(theme.geometry.sidebar_width)
            } else {
                0.0
            };
            let width = (window_width - sidebar).max(0.0);
            self.settings_element(&theme, width, &panel_actions, window, cx)
        } else if matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView) {
            let sidebar_occupied = if self.win.sidebar_open {
                f32::from(theme.geometry.sidebar_width)
            } else {
                0.0
            };
            let agent_content_w = if window_width.is_finite() {
                (window_width - sidebar_occupied).max(0.0)
            } else {
                window_width
            };
            let vh = f32::from(viewport_size.height);
            let chrome_h =
                f32::from(theme.geometry.titlebar_height) + f32::from(theme.geometry.footer_height);
            let agent_content_h = if vh.is_finite() {
                (vh - chrome_h).max(0.0)
            } else {
                vh
            };
            let agent_content_size = Size {
                width: px(agent_content_w),
                height: px(agent_content_h),
            };
            self.let_go_of_hidden_filter(agent_content_w, cx);
            let agent_model = self.build_agent_view_model(cx);
            let roster_border = PanelBorder {
                panel: Panel::AgentRoster,
                width: self.win.panels.widths.shown(
                    Panel::AgentRoster,
                    AGENT_ROSTER_WIDTH_PX,
                    agent_content_w,
                ),
                dragged: self.win.panels.dragged() == Some(Panel::AgentRoster),
                actions: panel_actions.clone(),
            };
            let agent_actions = self.build_agent_view_actions(view.clone());
            render_agent_view(
                &theme,
                &agent_model,
                AgentViewFrame {
                    size: agent_content_size,
                    text_system: window.text_system(),
                },
                &self.win.agent_roster_scroll_handle,
                &self.win.agent_stream_scroll_handle,
                &roster_border,
                &agent_actions,
            )
        } else if let Some(active_tab) = self.tree(cx).active_tab()
            && let Some(project) = self
                .tree(cx)
                .projects()
                .iter()
                .find(|project| project.tabs.iter().any(|tab| tab.id == active_tab.id))
        {
            let active_tab_id = active_tab.id;
            let split_root = active_tab.root.clone();
            let active_pane = active_tab.active_pane;
            let zoomed_pane = active_tab.zoomed_pane;
            let split_pane_count = split_root.pane_count();
            let pane_headers = self.build_pane_headers(active_tab, project, cx);

            let on_resize: SplitResizeCallback = {
                let view = view.clone();
                Rc::new(move |path, ratio, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this
                            .tree(cx)
                            .active_tab()
                            .is_some_and(|tab| tab.id == active_tab_id)
                            && this
                                .edit_tree(cx, |tree| tree.set_split_ratio(&path, ratio))
                                .is_ok()
                        {
                            cx.notify();
                        }
                    });
                })
            };

            let pane_actions = SplitPaneActions {
                resume: ResumeActions {
                    on_resume: {
                        let view = view.clone();
                        Rc::new(move |pane_id, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.resume_or_go(pane_id, window, cx);
                            });
                        })
                    },
                    on_resume_all: {
                        let view = view.clone();
                        Rc::new(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| this.resume_all(cx));
                        })
                    },
                    on_dismiss: {
                        let view = view.clone();
                        Rc::new(move |pane_id, _, cx| {
                            let _ = view.update(cx, |this, cx| this.dismiss_resume(pane_id, cx));
                        })
                    },
                },
                on_focus_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_post_drop_click_suppressed() {
                                return;
                            }
                            this.dismiss_inline_rename_if_active(window, cx);
                            if matches!(this.win.control_plane.surface_mode, SurfaceMode::AgentView)
                            {
                                this.leave_agent_view_surface(cx);
                            }
                            let prev_pane = this.tree(cx).active_pane();
                            let _ = this.edit_tree(cx, |tree| tree.select_pane(pane_id));
                            this.sync_find_after_pane_switch(prev_pane, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_split_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, axis, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.action_split_pane(pane_id, axis, window, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_toggle_zoom: {
                    let view = view.clone();
                    Rc::new(move |tab_id, pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.action_toggle_zoom_pane(tab_id, pane_id, window, cx);
                            cx.notify();
                        });
                    })
                },
                on_close_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if !this.is_pane_pinned_single_tab(pane_id, cx) {
                                this.request_close(CloseTarget::Pane(pane_id), window, cx);
                            }
                            cx.notify();
                        });
                    })
                },
                on_start_drag_pane: {
                    let view = view.clone();
                    Rc::new(move |tab_id, pane_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.start_live_drag(LiveDragKind::Pane { tab_id, pane_id }, cx);
                            cx.notify();
                        });
                    })
                },
                on_swap_panes: {
                    let view = view.clone();
                    Rc::new(move |tab_id, pane_a, pane_b, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.win.live_drag = None;
                            this.win.last_drag_end = Some(Instant::now());
                            if this
                                .edit_tree(cx, |tree| tree.swap_panes(tab_id, pane_a, pane_b))
                                .is_ok()
                            {
                                this.schedule_ui_state_save(cx);
                                this.sync_focus(window, cx);
                                cx.notify();
                            }
                        });
                    })
                },
                on_finish_drag: Rc::clone(&on_finish_drag),
                on_start_rename_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if this.is_post_drop_click_suppressed() {
                                return;
                            }
                            this.start_inline_rename(
                                RenameTarget::Pane(pane_id),
                                RenameSurface::PaneHeader,
                                window,
                                cx,
                            );
                            cx.notify();
                        });
                    })
                },
                on_open_pane_menu: {
                    let view = view.clone();
                    Rc::new(move |tab_id, pane_id, pos, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let (zoomed, can_zoom) = this
                                .tree(cx)
                                .projects()
                                .iter()
                                .flat_map(|p| p.tabs.iter())
                                .find(|t| t.id == tab_id)
                                .map_or((false, false), |t| {
                                    (t.zoomed_pane == Some(pane_id), t.pane_count() >= 2)
                                });
                            this.open_context_menu(
                                ContextMenuKind::Pane {
                                    tab_id,
                                    pane_id,
                                    zoomed,
                                    can_zoom,
                                    surface: RenameSurface::PaneHeader,
                                },
                                pos,
                                window,
                                cx,
                            );
                            cx.notify();
                        });
                    })
                },
                on_open_ask: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.open_pane_ask(pane_id, window, cx);
                        });
                    })
                },
                on_dismiss_rename,
            };

            let pane_theme = theme.clone();
            let render_pane = |pane_id: PaneId,
                               is_focused: bool,
                               span: PaneSpan,
                               _window: &mut Window,
                               cx: &mut App|
             -> AnyElement {
                let entry = self.shared.read(cx).panes.get(&pane_id);
                let pane_canvas = entry.map(|entry| entry.canvas.clone());
                if let Some(canvas) = &pane_canvas {
                    // The find bar keeps the focus, not the mouse of the active pane.
                    let active_under_find =
                        is_focused && self.win.find_bar.open && self.win.inline_rename.is_none();
                    canvas.update(cx, |canvas, _| {
                        canvas.set_active_under_find(active_under_find);
                    });
                }
                let canvas = path_drop::target(
                    pane_id,
                    view.clone(),
                    render_pane_canvas(pane_id, pane_canvas.clone(), &pane_theme),
                );
                if !(is_focused && self.win.find_bar.open) {
                    return canvas;
                }
                let pane_canvas = pane_canvas.as_ref().map(|canvas| canvas.read(cx));
                let (chosen, height) =
                    pane_canvas.map_or((None, px(0.0)), |canvas| canvas.chosen_match_area());
                let can_jump = pane_canvas.is_some_and(|canvas| !canvas.viewport().alt_screen());
                let place = FindPlace {
                    left: span.left,
                    width: span.width,
                    height: height.as_f32(),
                    at_bottom: span.at_bottom,
                    can_jump,
                    chosen,
                    over_neighbours: !self.has_overlay(),
                    hold: self.win.find_search.awaits_answer(),
                };
                div()
                    .relative()
                    .size_full()
                    .child(canvas)
                    .child(render_find_bar(
                        &pane_theme,
                        &self.win.find_bar,
                        &find_actions,
                        &place,
                    ))
                    .into_any_element()
            };

            let split_ctx = SplitViewContext {
                tab_id: active_tab_id,
                active_pane,
                zoomed_pane,
                pane_count: split_pane_count,
                width: (window_width
                    - if self.win.sidebar_open {
                        f32::from(theme.geometry.sidebar_width)
                    } else {
                        0.0
                    })
                .max(0.0),
                pane_headers: &pane_headers,
                inline_rename: self.win.inline_rename.as_ref(),
                dragging_pane,
                theme: &theme,
                on_resize: &on_resize,
                pane_actions: &pane_actions,
                render_pane: &render_pane,
            };
            render_split_node(&split_root, &split_ctx, window, cx)
        } else {
            self.render_empty_or_status_canvas(&theme, view.clone(), cx)
        };

        let mut workspace_area = div()
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .bg(theme.colors.noite)
            .child(canvas_element);

        // With no terminal to hold it, the bar that takes the keys still shows.
        if self.win.find_bar.open
            && matches!(self.win.control_plane.surface_mode, SurfaceMode::Terminal)
            && self.tree(cx).active_pane().is_none()
        {
            let sidebar = if self.win.sidebar_open {
                f32::from(theme.geometry.sidebar_width)
            } else {
                0.0
            };
            let place = FindPlace {
                left: 0.0,
                width: (window_width - sidebar).max(0.0),
                height: 0.0,
                at_bottom: false,
                can_jump: false,
                chosen: None,
                over_neighbours: false,
                hold: false,
            };
            workspace_area = workspace_area.child(render_find_bar(
                &theme,
                &self.win.find_bar,
                &find_actions,
                &place,
            ))
        }

        // Last in the area, so that the terminal under it is painted by now.
        let settle_mthop_notice = {
            let view = view.clone();
            let theme = theme.clone();
            canvas(
                |_, _, _| (),
                move |area, (), window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.settle_mthop_notice(area, &theme, window, cx);
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        workspace_area = workspace_area.child(settle_mthop_notice);

        // Critically damped (omega_n = 35, zeta = 1.0, zero overshoot, ~200ms perceived glide,
        // ~270ms full settle to epsilon = 0.002 inside the 300ms resize hold) interruptible
        // spring sidebar drawer. Stable `ElementId` preserves position/velocity across rapid
        // mid-flight retargets while defaulting first-mount position to `sidebar_target`.
        let sidebar_width = f32::from(theme.geometry.sidebar_width);
        let inner_sidebar_width = (sidebar_width - SIDEBAR_HAIRLINE_WIDTH).max(0.0);
        let drawer_hairline = chrome_hairline(&theme);
        let drawer_bg = theme.colors.carvao;
        let sidebar_target = if self.win.sidebar_open {
            1.0_f32
        } else {
            0.0_f32
        };
        let apply_sidebar_drawer = move |el: Div, raw_t: f32| {
            let t = if raw_t.is_finite() {
                raw_t.clamp(0.0, 1.0)
            } else {
                sidebar_target
            };
            let width = (sidebar_width * t).max(0.0);
            let mut drawer = el
                .w(px(width))
                .h_full()
                .flex_shrink_0()
                .overflow_hidden()
                .bg(drawer_bg);
            if width > 0.5 {
                drawer = drawer
                    .border_r_1()
                    .border_color(drawer_hairline.alpha(drawer_hairline.a * t))
                    .child(
                        div()
                            .w(px(inner_sidebar_width))
                            .h_full()
                            .flex_shrink_0()
                            .ml(px(-18.0 * (1.0 - t)))
                            .opacity(t)
                            .child(sidebar_element),
                    );
            } else {
                drawer = drawer.border_r_0();
            }
            drawer
        };

        let sidebar_drawer: AnyElement = if theme.source.reduced_motion {
            apply_sidebar_drawer(div(), sidebar_target).into_any_element()
        } else {
            let sidebar_spring = SpringAnimation::new(SpringConfig::new(1225.0, 70.0, 1.0))
                .to(sidebar_target)
                .with_epsilon(0.002);
            div()
                .with_spring(
                    "workspace-sidebar-drawer",
                    sidebar_spring,
                    apply_sidebar_drawer,
                )
                .into_any_element()
        };

        let sidebar_border = PanelBorder {
            panel: Panel::Sidebar,
            width: sidebar_width,
            dragged: self.win.panels.dragged() == Some(Panel::Sidebar),
            actions: panel_actions,
        };
        let mut middle_row = div()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(sidebar_drawer)
            .child(workspace_area);
        if self.win.sidebar_open {
            middle_row = middle_row.child(sidebar_border.handle(&theme));
        }
        let middle_row = sidebar_border.track(middle_row);

        // Every click and wheel move in the window, also over what hides the root from hit tests.
        let count_person_presses = {
            let view = view.clone();
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    let pressed = view.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let _ = pressed.update(cx, |this, cx| {
                            this.win.keyless_pane = None;
                            // The second click of a double-click is part of the first.
                            if event.click_count <= 1 {
                                this.win.presses = this.win.presses.wrapping_add(1);
                                this.win.swallow_repeat_clicks = false;
                            } else if this.win.swallow_repeat_clicks {
                                cx.stop_propagation();
                            }
                        });
                    });
                    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                        let moved = event.delta.pixel_delta(window.line_height());
                        if phase == DispatchPhase::Capture
                            && !(moved.x.is_zero() && moved.y.is_zero())
                        {
                            let _ = view.update(cx, |this, _| {
                                this.win.presses = this.win.presses.wrapping_add(1);
                            });
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        };

        let mut root = div()
            .id("termoth-workspace-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.noite)
            .text_color(theme.colors.texto)
            .track_focus(&self.win.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.dismiss_inline_rename_if_active(window, cx);
                    if this.blur_agent_composer() {
                        cx.notify();
                    }
                    if !window.default_prevented()
                        && !this.has_modal_or_inline_focus()
                        && matches!(this.win.control_plane.surface_mode, SurfaceMode::Terminal)
                    {
                        // Prevent root `.track_focus(&self.focus_handle)` from stealing focus
                        // off the active terminal canvas when clicking passive chrome surfaces.
                        window.prevent_default();
                        this.focus_active_canvas(window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| {
                    if this.blur_agent_composer() {
                        cx.notify();
                    }
                    if !window.default_prevented()
                        && !this.has_modal_or_inline_focus()
                        && matches!(this.win.control_plane.surface_mode, SurfaceMode::Terminal)
                    {
                        window.prevent_default();
                        this.focus_active_canvas(window, cx);
                    }
                }),
            )
            .on_drop::<DraggedWorkspace>(cx.listener(|this, _, window, cx| {
                this.finish_live_drag(Some(window), cx);
                this.sync_focus(window, cx);
                cx.notify();
            }))
            .on_drop::<DraggedTab>(cx.listener(|this, _, window, cx| {
                this.finish_live_drag(Some(window), cx);
                this.sync_focus(window, cx);
                cx.notify();
            }))
            .on_drop::<DraggedPane>(cx.listener(|this, _, window, cx| {
                this.finish_live_drag(Some(window), cx);
                this.sync_focus(window, cx);
                cx.notify();
            }))
            .capture_key_down(cx.listener(Self::handle_key_down))
            .capture_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                let key = event.keystroke.key.as_str();
                this.win.enter_repeat_guard.released(key, Instant::now());
                this.win.decision_key.released(key, Instant::now());
                this.win.arrow_down.released(key);
            }))
            // The card and hand of a link follow the modifier, also over a pane without focus.
            .on_modifiers_changed(
                cx.listener(|this, event: &ModifiersChangedEvent, window, cx| {
                    // The release of a key let go while `Cmd` was down never comes.
                    if this.win.command_down && !event.modifiers.platform {
                        this.win
                            .enter_repeat_guard
                            .release_may_be_lost(Instant::now());
                        this.win.decision_key.release_may_be_lost(Instant::now());
                        this.win.arrow_down.release_may_be_lost(Instant::now());
                    }
                    this.win.command_down = event.modifiers.platform;
                    let canvases: Vec<_> = this.bound_canvases(cx).collect();
                    for (_, canvas) in canvases {
                        canvas.update(cx, |canvas, cx| {
                            canvas.modifiers_changed(event.modifiers, window, cx);
                        });
                    }
                }),
            )
            .capture_any_mouse_down(cx.listener(|this, _, _, _| {
                this.win.enter_repeat_guard.clicked();
                this.win.decision_key.clicked();
            }))
            .child(count_presses())
            .child(pointer_tracker())
            .child(count_person_presses)
            .child(titlebar)
            .child(middle_row)
            .child(footer);

        // An overlay opening or closing draws again, which stops or starts the card's time.
        // A card whose time is up leaves in this frame.
        self.place_mthop_notice(&theme, window, cx);
        // Before the overlays, so that each of them covers it.
        root = root.children(self.render_mthop_notice(&theme, window, view.clone(), cx));

        // Opaque floating System & Termoth Monitor modal (zero backdrop blur).
        if self.win.monitor_modal_open {
            let modal_model = self.build_monitor_modal_model(cx);
            let modal_actions = MonitorModalActions {
                on_dismiss: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.win.monitor_modal_open = false;
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_focus_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.win.monitor_modal_open = false;
                            this.sync_focus(window, cx);
                            this.jump_to_pane(pane_id, JumpTrigger::Pointer, window, cx);
                            cx.notify();
                        });
                    })
                },
                on_close_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if !this.is_pane_pinned_single_tab(pane_id, cx) {
                                this.request_close(CloseTarget::Pane(pane_id), window, cx);
                            }
                            cx.notify();
                        });
                    })
                },
            };
            root = root.child(render_monitor_modal(
                &theme,
                &modal_model,
                viewport_size,
                &modal_actions,
            ));
        }

        // Opaque `Cmd+J` / `Ctrl+Shift+J` Pending Asks Hub overlay (zero backdrop blur).
        if self.win.control_plane.asks_hub.open {
            let asks_model = self.build_asks_hub_model(cx);
            let asks_actions = AsksHubActions {
                on_open_level: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            // Settings shows under the pointer: a second click is not for it.
                            this.win.swallow_repeat_clicks = true;
                            this.close_asks_hub(window, cx);
                            this.show_approval_level(window, cx);
                        });
                    })
                },
                on_dismiss: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.close_asks_hub(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_refresh: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.refresh_control_plane(cx);
                            this.check_dismiss_support(cx);
                            cx.notify();
                        });
                    })
                },
                on_dismiss_feedback: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.win.control_plane.asks_hub.clear_feedback();
                            cx.notify();
                        });
                    })
                },
                on_select_ask: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.act_on_ask(&ask_id);
                            if this
                                .win
                                .control_plane
                                .select_ask(&this.shared.read(cx).control_plane, &ask_id)
                            {
                                cx.notify();
                            }
                        });
                    })
                },
                on_approve: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.resolve_ask_decision(&ask_id, ApprovalDecision::Approve, cx);
                            cx.notify();
                        });
                    })
                },
                on_deny: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.resolve_ask_decision(&ask_id, ApprovalDecision::Deny, cx);
                            cx.notify();
                        });
                    })
                },
                on_toggle_inspect: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.act_on_ask(&ask_id);
                            this.win
                                .control_plane
                                .toggle_inspect_ask(&this.shared.read(cx).control_plane, &ask_id);
                            cx.notify();
                        });
                    })
                },
                on_jump_to_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.jump_to_pane(pane_id, JumpTrigger::Pointer, window, cx);
                            cx.notify();
                        });
                    })
                },
                on_begin_deny_reason: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.begin_deny_reason(ask_id, cx);
                            cx.notify();
                        });
                    })
                },
                on_cancel_deny_reason: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.end_asks_hub_deny_reason_editing();
                            cx.notify();
                        });
                    })
                },
                on_dismiss_question: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.ask_dismiss_questions(Some(&ask_id), cx);
                            cx.notify();
                        });
                    })
                },
                on_dismiss_old_questions: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.ask_dismiss_questions(None, cx);
                            cx.notify();
                        });
                    })
                },
                on_dismiss_dismiss_report: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.clear_dismiss_report();
                            cx.notify();
                        });
                    })
                },
            };
            self.show_followed_ask(cx);
            root = root.child(render_asks_hub(
                &theme,
                &asks_model,
                viewport_size,
                &self.win.asks_hub_scroll_handle,
                &asks_actions,
            ));
            self.see_mthop_rows(window, cx);
        }
        self.wake_for_mthop_notice(cx);

        if self.win.control_plane.inspector_open {
            let plane = &self.shared.read(cx).control_plane;
            let model = HookInspectorModel {
                state: &self.win.hook_inspector,
                status: HistoryStatus {
                    connected: plane.active_connection_generation().is_some(),
                    loaded: plane.hook_events_loaded,
                    load_failed: plane.hook_events_failed,
                    full_pending: plane.hook_full_pending,
                    cut: plane.hook_cut,
                    older_daemon: plane.hook_events_loaded && plane.hook_instance.is_none(),
                },
            };
            let actions = self.build_hook_inspector_actions(view.clone());
            root = root.child(render_hook_inspector(
                &theme,
                &model,
                viewport_size,
                &actions,
            ));
        }

        // Under the dialogs, which take the keys first.
        root = root.children(self.render_quota(&theme, viewport_size, view.clone(), cx));

        root = root.children(self.render_paste_warning(&theme, view.clone()));

        if let Some(dialog) = &self.win.daemon_restart_dialog {
            let restart_actions = DaemonRestartActions {
                on_confirm: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.confirm_daemon_restart(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_cancel: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.cancel_daemon_restart(window, cx);
                            cx.notify();
                        });
                    })
                },
            };
            root = root.child(render_daemon_restart(
                &theme,
                dialog,
                &self.win.confirmation_scroll,
                &restart_actions,
            ));
        }

        if let Some(dialog) = &self.win.peer_forget.dialog {
            let forget_actions = DaemonRestartActions {
                on_confirm: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.confirm_forget_peers(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_cancel: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.cancel_forget_peers(window, cx);
                            cx.notify();
                        });
                    })
                },
            };
            let choice = dialog.age.map(|age| ConfirmationChoice {
                label: "Not used for more than:".into(),
                options: ForgetAge::ALL
                    .iter()
                    .map(|age| age.label().into())
                    .collect(),
                selected: ForgetAge::ALL
                    .iter()
                    .position(|option| *option == age)
                    .unwrap_or_default(),
                focused: dialog.focus == DialogFocus::Age,
                longest: None,
                on_select: {
                    let view = view.clone();
                    Rc::new(move |index, _, cx| {
                        let Some(age) = ForgetAge::ALL.get(index).copied() else {
                            return;
                        };
                        let _ = view.update(cx, |this, cx| {
                            this.choose_forget_age(age);
                            cx.notify();
                        });
                    })
                },
            });
            root = root.child(render_confirmation(
                &theme,
                dialog.confirmation(),
                dialog.focus == DialogFocus::Confirm,
                &dialog.presses,
                &self.win.confirmation_scroll,
                &forget_actions,
                choice,
            ));
        }

        root = root.children(self.render_dismiss_confirmation(&theme, view.clone()));
        root = root.children(self.render_app_restart(&theme, view.clone(), cx));
        root = root.children(self.render_workspace_close(&theme, view.clone()));

        // Opaque `Cmd/Ctrl+Shift+P` Command Palette overlay (zero backdrop blur).
        if self.win.palette.open {
            let palette_actions = PaletteActions {
                on_execute: {
                    let view = view.clone();
                    Rc::new(move |cmd, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.execute_palette_command(cmd, window, cx);
                        });
                    })
                },
                on_dismiss: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.win.palette.close();
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
            };
            root = root.child(render_palette(&theme, &self.win.palette, &palette_actions));
        }

        // Opaque floating context menu popover for workspaces, tabs, and panes (zero blur).
        root = root.children(self.render_notices(&theme, viewport_size, view.clone()));
        if let Some(menu_state) = self.win.context_menu.as_ref()
            && menu_state.kind != ContextMenuKind::Notices
        {
            let menu_actions = self.build_context_menu_actions(view);
            let offer = match menu_state.kind {
                ContextMenuKind::Pane { pane_id, .. } => {
                    self.resume_header(pane_id, &self.resumable_panes(cx), cx)
                }
                _ => None,
            };
            root = root.child(render_context_menu(
                &theme,
                menu_state,
                viewport_size,
                offer.as_ref(),
                &menu_actions,
            ));
        }

        root
    }
}

const NOT_CONNECTED_NOTICE: &str = "Not connected to the daemon. Reconnect first.";
const STILL_RESUMING: &str = "Still resuming: the tab appears when ready";
const RECONNECTED_RESUMING: &str = "Reconnected while resuming: a tab appears if it opened";

/// What went wrong with a resume, after the session's name when one is known.
fn naming(name: Option<SharedString>, reason: &str) -> String {
    match name {
        Some(name) => format!("{name}: {reason}"),
        None => reason.to_owned(),
    }
}

/// What becomes of the composer draft's terminal after the terminals or the selection changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DraftTarget {
    /// `None` is a draft without a terminal, which no pane closing can discard.
    Pinned(Option<PaneId>),
    /// The person moved to another terminal.
    MovedAway,
}

/// `lives` says whether the pinned terminal is still there.
fn draft_target(pinned: Option<PaneId>, resolved: Option<PaneId>, lives: bool) -> DraftTarget {
    match pinned.filter(|_| lives) {
        Some(target) if resolved != Some(target) => DraftTarget::MovedAway,
        kept => DraftTarget::Pinned(kept),
    }
}

/// Another daemon reuses pane ids, so an old one is never looked up there.
fn carried_draft_target(
    pinned: Option<PaneId>,
    same_daemon: bool,
    live: &HashSet<PaneId>,
) -> Option<PaneId> {
    pinned.filter(|target| same_daemon && live.contains(target))
}

/// The active terminal and each workspace's active tab, so that terminals learned from the
/// daemon take no place that was already taken.
struct Selection {
    project: ProjectId,
    tabs: Vec<(ProjectId, TabId)>,
    /// The selected workspace had no terminal.
    bare: bool,
}

impl Selection {
    /// `None` while there is no active terminal to keep, so that a learned one takes its place.
    fn of(tree: &WorkspaceTree) -> Option<Self> {
        tree.active_pane()?;
        Self::held(tree)
    }

    /// What is selected, also on a workspace without a terminal. `None` with no workspace.
    fn held(tree: &WorkspaceTree) -> Option<Self> {
        Some(Self {
            project: tree.active_project_id()?,
            tabs: tree
                .projects()
                .iter()
                .map(|p| (p.id, p.active_tab))
                .collect(),
            bare: tree.active_pane().is_none(),
        })
    }

    /// Returns the pane now shown where there was no terminal, which is not given the keyboard.
    fn restore(self, tree: &mut WorkspaceTree) -> Option<PaneId> {
        for (project, tab) in self.tabs {
            // Fails for a workspace that had no tab, which keeps the new one.
            let _ = tree.select_tab(project, tab);
        }
        let _ = tree.select_project(self.project);
        tree.active_pane().filter(|_| self.bare)
    }
}

/// Adds the tab of a resumed pane to `project` and leaves the selection where it is. A
/// workspace that had no tab still shows the new one.
fn add_tab_behind(
    tree: &mut WorkspaceTree,
    project: ProjectId,
    tab: TabId,
    title: String,
    pane: PaneId,
) {
    let held = Selection::held(tree);
    // Fails if that workspace was closed: the session's folder then picks one.
    let _ = tree.add_tab(project, tab, title, pane);
    if let Some(held) = held {
        held.restore(tree);
    }
}

/// Footer text for a daemon error, built only from fixed strings.
fn daemon_error_notice(context: &str, reason: Option<&'static str>) -> String {
    let what = match context {
        "restart_daemon" => return RESTART_DAEMON_FAILED.to_owned(),
        "list_panes" => "Could not refresh terminals",
        "spawn_pane" => "Could not open a terminal",
        "attach_pane" => "Could not attach to a terminal",
        _ => "Daemon error",
    };
    match reason {
        Some(reason) => format!("{what}: {reason}"),
        None => what.to_owned(),
    }
}

/// Flattens an already-redacted, control-stripped multiline string to a bounded single-line
/// summary without re-running regex redaction on every render frame.
fn collapse_presanitized_single_line(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter_map(|ch| {
            if matches!(ch, '\n' | '\r' | '\t') {
                Some(' ')
            } else if is_disallowed_ui_char(ch) {
                None
            } else {
                Some(ch)
            }
        })
        .take(max_chars)
        .collect()
}

/// Renders a live 120Hz [`TerminalCanvas`] entity inside `split_view`.
fn render_pane_canvas(
    pane_id: PaneId,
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

    canvas.into_any_element()
}

fn is_chrome_primary_modifier(mods: &gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.platform && !mods.control && !mods.alt && !mods.shift
    } else {
        mods.control && mods.shift && !mods.platform && !mods.alt
    }
}

fn is_settings_shortcut_key(key: &str) -> bool {
    if cfg!(target_os = "macos") {
        key == ","
    } else {
        matches!(key, "," | "<")
    }
}

fn is_chrome_secondary_shift_modifier(mods: &gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.platform && mods.shift && !mods.control && !mods.alt
    } else {
        mods.control && mods.shift && mods.alt && !mods.platform
    }
}

fn is_chrome_focus_modifier(mods: &gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.platform && mods.alt && !mods.control && !mods.shift
    } else {
        mods.control && mods.alt && !mods.platform && !mods.shift
    }
}

fn is_hook_inspector_shortcut(mods: &gpui::Modifiers, key: &str) -> bool {
    is_chrome_secondary_shift_modifier(mods) && key.eq_ignore_ascii_case(HOOK_INSPECTOR_KEY)
}

fn is_text_paste_shortcut(mods: &gpui::Modifiers, key: &str) -> bool {
    let paste_mod = if cfg!(target_os = "macos") {
        mods.platform && !mods.control && !mods.alt && !mods.shift
    } else {
        mods.control && !mods.platform && !mods.alt && !mods.shift
    };
    paste_mod && key.eq_ignore_ascii_case("v")
}

fn is_text_select_all_shortcut(mods: &gpui::Modifiers, key: &str) -> bool {
    let select_mod = if cfg!(target_os = "macos") {
        mods.platform && !mods.control && !mods.alt && !mods.shift
    } else {
        mods.control && !mods.platform && !mods.alt && !mods.shift
    };
    select_mod && key.eq_ignore_ascii_case("a")
}

/// `Cmd` on macOS, `Ctrl` elsewhere, with `+`, `-` or `0`.
fn font_zoom_command(mods: &gpui::Modifiers, key: &str) -> Option<FontCommand> {
    let zoom = if cfg!(target_os = "macos") {
        mods.platform && !mods.control && !mods.alt
    } else {
        mods.control && !mods.platform && !mods.alt
    };
    match key {
        "+" | "=" if zoom => Some(FontCommand::Bigger),
        "-" if zoom && !mods.shift => Some(FontCommand::Smaller),
        "0" if zoom && !mods.shift => Some(FontCommand::DefaultSize),
        _ => None,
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

#[cfg(test)]
mod tests {
    #[test]
    fn a_resumed_tab_takes_the_focus_only_from_where_it_was_asked() {
        let asked = super::PersonAt {
            window: super::WindowKey::default(),
            surface: super::SurfaceMode::AgentView,
            project: Some(super::ProjectId(1)),
            pane: Some(super::PaneId(1)),
            presses: 7,
        };
        let takes = super::resume_takes_focus;
        assert!(takes(asked, asked, false));
        assert!(!takes(asked, asked, true));
        for now in [
            super::PersonAt {
                presses: 8,
                ..asked
            },
            super::PersonAt {
                surface: super::SurfaceMode::Terminal,
                ..asked
            },
            super::PersonAt {
                project: Some(super::ProjectId(2)),
                ..asked
            },
            super::PersonAt {
                pane: Some(super::PaneId(2)),
                ..asked
            },
        ] {
            assert!(!takes(asked, now, false), "{now:?}");
        }
    }

    use super::*;

    #[test]
    fn a_resumed_tab_opened_behind_leaves_the_person_on_an_empty_workspace()
    -> Result<(), Box<dyn std::error::Error>> {
        let (asked, empty) = (ProjectId(1), ProjectId(2));
        let mut tree = WorkspaceTree::new();
        tree.add_project(asked, "p", "/p", TabId(1), "t", PaneId(1))?;
        tree.add_empty_project(empty, "q", "/q")?;
        tree.select_project(empty)?;

        add_tab_behind(&mut tree, asked, TabId(2), "resumed".to_owned(), PaneId(2));

        assert!(tree.contains_pane(PaneId(2)));
        assert_eq!(tree.active_project_id(), Some(empty));
        assert_eq!(tree.active_pane(), None);

        // A terminal found for the empty workspace is shown there, and reported as keyless.
        let held = Selection::held(&tree).ok_or("no selection")?;
        tree.add_tab(empty, TabId(3), "found", PaneId(3))?;
        assert_eq!(held.restore(&mut tree), Some(PaneId(3)));
        assert_eq!(tree.active_project_id(), Some(empty));
        let held = Selection::held(&tree).ok_or("no selection")?;
        assert_eq!(held.restore(&mut tree), None);
        Ok(())
    }

    #[test]
    fn a_composer_draft_leaves_its_terminal_only_when_the_person_moves_away()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mine, other) = (PaneId(1), PaneId(2));
        let mut tree = WorkspaceTree::new();
        tree.add_project(ProjectId(1), "p", "/p", TabId(1), "t", mine)?;
        let selection = Selection::of(&tree).ok_or("no selection")?;
        tree.add_tab(ProjectId(1), TabId(2), "t", other)?;
        selection.restore(&mut tree);
        let after_unknown_pane = tree.active_pane();

        let live = HashSet::from([mine, other]);
        let kept = DraftTarget::Pinned(Some(mine));
        let released = DraftTarget::Pinned(None);
        for (case, got, want) in [
            (
                "same daemon with an unknown pane",
                draft_target(
                    carried_draft_target(Some(mine), true, &live),
                    after_unknown_pane,
                    true,
                ),
                kept,
            ),
            (
                "new daemon reusing the id",
                DraftTarget::Pinned(carried_draft_target(Some(mine), false, &live)),
                released,
            ),
            (
                "filter pane closes under a draft without a terminal",
                draft_target(None, Some(mine), false),
                released,
            ),
            (
                "own terminal exits",
                draft_target(Some(mine), Some(other), false),
                released,
            ),
            (
                "the person selects another terminal",
                draft_target(Some(mine), Some(other), true),
                DraftTarget::MovedAway,
            ),
        ] {
            assert_eq!(got, want, "{case}");
        }
        Ok(())
    }
}
