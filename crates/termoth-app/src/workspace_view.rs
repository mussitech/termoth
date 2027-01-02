mod agent_bar;
mod app_quit;
mod close_stake;
mod daemon_settings;
mod deny_field;
mod dismiss;
mod find;
mod held_keys;
mod local_files;
mod mthop_notice;
mod new_terminals;
mod paste;
mod path_drop;
mod quota;
mod resume;
mod tab_keys;
mod terminal_font;
mod terminal_menu;
mod text_keys;
mod update_flow;
mod workspace_close;

use std::cell::Cell;
use std::collections::hash_map::Entry;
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
    SpringAnimation, SpringConfig, StatefulInteractiveElement, Styled, Subscription, Task,
    WeakEntity, Window, canvas, div, px,
};
use termoth_git::{RepoSnapshot, WorktreeKind};
use termoth_protocol::{
    ApprovalDecision, ApprovalRequest, HookDetailKind, KeyModifiers, MAX_HOOK_EVENTS,
    MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES, MAX_TIMELINE_EVENTS, MouseInput,
    MousePosition, MthopForgetRequest, MthopPeerLocation, MthopPeerStatus, MthopResumeOutcome,
    MthopResumeRefusal, MthopResumeRequest, PaneId, PanePidInfo, PaneStatus, PaneStatusUpdate,
    PaneSummary, PendingAskPriority, PendingAskSource, PendingAskSummary, SpawnPaneRequest,
    TerminalSize,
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
use self::deny_field::{DenyField, HubShortcut};
use self::mthop_notice::MthopNotice;
use self::new_terminals::NewTerminals;
use self::notifications::Notifications;
use self::paste::Pastes;
use self::reduced_motion::Motion;
use self::resume::ResumeState;
use self::terminal_font::TerminalFont;
use self::update_flow::UpdateFlow;
use self::workspace_close::CloseTarget;
use crate::ask_before_closing::AskBeforeClosing;
use crate::chrome::about;
use crate::chrome::accordion::SectionMotion;
use crate::chrome::agent_view::{
    AgentPeerItem, AgentSessionItem, AgentTimelineItem, AgentViewActions, AgentViewFrame,
    AgentViewModel, AskedQuestion, ComposerInputOutcome, ComposerPasteError,
    MAX_COMPOSER_DRAFT_BYTES, MTHOP_INSTALL_COMMAND, PEER_FILTER_MIN_PEERS, PeerAction,
    PeerCursorView, PeerLink, PeerListArea, append_composer_input, append_composer_paste,
    clickable_peer_keys, effective_peer_filter, filter_inline_approvals, group_peers,
    offers_account_resume, offline_group_shown, peer_action, render_agent_view,
    resume_refusal_text, sanitize_composer_input, step_peer_cursor, validate_composer_send_target,
};
use crate::chrome::ask_decision::card_text;
use crate::chrome::asks_hub::{
    AgentQuestion, AsksHubActions, AsksHubAskItem, AsksHubFeedback, AsksHubModel,
    PAYLOAD_TRUNCATION_BYTE_THRESHOLD, ask_list_child_index, can_resolve_ask, format_age,
    format_sha256_short_prefix, render_asks_hub,
};
use crate::chrome::click_sequence::{ClickSequence, ClickTarget};
use crate::chrome::context_menu::{
    ContextMenuActions, ContextMenuKind, ContextMenuState, render_context_menu,
};
use crate::chrome::daemon_restart::{
    ConfirmationChoice, DaemonRestartActions, DaemonRestartDialog, PressGuard, render_confirmation,
    render_daemon_restart,
};
use crate::chrome::daemon_rows::DaemonUnsaved;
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
    AGENT_ROSTER_WIDTH_PX, Panel, PanelActions, PanelBorder, PanelResize,
};
use crate::chrome::peer_actions::{
    DialogFocus, ForgetAge, ForgetDialog, ForgetReport, ForgetTarget, PeerForget, SavedForgetAge,
    is_forgettable_name,
};
use crate::chrome::resume_header::ResumeActions;
use crate::chrome::scroll_hint::scroll_by_key;
use crate::chrome::settings_sheet::{
    SettingsHookEventItem, SettingsSheetActions, SettingsSheetModel, TERMOTH_HOOK_SETUP_COMMAND,
    render_settings_sheet,
};
use crate::chrome::sidebar::{
    SIDEBAR_HAIRLINE_WIDTH, SidebarActions, SidebarPaneItem, SidebarProjectItem,
    SidebarTabDragMove, SidebarTabItem, SidebarWorkspaceDragMove, render_sidebar,
};
use crate::chrome::split_view::{
    PaneHeaderInfo, PaneSpan, SplitPaneActions, SplitResizeCallback, SplitViewContext,
    render_split_node,
};
use crate::chrome::steady_press::count_presses;
use crate::chrome::terminal_font_rows::FontCommand;
use crate::chrome::titlebar::{TitlebarActions, TitlebarState, render_titlebar};
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, InlineRenameState, REDACTOR_UNAVAILABLE_PLACEHOLDER, RenameSurface,
    RenameTarget, SanitizedGitSummary, aggregate_cursor_state, bounded_utf8_prefix,
    chrome_hairline, collapse_home_prefix, current_home_dir, format_display_path,
    format_primary_shortcut, is_disallowed_ui_char, pane_status_to_cursor_state,
    resolve_inline_rename_seed, sanitize_display_text_opt, tab_shortcut_hint, ui_body_font,
    ui_label_font,
};
use crate::control_plane_state::{
    ControlPlaneState, DEFAULT_HOOK_EVENTS_LIMIT, DEFAULT_TIMELINE_LIMIT, HookHistoryUpdate,
    MAX_DENY_REASON_DRAFT_BYTES, PaneAttentionState, SettingsSection, SurfaceMode,
    agent_question_parties, is_ask_resolvable, same_run,
};
use crate::daemon_settings::DaemonSettingsChoice;
use crate::exact_view::{ExactSurface, ExactViewState};
use crate::git_bridge::{
    GitBridge, GitSnapshotCache, GitUiEvent, format_head_ref, is_broken_worktree,
};
use crate::monitor_bridge::{MonitorBridge, MonitorState};
use crate::runtime::{
    DAEMON_VERSION_UNKNOWN, DaemonBridge, DaemonBuild, DaemonStamp, DaemonUiEvent,
    RESTART_DAEMON_FAILED, ResumedPane, SIDEBAR_TOGGLE_RESIZE_SETTLE, SpawnPurpose,
    TokioRuntimeGlobal, same_daemon,
};
use crate::state_persist::{
    Choice, LatestLayout, PersistedUiState, SavedSwitch, StatePersistError, UiStateSaver,
    default_ui_state_path, layout_for_connection, load_ui_state_or_default,
};
use crate::tab_recall::{add_split_tab, split_of};
pub use app_quit::request_quit;
use held_keys::{ArrowDown, EnterRepeatGuard};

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
const MAX_DAEMON_EVENT_BATCH: usize = 32;
const MAX_GIT_EVENT_BATCH: usize = 16;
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
    _canvas_sub: Subscription,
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonNotice {
    text: String,
    important: bool,
}

/// What the footer says until its `×`. Each kind has its own slot, so that none replaces another.
#[derive(Default)]
struct FooterNotices {
    /// What a resume answered.
    resume: Option<String>,
    /// A resume is taking long; not true once it is answered.
    resume_slow: bool,
    /// Why a restart to update did not happen.
    update: Option<String>,
    /// A restart that failed.
    restart: Option<DaemonNotice>,
    /// Latest other daemon error; one slot, so repeats never pile up.
    daemon: Option<DaemonNotice>,
    /// An action was refused for lack of a daemon; not true once one answers.
    offline: bool,
    /// What happened to the clipboard; not an error.
    clipboard: Option<String>,
}

impl FooterNotices {
    /// A failed restart and a later error are both said.
    fn daemon_failed(&mut self, notice: DaemonNotice) {
        if notice.important {
            self.restart = Some(notice);
        } else {
            self.daemon = Some(notice);
        }
    }

    /// Errors stay across a lost connection.
    fn connected(&mut self) {
        self.offline = false;
    }

    /// Only the failure of the restart being retried goes.
    fn retry_restart(&mut self) {
        self.restart = None;
    }

    fn has_error(&self) -> bool {
        self.resume.is_some()
            || self.resume_slow
            || self.update.is_some()
            || self.restart.is_some()
            || self.daemon.is_some()
            || self.offline
    }

    fn text(&self) -> Option<String> {
        let said = [
            self.resume.as_deref(),
            self.resume_slow.then_some(STILL_RESUMING),
            self.update.as_deref(),
            self.restart.as_ref().map(|notice| notice.text.as_str()),
            self.daemon.as_ref().map(|notice| notice.text.as_str()),
            self.offline.then_some(NOT_CONNECTED_NOTICE),
            self.clipboard.as_deref(),
        ];
        let said: Vec<&str> = said.into_iter().flatten().collect();
        (!said.is_empty()).then(|| said.join(" · "))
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

/// The confirmation on screen.
#[derive(Debug, Clone, Copy)]
enum Confirmation {
    AppRestart,
    CloseWorkspace,
    DaemonRestart,
    ForgetPeers,
    Paste,
}

/// Root GPUI desktop shell view owning the workspace split tree, live 120Hz [`TerminalCanvas`]
/// entities, `termoth-daemon` Tokio bridge, `termoth-git` watcher bridge, `termoth-monitor`
/// resource telemetry bridge, persistent `workspace-ui.json` state, and canonical chrome.
pub struct WorkspaceView {
    focus_handle: FocusHandle,
    workspace: WorkspaceTree,
    panes: HashMap<PaneId, PaneEntry>,
    daemon: DaemonBridge,
    daemon_state: DaemonConnectionState,
    daemon_embedded: bool,
    daemon_error: Option<String>,
    daemon_build: DaemonBuild,
    daemon_restart_dialog: Option<DaemonRestartDialog>,
    notices: FooterNotices,
    /// Daemon the pane ids in `workspace` and `persisted_ui` belong to.
    layout_daemon: DaemonStamp,
    /// A connection must not write the layout, so its automatic first terminal is not saved.
    hold_spawn_save: bool,
    /// The file may hold a newer layout than this window: only a change the person makes is
    /// worth writing over it.
    hold_autosave: Cell<bool>,
    control_plane: ControlPlaneState,
    hook_inspector: HookInspectorState,
    /// Hash of the raw pane titles behind the inspector's pane labels.
    hook_labels_key: u64,
    asks_hub_generation: u64,
    asks_hub_deny: DenyField,
    asks_hub_scroll_handle: ScrollHandle,
    asks_hub_action_guard_until: Option<Instant>,
    truncated_ask_ids: HashSet<String>,
    /// By ask id, made once per refresh: redacting on every draw is too slow.
    question_texts: HashMap<String, QuestionText>,
    mthop_notice: MthopNotice,
    agent_roster_scroll_handle: ScrollHandle,
    agent_stream_scroll_handle: ScrollHandle,
    agent_view_expanded_ask_id: Option<String>,
    /// The unredacted command of the open approval card, held only while it is open.
    exact_view: ExactViewState,
    expanded_timeline_events: BTreeSet<String>,
    agent_composer_focused: bool,
    /// Agent View peer list filter; only its query is used.
    agent_peer_filter: FindState,
    agent_peer_filter_focused: bool,
    agent_offline_peers_expanded: bool,
    /// The peer the arrow keys are on, by the daemon's key.
    agent_peer_cursor: Option<u64>,
    agent_peer_cursor_view: PeerCursorView,
    peer_list_area: PeerListArea,
    /// The text of the open confirmation; new for each one.
    confirmation_scroll: ScrollHandle,
    peer_forget: PeerForget,
    question_dismiss: dismiss::QuestionDismiss,
    workspace_close: Option<workspace_close::CloseDialog>,
    workspace_close_check: Option<workspace_close::CloseCheck>,
    /// The daemon's process id and each terminal's shell, as last listed.
    pane_pids: (Option<u32>, Vec<PanePidInfo>),
    /// Set while the peer list header says why a click did not go through.
    peer_notice: Option<PeerNotice>,
    /// No other resume is asked for while one is pending.
    peer_resume: Option<PendingResume>,
    quota: quota::QuotaState,
    /// A resumed pane opened behind the person, until they see it.
    resumed_behind: Option<PaneId>,
    /// A resume lost its connection: the next one looks for its pane.
    resume_unheard: bool,
    /// What the row under the mouse button showed when it went down.
    peer_press: Option<PeerAction>,
    /// What the row the arrows are on showed when they got there.
    peer_cursor_aim: Option<PeerAction>,
    /// Keys, clicks and wheel moves so far; a double-click counts once.
    presses: u64,
    /// A pane shown on a workspace that had no terminal: it gets no keys until the person
    /// clicks, uses a shortcut or goes to it.
    keyless_pane: Option<PaneId>,
    /// A press went to a pane: the rest of its click sequence must not reach that terminal.
    swallow_repeat_clicks: bool,
    enter_repeat_guard: EnterRepeatGuard,
    arrow_down: ArrowDown,
    /// Whether `Cmd` was down at the latest change of the modifiers.
    command_down: bool,
    /// When each waiting pane was seen to start waiting.
    waiting_seen_ms: HashMap<PaneId, u64>,
    agent_bar: AgentBar,
    sidebar_scroll: ScrollHandle,
    /// A jumped-to pane whose sidebar row still has to scroll into view.
    sidebar_reveal: Option<PaneId>,
    agent_composer_draft: String,
    agent_composer_target: Option<PaneId>,
    agent_composer_notice: Option<SharedString>,
    settings_generation: u64,
    settings_animate_enter: bool,
    copied_command: Option<&'static str>,
    _copy_reset_task: Option<Task<()>>,
    git: Option<GitBridge>,
    git_snapshots: GitSnapshotCache,
    monitor: Option<MonitorBridge>,
    monitor_state: MonitorState,
    monitor_modal_open: bool,
    monitor_modal_generation: u64,
    ui_state_saver: Option<UiStateSaver>,
    persisted_ui: PersistedUiState,
    persisted_hydrated: bool,
    panels: PanelResize,
    forget_age: SavedForgetAge,
    reduced_motion: Motion,
    ask_before_closing: SavedSwitch<AskBeforeClosing>,
    /// A quit was confirmed and is under way.
    leaving: bool,
    notifications: Notifications,
    update: UpdateFlow,
    settings_scroll: ScrollHandle,
    redactor: Option<Redactor>,
    next_project_id: u64,
    next_tab_id: u64,
    hovered_sidebar_project: Option<ProjectId>,
    hovered_sidebar_tab: Option<TabId>,
    sidebar_open: bool,
    was_fullscreen: bool,
    palette: PaletteState,
    find_bar: FindState,
    find_search: find::FindSearch,
    inline_rename: Option<InlineRenameState>,
    context_menu: Option<ContextMenuState>,
    live_drag: Option<LiveDragState>,
    last_drag_end: Option<Instant>,
    sidebar_clicks: Rc<Cell<ClickSequence>>,
    /// Whether sidebar rows were sliding at the latest press on the sidebar.
    pressed_while_moving: bool,
    section_motion: HashMap<ProjectId, SectionMotion>,
    terminal_font: TerminalFont,
    new_terminals: NewTerminals,
    pastes: Pastes,
    /// "Copy on select".
    copy_on_select: crate::state_persist::SavedSwitch,
    clipboard_write: crate::state_persist::SavedSwitch,
    daemon_settings: DaemonSettingsChoice,
    daemon_unsaved: DaemonUnsaved,
    default_cwd: PathBuf,
    home_dir: Option<String>,
    last_reported_sizes: HashMap<PaneId, TerminalSize>,
    _focus_sub: Subscription,
    _focus_lost_sub: Subscription,
    _window_activation_sub: Subscription,
    _app_quit_sub: Subscription,
    _exact_view_sub: Subscription,
    _daemon_pump: Task<()>,
    _git_pump: Option<Task<()>>,
    _monitor_pump: Option<Task<()>>,
    resume: ResumeState,
    _pid_poll_task: Task<()>,
}

impl fmt::Debug for WorkspaceView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspaceView")
            .field("daemon_state", &self.daemon_state)
            .field("daemon_embedded", &self.daemon_embedded)
            .field("control_plane", &self.control_plane)
            .field(
                "agent_view_expanded_ask_id_len",
                &self.agent_view_expanded_ask_id.as_ref().map(String::len),
            )
            .field("agent_composer_focused", &self.agent_composer_focused)
            .field("agent_composer_draft_len", &self.agent_composer_draft.len())
            .field("agent_composer_target", &self.agent_composer_target)
            .field(
                "has_agent_composer_notice",
                &self.agent_composer_notice.is_some(),
            )
            .field(
                "expanded_timeline_events_count",
                &self.expanded_timeline_events.len(),
            )
            .field("pane_count", &self.panes.len())
            .field("sidebar_open", &self.sidebar_open)
            .field("was_fullscreen", &self.was_fullscreen)
            .field("palette_open", &self.palette.open)
            .field("find_bar_open", &self.find_bar.open)
            .field("monitor_modal_open", &self.monitor_modal_open)
            .field("inline_rename_active", &self.inline_rename.is_some())
            .field("context_menu_open", &self.context_menu.is_some())
            .field("live_drag_active", &self.live_drag.is_some())
            .field("font_size", &self.terminal_font.saved.choice.size())
            .finish_non_exhaustive()
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl WorkspaceView {
    /// Initializes the workspace shell, loads persisted UI state, connects or starts `termothd`,
    /// launches `GitBridge` and `MonitorBridge`, and pumps bounded `async_channel` streams on
    /// GPUI's foreground executor.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        // Forward root focus back down to the active `TerminalCanvas` whenever no modal or inline
        // editor owns keyboard input, and restore focus automatically if a focused pane unmounts
        // or the window regains OS activation so the active terminal cursor stays solid.
        let focus_sub = cx.on_focus(&focus_handle, window, |this, window, cx| {
            if !this.has_modal_or_inline_focus()
                && matches!(this.control_plane.surface_mode, SurfaceMode::Terminal)
                && this
                    .workspace
                    .active_pane()
                    .is_some_and(|id| this.panes.contains_key(&id))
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
            this.enter_repeat_guard.release_may_be_lost(Instant::now());
            this.refresh_notification_choice(cx);
            this.notifications.set_front(window.is_window_active());
            if window.is_window_active() {
                this.sync_focus(window, cx);
                this.look_for_update_changes(cx);
                this.recheck_notification_refusal(cx);
                this.refresh_system_motion(cx);
            } else {
                this.end_panel_drag(window, cx);
            }
            this.unsee_mthop_notice(window);
            cx.notify();
        });

        // Runs on every change, drawn or not, so the exact command goes as soon as its card does.
        let exact_view_sub = cx.observe_self(|this, _| this.sync_exact_command());

        // Quitting does not always drop the view, so the saver is finished here too.
        let app_quit_sub = cx.on_app_quit(|this, cx| {
            this.save_before_quit();
            let taken_back = this.take_back_notifications(cx);
            async move {
                for dismissed in taken_back {
                    dismissed.await;
                }
            }
        });
        // With its window closed the view is gone before the app quits.
        cx.on_release(|this, cx| {
            this.save_before_quit();
            for dismissed in this.take_back_notifications(cx) {
                dismissed.detach();
            }
        })
        .detach();
        // Looked for at once, so that Settings rarely opens without the shells.
        cx.defer_in(window, |this, _, cx| this.find_shells(cx));
        cx.defer_in(window, Self::attach_notifications);

        Self::quit_on_window_close(window, cx);

        let rt_handle = cx.global::<TokioRuntimeGlobal>().handle();
        let (daemon, daemon_rx) = DaemonBridge::start(rt_handle);

        let home_dir = current_home_dir();
        let process_cwd = std::env::current_dir().ok();
        let default_cwd = resolve_startup_cwd(process_cwd.as_deref(), home_dir.as_deref());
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

        let (persisted_ui, ui_state_saver) = match default_ui_state_path() {
            Ok(path) => {
                let loaded = load_ui_state_or_default(&path);
                let saver = match UiStateSaver::spawn(path) {
                    Ok(saver) => Some(saver),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to spawn background UI state saver");
                        None
                    }
                };
                (loaded, saver)
            }
            Err(err) => {
                tracing::debug!(error = %err, "UI state directory unavailable; running ephemeral");
                (PersistedUiState::default(), None)
            }
        };

        let choices = ui_state_saver.as_ref().map_or_else(
            || persisted_ui.clone(),
            |saver| saver.with_choices(&persisted_ui),
        );
        let reduced_motion = Motion::new(choices.reduced_motion, cx);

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

        let (monitor, monitor_pump) = match MonitorBridge::start() {
            Ok((monitor, monitor_rx)) => {
                let pump = cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    while let Ok(mut latest) = monitor_rx.recv().await {
                        while let Ok(newer) = monitor_rx.try_recv() {
                            latest = newer;
                        }
                        let updated = this.update(cx, |view, cx| {
                            view.monitor_state.apply_snapshot(latest);
                            view.observe_agents(cx);
                            cx.notify();
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                });
                (Some(monitor), Some(pump))
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to start system monitor bridge");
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
                            view.watch_awaited_dialog(|view| {
                                view.handle_daemon_event(ev, window, cx)
                            });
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

        let pid_poll_task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(PID_POLL_INTERVAL).await;
                let keep_alive = this.update(cx, |view, cx| {
                    view.refresh_notification_choice(cx);
                    view.notifications.hold_front();
                    view.sync_notifications(cx);
                    if matches!(view.daemon_state, DaemonConnectionState::Connected) {
                        view.daemon.list_pane_pids();
                        if view.agent_bar.panes.any() {
                            view.daemon.read_agent_reports();
                        }
                        let unsaved = view
                            .ui_state_saver
                            .as_ref()
                            .is_some_and(UiStateSaver::has_unsaved);
                        view.poll_recall(unsaved, cx);
                        if view.resume.poll_is_due() {
                            view.daemon.list_mthop_peers();
                        }
                    }
                });
                if keep_alive.is_err() {
                    break;
                }
            }
        });

        let daemon_settings = daemon.saved_daemon_settings().unwrap_or_default();
        Self {
            focus_handle,
            workspace: WorkspaceTree::new(),
            panes: HashMap::new(),
            daemon,
            daemon_state: DaemonConnectionState::Connecting,
            daemon_embedded: false,
            daemon_error: None,
            daemon_build: DaemonBuild::Current,
            daemon_restart_dialog: None,
            notices: FooterNotices::default(),
            layout_daemon: persisted_ui.daemon_stamp(),
            hold_spawn_save: false,
            hold_autosave: Cell::new(false),
            control_plane: ControlPlaneState::default(),
            hook_inspector: HookInspectorState::default(),
            hook_labels_key: 0,
            asks_hub_generation: 0,
            asks_hub_deny: DenyField::default(),
            asks_hub_scroll_handle: ScrollHandle::default(),
            asks_hub_action_guard_until: None,
            truncated_ask_ids: HashSet::new(),
            question_texts: HashMap::new(),
            mthop_notice: MthopNotice::default(),
            agent_roster_scroll_handle: ScrollHandle::default(),
            agent_stream_scroll_handle: ScrollHandle::default(),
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
            peer_forget: PeerForget::default(),
            question_dismiss: dismiss::QuestionDismiss::default(),
            workspace_close: None,
            workspace_close_check: None,
            pane_pids: (None, Vec::new()),
            peer_notice: None,
            peer_resume: None,
            quota: quota::QuotaState::default(),
            resumed_behind: None,
            resume_unheard: false,
            peer_press: None,
            peer_cursor_aim: None,
            presses: 0,
            keyless_pane: None,
            swallow_repeat_clicks: false,
            enter_repeat_guard: EnterRepeatGuard::default(),
            arrow_down: ArrowDown::default(),
            command_down: false,
            waiting_seen_ms: HashMap::new(),
            agent_bar: AgentBar::default(),
            sidebar_scroll: ScrollHandle::new(),
            sidebar_reveal: None,
            agent_composer_draft: String::new(),
            agent_composer_target: None,
            agent_composer_notice: None,
            settings_generation: 0,
            settings_animate_enter: false,
            copied_command: None,
            _copy_reset_task: None,
            git,
            git_snapshots: GitSnapshotCache::default(),
            monitor,
            monitor_state: MonitorState::default(),
            monitor_modal_open: false,
            monitor_modal_generation: 0,
            ui_state_saver,
            panels: PanelResize::new(choices.panels),
            forget_age: SavedForgetAge::new(choices.forget_age),
            reduced_motion,
            ask_before_closing: SavedSwitch::new(choices.ask_before_closing),
            leaving: false,
            notifications: Notifications::new(),
            terminal_font: TerminalFont::new(choices.terminal_font, cx),
            new_terminals: NewTerminals::new(choices.new_terminals),
            pastes: Pastes::new(choices.paste_warning),
            copy_on_select: crate::state_persist::SavedSwitch::new(choices.copy_on_select),
            clipboard_write: crate::state_persist::SavedSwitch::new(choices.clipboard_write),
            daemon_settings,
            daemon_unsaved: DaemonUnsaved::default(),
            update: UpdateFlow::start(cx),
            settings_scroll: ScrollHandle::new(),
            persisted_ui,
            persisted_hydrated: false,
            redactor,
            next_project_id: 1,
            next_tab_id: 1,
            hovered_sidebar_project: None,
            hovered_sidebar_tab: None,
            sidebar_open: true,
            was_fullscreen: window.is_fullscreen() || window.is_simple_fullscreen(),
            palette: PaletteState::default(),
            find_bar: FindState::default(),
            find_search: find::FindSearch::default(),
            inline_rename: None,
            context_menu: None,
            live_drag: None,
            last_drag_end: None,
            sidebar_clicks: Rc::default(),
            pressed_while_moving: false,
            section_motion: HashMap::new(),
            default_cwd,
            home_dir,
            last_reported_sizes: HashMap::new(),
            _focus_sub: focus_sub,
            _focus_lost_sub: focus_lost_sub,
            _window_activation_sub: window_activation_sub,
            _app_quit_sub: app_quit_sub,
            _exact_view_sub: exact_view_sub,
            _daemon_pump: daemon_pump,
            _git_pump: git_pump,
            _monitor_pump: monitor_pump,
            resume: ResumeState::watch(window, cx),
            _pid_poll_task: pid_poll_task,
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

    fn layout_snapshot(&self) -> Option<PersistedUiState> {
        let redactor = self.redactor.as_ref()?;
        let mut snapshot = PersistedUiState::capture(&self.workspace, Some(redactor));
        snapshot.set_daemon_stamp(self.layout_daemon);
        snapshot.keep_choices_of(&self.persisted_ui);
        self.write_sessions(&mut snapshot);
        Some(snapshot)
    }

    /// An empty layout still waiting for its panes must not replace the saved one.
    fn layout_pending(&self) -> bool {
        !self.persisted_hydrated && self.workspace.projects().is_empty()
    }

    /// Saves a change nobody made by hand.
    fn autosave_layout(&self) {
        if !self.hold_autosave.get() {
            self.schedule_ui_state_save();
        }
    }

    /// Saves a change the person made.
    fn schedule_ui_state_save(&self) {
        self.hold_autosave.set(false);
        let Some(saver) = self.ui_state_saver.as_ref() else {
            return;
        };
        if self.layout_pending() || self.resume.hold_save() {
            return;
        }
        if let Some(snapshot) = self.layout_snapshot() {
            saver.schedule(snapshot);
        }
    }

    /// Saves one preference. `true` when only this window holds it.
    fn save_choice(&self, choice: Choice, value: &impl serde::Serialize) -> bool {
        self.ui_state_saver
            .as_ref()
            .is_none_or(|saver| !saver.save_choice(choice, value))
    }

    fn sanitize(&self, raw: &str) -> String {
        sanitize_display_text_opt(self.redactor.as_ref(), raw, DEFAULT_MAX_DISPLAY_CHARS)
    }

    fn sanitize_control_plane_text(&self, raw: &str, max_bytes: usize) -> String {
        if raw.is_empty() {
            return String::new();
        }
        match self.redactor.as_ref() {
            Some(redactor) => redactor.redact_and_sanitize(raw, true, max_bytes),
            None => REDACTOR_UNAVAILABLE_PLACEHOLDER.to_owned(),
        }
    }

    fn sanitize_control_plane_multiline(&self, raw: &str) -> String {
        if raw.is_empty() {
            return String::new();
        }
        match self.redactor.as_ref() {
            Some(redactor) => redactor.redact_and_sanitize(raw, false, MAX_PROTOCOL_TEXT_BYTES),
            None => REDACTOR_UNAVAILABLE_PLACEHOLDER.to_owned(),
        }
    }

    fn sync_control_plane_active(&self) {
        self.daemon
            .set_control_plane_active(self.control_plane.is_control_plane_active());
    }

    const fn is_approval_surface_visible(&self) -> bool {
        self.control_plane.asks_hub.open
            || matches!(self.control_plane.surface_mode, SurfaceMode::AgentView)
    }

    fn blur_agent_composer(&mut self) -> bool {
        let changed = self.agent_composer_focused
            || self.agent_composer_notice.is_some()
            || self.agent_peer_filter_focused;
        self.agent_composer_focused = false;
        self.agent_peer_filter_focused = false;
        self.agent_composer_notice = None;
        changed
    }

    fn clear_agent_composer(&mut self) {
        self.agent_composer_focused = false;
        self.agent_composer_draft.clear();
        self.agent_composer_target = None;
        self.agent_composer_notice = None;
    }

    /// The draft keeps its text and loses its terminal; it cannot be sent until the composer
    /// is focused again.
    fn release_agent_composer_target(&mut self) {
        self.agent_composer_focused = false;
        self.agent_composer_target = None;
        self.agent_composer_notice = None;
    }

    /// A reconnect never discards the draft. It stays on its terminal while the same daemon
    /// still has it. Otherwise it follows the active terminal, and cannot be sent until the
    /// user focuses the composer again.
    fn carry_agent_composer_draft(
        &mut self,
        pinned: Option<PaneId>,
        same_daemon: bool,
        live: &HashSet<PaneId>,
    ) {
        self.blur_agent_composer();
        self.agent_composer_target =
            carried_draft_target(pinned, same_daemon, live).filter(|target| {
                !self.agent_composer_draft.is_empty() && self.workspace.select_pane(*target).is_ok()
            });
    }

    fn reconcile_agent_composer_target(&mut self) {
        // Nothing can be sent until a daemon answers, which decides where the draft goes.
        if !matches!(self.daemon_state, DaemonConnectionState::Connected) {
            return;
        }
        let pinned = self.agent_composer_target;
        let lives = pinned.is_some_and(|pane| self.workspace.contains_pane(pane));
        match draft_target(pinned, self.resolve_agent_composer_target_pane(), lives) {
            DraftTarget::Discard => self.clear_agent_composer(),
            DraftTarget::Pinned(None) if pinned.is_some() => self.release_agent_composer_target(),
            DraftTarget::Pinned(_) => {}
        }
    }

    fn reset_peer_list_state(&mut self) {
        self.agent_peer_filter_focused = false;
        self.agent_peer_cursor = None;
        self.peer_notice = None;
    }

    fn leave_agent_view_surface(&mut self) {
        self.clear_agent_composer();
        self.reset_peer_list_state();
        self.quota.close_sheet();
        self.agent_view_expanded_ask_id = None;
        self.control_plane.set_surface_mode(SurfaceMode::Terminal);
        if !self.is_approval_surface_visible() {
            self.asks_hub_action_guard_until = None;
        }
        self.sync_control_plane_active();
    }

    fn cleanup_closed_pane_control_plane(&mut self, pane_id: PaneId) {
        self.resume.pane_closed(pane_id);
        let before_blocking = self
            .is_approval_surface_visible()
            .then(|| self.blocking_ask_order());
        // A restarted terminal is still in the tree here, so the reconcile cannot tell.
        if self.agent_composer_target == Some(pane_id) {
            self.release_agent_composer_target();
        }
        if self.control_plane.on_pane_closed(pane_id) {
            self.expanded_timeline_events.clear();
            self.daemon.list_timeline(None, DEFAULT_TIMELINE_LIMIT);
        } else {
            self.prune_expanded_timeline_events();
        }
        self.reconcile_agent_composer_target();
        self.prune_truncated_ask_ids();
        self.prune_agent_view_expanded_ask();
        self.arm_asks_hub_action_guard_if_shifted(before_blocking.as_deref());
        let _ = self.sync_asks_hub_deny_reason_editing();
        self.waiting_seen_ms.remove(&pane_id);
        self.agent_bar.forget(pane_id);
    }

    fn sanitize_path(&self, raw: &str) -> String {
        format_display_path(
            self.redactor.as_ref(),
            raw,
            self.home_dir.as_deref(),
            DEFAULT_MAX_DISPLAY_CHARS,
        )
    }

    fn sanitized_tab_fallback_title(&self, path: &Path) -> String {
        self.sanitize(&default_tab_fallback_title(path, self.home_dir.as_deref()))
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
        if let Some(git) = self.git.as_ref()
            && let Some(valid) = path.to_str().and_then(sanitize_local_cwd)
        {
            git.watch_dir(valid);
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

    fn has_modal_or_inline_focus(&self) -> bool {
        self.inline_rename.is_some() || self.has_overlay() || self.find_bar.open
    }

    /// A menu or modal layered over the chrome.
    fn has_overlay(&self) -> bool {
        self.overlays().contains(&true)
    }

    /// Each menu or modal, whether it is open. A new one goes here: it then takes the focus
    /// from the terminal, and a held key that closes it stops there.
    fn overlays(&self) -> [bool; 12] {
        [
            self.context_menu.is_some(),
            self.palette.open,
            self.monitor_modal_open,
            self.control_plane.asks_hub.open,
            self.control_plane.settings_open,
            self.control_plane.inspector_open,
            self.daemon_restart_dialog.is_some(),
            self.peer_forget.dialog.is_some(),
            self.update.dialog_open(),
            self.quota.sheet_open(),
            self.workspace_close.is_some(),
            self.pastes.dialog.is_some(),
        ]
    }

    /// Everything a key can close or answer: the overlays and what is not one of them.
    fn open_to_keys(&self) -> impl Iterator<Item = bool> + use<> {
        self.overlays().into_iter().chain([
            self.inline_rename.is_some(),
            self.find_bar.open,
            self.live_drag.is_some(),
            // Over the asks list, and in it.
            self.dismiss_dialog_open(),
            self.asks_hub_deny.editing().is_some(),
            // What `Escape` clears in the Agent View, one at a time.
            self.agent_peer_cursor.is_some(),
            !self.agent_peer_filter.query.is_empty(),
            self.agent_peer_filter_focused,
        ])
    }

    /// Whether a dialog stays open for an answer still to come. What is not a key press and
    /// can remove it runs inside `watch_awaited_dialog`.
    fn awaits_answer(&self) -> bool {
        (self.workspace_close.is_some() && self.workspace_close_check.is_some())
            || self.quota.awaits_answer()
    }

    /// Runs `change`, and notes a dialog that awaited an answer and that it removed, as a
    /// press may still be on its way to it.
    fn watch_awaited_dialog(&mut self, change: impl FnOnce(&mut Self)) {
        let awaited = self.awaits_answer();
        change(self);
        if awaited && self.workspace_close.is_none() && !self.quota.sheet_open() {
            self.enter_repeat_guard.closed_on_answer(Instant::now());
        }
    }

    fn focus_active_canvas(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane_id) = self.workspace.active_pane()
            && self.keyless_pane != Some(pane_id)
            && let Some(entry) = self.panes.get(&pane_id)
        {
            let handle = entry.canvas.read(cx).focus_handle();
            window.focus(&handle, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn sync_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_or_inline_focus()
            || matches!(self.control_plane.surface_mode, SurfaceMode::AgentView)
        {
            window.focus(&self.focus_handle, cx);
        } else {
            self.focus_active_canvas(window, cx);
        }
    }

    fn close_transient_overlays(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.quota.close_sheet();
        self.palette.close();
        self.daemon_restart_dialog = None;
        self.peer_forget.dialog = None;
        self.workspace_close = None;
        self.workspace_close_check = None;
        self.update.close_dialog();
        self.pastes.dialog = None;
        self.monitor_modal_open = false;
        self.inline_rename = None;
        self.blur_agent_composer();
        if self.find_bar.open {
            self.end_find(cx);
        }
        self.question_dismiss.close_dialog();
        if self.control_plane.asks_hub.open {
            self.cancel_asks_hub_deny_reason_editing();
            self.control_plane.close_asks_hub();
            if !self.is_approval_surface_visible() {
                self.asks_hub_action_guard_until = None;
            }
        }
        if self.control_plane.settings_open {
            self.control_plane.close_settings();
            self.settings_animate_enter = false;
            self.copied_command = None;
            self._copy_reset_task = None;
        }
        self.release_hook_inspector();
        self.sync_control_plane_active();
    }

    fn pane_badge(&self, pane_id: PaneId) -> SessionBadgeKind {
        let entry = self.panes.get(&pane_id);
        let osc_title = entry.and_then(|e| e.title.as_deref());
        let proc_name = self.monitor_state.foreground_process(pane_id);
        detect_session_badge(osc_title, proc_name)
    }

    fn tab_badge(&self, tab: &TabState) -> SessionBadgeKind {
        let active_badge = self.pane_badge(tab.active_pane);
        if active_badge != SessionBadgeKind::Shell {
            return active_badge;
        }
        let mut best: Option<(usize, SessionBadgeKind)> = None;
        for pane_id in tab.root.pane_ids() {
            let badge = self.pane_badge(pane_id);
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

    fn pane_auto_display_title(&self, pane_id: PaneId) -> String {
        let entry = self.panes.get(&pane_id);
        let osc = entry
            .and_then(|e| e.title.as_deref())
            .map(|raw| self.sanitize(raw));
        let cwd = entry
            .and_then(|e| e.cwd.as_deref())
            .map(|raw| self.sanitize_path(raw));
        let fallback = self
            .workspace
            .projects()
            .iter()
            .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
            .map(|p| self.sanitized_tab_fallback_title(&p.root_path))
            .unwrap_or_else(|| "Shell".to_owned());
        smart_session_title(
            self.resumed_name(pane_id),
            osc.as_deref(),
            cwd.as_deref(),
            &fallback,
        )
    }

    fn pane_display_title(&self, pane_id: PaneId) -> String {
        if let Some(custom) = self
            .workspace
            .pane_custom_title(pane_id)
            .map(|raw| self.sanitize(raw))
            .filter(|s| !s.trim().is_empty())
        {
            return smart_session_title(Some(&custom), None, None, "Shell");
        }
        self.pane_auto_display_title(pane_id)
    }

    fn tab_auto_display_title(&self, tab: &TabState, project: &ProjectState) -> String {
        let entry = self.panes.get(&tab.active_pane);
        let osc = entry
            .and_then(|e| e.title.as_deref())
            .map(|raw| self.sanitize(raw));
        let cwd = entry
            .and_then(|e| e.cwd.as_deref())
            .map(|raw| self.sanitize_path(raw));
        let fallback = if !tab.title.trim().is_empty() && tab.title.trim() != "/" {
            self.sanitize(&tab.title)
        } else {
            self.sanitized_tab_fallback_title(&project.root_path)
        };
        smart_session_title(
            self.resumed_name(tab.active_pane),
            osc.as_deref(),
            cwd.as_deref(),
            &fallback,
        )
    }

    fn tab_display_title(&self, tab: &TabState, project: &ProjectState) -> String {
        if let Some(custom) = tab
            .custom_title
            .as_deref()
            .map(|raw| self.sanitize(raw))
            .filter(|s| !s.trim().is_empty())
        {
            return smart_session_title(Some(&custom), None, None, "Shell");
        }
        self.tab_auto_display_title(tab, project)
    }

    fn pane_cwd_or_project(&self, pane_id: PaneId, project: &ProjectState) -> PathBuf {
        if let Some(cwd) = self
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
        let (initial, placeholder) = match target {
            RenameTarget::Workspace(project_id) => {
                let current = self
                    .workspace
                    .projects()
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| self.sanitize(&p.name))
                    .unwrap_or_default();
                (current.clone(), current)
            }
            RenameTarget::Tab(tab_id) => self
                .workspace
                .projects()
                .iter()
                .find_map(|project| {
                    project.tabs.iter().find(|t| t.id == tab_id).map(|tab| {
                        let custom = tab.custom_title.as_deref().map(|raw| self.sanitize(raw));
                        let auto_title = self.tab_auto_display_title(tab, project);
                        resolve_inline_rename_seed(custom.as_deref(), &auto_title)
                    })
                })
                .unwrap_or_default(),
            RenameTarget::Pane(pane_id) => {
                let custom = self
                    .workspace
                    .pane_custom_title(pane_id)
                    .map(|raw| self.sanitize(raw));
                let auto_title = self.pane_auto_display_title(pane_id);
                resolve_inline_rename_seed(custom.as_deref(), &auto_title)
            }
        };
        self.inline_rename = Some(InlineRenameState::start(
            target,
            surface,
            &initial,
            &placeholder,
        ));
        self.sync_focus(window, cx);
    }

    fn commit_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.inline_rename.take() else {
            return;
        };
        if self.redactor.is_none() {
            self.sync_focus(window, cx);
            return;
        }
        let sanitized = state
            .trimmed_draft()
            .map(|draft| self.sanitize(&draft))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        match state.target {
            RenameTarget::Workspace(project_id) => {
                if let Some(name) = sanitized {
                    let prev_name = self
                        .workspace
                        .projects()
                        .iter()
                        .find(|p| p.id == project_id)
                        .map(|p| p.name.clone());
                    if self.workspace.rename_project(project_id, name).is_ok() {
                        let next_name = self
                            .workspace
                            .projects()
                            .iter()
                            .find(|p| p.id == project_id)
                            .map(|p| p.name.as_str());
                        if prev_name.as_deref() != next_name {
                            self.schedule_ui_state_save();
                        }
                    }
                }
            }
            RenameTarget::Tab(tab_id) => {
                let prev_title = self
                    .workspace
                    .projects()
                    .iter()
                    .flat_map(|p| p.tabs.iter())
                    .find(|t| t.id == tab_id)
                    .and_then(|t| t.custom_title.clone());
                if self.workspace.rename_tab(tab_id, sanitized).is_ok() {
                    let next_title = self
                        .workspace
                        .projects()
                        .iter()
                        .flat_map(|p| p.tabs.iter())
                        .find(|t| t.id == tab_id)
                        .and_then(|t| t.custom_title.as_deref());
                    if prev_title.as_deref() != next_title {
                        self.schedule_ui_state_save();
                    }
                }
            }
            RenameTarget::Pane(pane_id) => {
                let prev_title = self.workspace.pane_custom_title(pane_id).map(str::to_owned);
                if self.workspace.rename_pane(pane_id, sanitized).is_ok()
                    && prev_title.as_deref() != self.workspace.pane_custom_title(pane_id)
                {
                    self.schedule_ui_state_save();
                }
            }
        }
        self.sync_focus(window, cx);
    }

    fn cancel_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inline_rename = None;
        self.sync_focus(window, cx);
    }

    fn dismiss_inline_rename_if_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline_rename.is_some() {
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
        let Some(rename) = self.inline_rename.as_ref() else {
            return;
        };
        let targets_closing = match rename.target {
            RenameTarget::Workspace(pid) => closing_project == Some(pid),
            RenameTarget::Tab(tid) => {
                closing_tab == Some(tid)
                    || closing_project.is_some_and(|pid| {
                        self.workspace
                            .projects()
                            .iter()
                            .find(|p| p.id == pid)
                            .is_some_and(|p| p.tabs.iter().any(|t| t.id == tid))
                    })
                    || closing_pane.is_some_and(|pane_id| {
                        self.workspace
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
                        self.workspace
                            .projects()
                            .iter()
                            .flat_map(|p| p.tabs.iter())
                            .find(|t| t.id == tid)
                            .is_some_and(|t| t.root.contains_pane(pane_id))
                    })
                    || closing_project.is_some_and(|pid| {
                        self.workspace
                            .projects()
                            .iter()
                            .find(|p| p.id == pid)
                            .is_some_and(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
                    })
            }
        };
        if targets_closing {
            self.inline_rename = None;
        } else {
            self.commit_inline_rename(window, cx);
        }
    }

    fn prune_stale_overlays(&mut self) {
        self.prune_workspace_close();
        if let Some(rename) = self.inline_rename.as_ref() {
            let valid = match (rename.target, rename.surface) {
                (RenameTarget::Workspace(pid), RenameSurface::Sidebar) => {
                    self.sidebar_open && self.workspace.projects().iter().any(|p| p.id == pid)
                }
                (RenameTarget::Workspace(_), _) => false,
                (RenameTarget::Tab(tid), RenameSurface::Sidebar) => {
                    self.sidebar_open
                        && self
                            .workspace
                            .projects()
                            .iter()
                            .any(|p| !p.collapsed && p.tabs.iter().any(|t| t.id == tid))
                }
                (RenameTarget::Tab(_), RenameSurface::PaneHeader) => false,
                (RenameTarget::Pane(pane_id), RenameSurface::Sidebar) => {
                    self.sidebar_open
                        && self.workspace.projects().iter().any(|p| {
                            !p.collapsed
                                && p.tabs
                                    .iter()
                                    .any(|t| t.pane_count() > 1 && t.root.contains_pane(pane_id))
                        })
                }
                (RenameTarget::Pane(pane_id), RenameSurface::PaneHeader) => {
                    self.workspace.active_tab().is_some_and(|t| {
                        t.root.contains_pane(pane_id)
                            && (t.pane_count() >= 2 || t.zoomed_pane == Some(pane_id))
                    })
                }
            };
            if !valid {
                self.inline_rename = None;
            }
        }

        if let Some(menu) = self.context_menu.as_ref() {
            let valid = match menu.kind {
                ContextMenuKind::Workspace { project_id, .. } => {
                    self.workspace.projects().iter().any(|p| p.id == project_id)
                }
                ContextMenuKind::Tab {
                    project_id, tab_id, ..
                } => self
                    .workspace
                    .projects()
                    .iter()
                    .any(|p| p.id == project_id && p.tabs.iter().any(|t| t.id == tab_id)),
                ContextMenuKind::Pane {
                    tab_id, pane_id, ..
                }
                | ContextMenuKind::Terminal {
                    tab_id, pane_id, ..
                } => self
                    .workspace
                    .projects()
                    .iter()
                    .flat_map(|p| p.tabs.iter())
                    .any(|t| t.id == tab_id && t.root.contains_pane(pane_id)),
            };
            if !valid {
                self.context_menu = None;
            }
        }
    }

    fn start_live_drag(&mut self, kind: LiveDragKind, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        // A drag from the second press of a name double-click undoes the first click's toggle,
        // before the snapshot a cancelled drag returns to.
        if let (_, Some((project_id, true))) = self.sidebar_clicks.get().release()
            && self.workspace.toggle_project_collapsed(project_id).is_ok()
        {
            self.schedule_ui_state_save();
        }
        self.forget_sidebar_clicks();
        self.live_drag = Some(LiveDragState {
            kind,
            pre_drag_workspace: self.workspace.clone(),
            last_pointer_y: None,
            mutated: false,
        });
    }

    fn forget_sidebar_clicks(&self) {
        self.sidebar_clicks.set(self.sidebar_clicks.get().forget());
    }

    fn is_post_drop_click_suppressed(&self) -> bool {
        should_suppress_post_drop_click(self.last_drag_end, Instant::now())
    }

    /// A click aimed at a sliding row can hit its neighbour, whether the rows were moving at the
    /// press or are moving at the release.
    fn is_row_target_unsettled(&self) -> bool {
        self.pressed_while_moving || self.is_accordion_animating()
    }

    /// Rows slide while a section opens or closes.
    fn is_accordion_animating(&self) -> bool {
        let now = Instant::now();
        self.section_motion.values().any(|m| m.is_running(now))
    }

    /// Records section open/close changes, whatever caused them, before the sidebar renders.
    fn sync_section_motion(&mut self, animate: bool) {
        let now = Instant::now();
        let projects = self.workspace.projects();
        self.section_motion
            .retain(|id, _| projects.iter().any(|p| p.id == *id));
        if let Some(ClickTarget::WorkspaceName(id)) = self.sidebar_clicks.get().origin()
            && !projects.iter().any(|p| p.id == id)
        {
            self.sidebar_clicks.set(self.sidebar_clicks.get().forget());
        }
        for project in projects {
            let open = !project.collapsed;
            self.section_motion
                .entry(project.id)
                .or_insert_with(|| SectionMotion::new(open))
                .observe(open, animate, now);
        }
    }

    fn ensure_live_drag(&mut self, kind: LiveDragKind, cx: &mut Context<Self>) {
        if self.live_drag.is_none() {
            self.start_live_drag(kind, cx);
        }
    }

    fn locate_tab(&self, tab_id: TabId) -> Option<(ProjectId, usize, bool)> {
        for project in self.workspace.projects() {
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
    ) -> Option<usize> {
        let project = self
            .workspace
            .projects()
            .iter()
            .find(|p| p.id == target_project_id)?;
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
            .workspace
            .projects()
            .iter()
            .position(|p| p.id == mv.dragged_project_id);
        let last_y = self.live_drag.as_ref().and_then(|d| d.last_pointer_y);
        if let Some(drag) = self.live_drag.as_mut() {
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
            .workspace
            .reorder_project(mv.dragged_project_id, dest_idx)
            .is_ok()
        {
            if let Some(drag) = self.live_drag.as_mut() {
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
        let last_slot = self.workspace.projects().len().saturating_sub(1);
        let current_idx = self
            .workspace
            .projects()
            .iter()
            .position(|p| p.id == dragged_project_id);
        if current_idx.is_none_or(|idx| idx >= last_slot) {
            return false;
        }
        if self
            .workspace
            .reorder_project(dragged_project_id, last_slot)
            .is_ok()
        {
            if let Some(drag) = self.live_drag.as_mut() {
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
        let Some((cur_pid, cur_idx, tab_pinned)) = self.locate_tab(mv.dragged_tab_id) else {
            return false;
        };
        let same_project_idx = if cur_pid == mv.target_project_id {
            Some(cur_idx)
        } else {
            None
        };
        let last_y = self.live_drag.as_ref().and_then(|d| d.last_pointer_y);
        if let Some(drag) = self.live_drag.as_mut() {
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
        ) else {
            return false;
        };
        if cur_pid == mv.target_project_id && cur_idx == dest_idx {
            return false;
        }
        if self
            .workspace
            .reorder_tab(mv.dragged_tab_id, mv.target_project_id, dest_idx)
            .is_ok()
        {
            let _ = self
                .workspace
                .set_project_collapsed(mv.target_project_id, false);
            if let Some(drag) = self.live_drag.as_mut() {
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
        let Some((cur_pid, _, tab_pinned)) = self.locate_tab(tab_id) else {
            return false;
        };
        if cur_pid == target_project_id {
            return false;
        }
        let Some(dest_idx) = self.clamp_tab_destination(tab_id, tab_pinned, target_project_id, 0)
        else {
            return false;
        };
        if self
            .workspace
            .reorder_tab(tab_id, target_project_id, dest_idx)
            .is_ok()
        {
            let _ = self
                .workspace
                .set_project_collapsed(target_project_id, false);
            if let Some(drag) = self.live_drag.as_mut() {
                drag.mutated = true;
            }
            return true;
        }
        false
    }

    fn finish_live_drag(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(drag) = self.live_drag.take() else {
            return;
        };
        self.last_drag_end = Some(Instant::now());
        if drag.mutated {
            self.evict_hidden_tab_images(window.as_deref_mut(), cx);
            self.resync_visible_kitty_images(cx);
            self.schedule_ui_state_save();
        }
        if let Some(win) = window {
            self.sync_focus(win, cx);
        }
    }

    fn finish_live_drag_from_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.live_drag.take() else {
            return;
        };
        self.last_drag_end = Some(Instant::now());
        if drag.mutated {
            self.schedule_ui_state_save();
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
        let Some(drag) = self.live_drag.take() else {
            return;
        };
        self.last_drag_end = Some(Instant::now());
        cx.stop_active_drag(window);
        if drag.mutated {
            // Non-destructive rollback: restore project order, collapsed flags, and surviving tab
            // placement without replacing `self.workspace`, preserving async status/title updates
            // or spawned/exited panes that arrived mid-drag.
            let mut proj_dest_idx = 0usize;
            for saved_proj in drag.pre_drag_workspace.projects() {
                if self
                    .workspace
                    .reorder_project(saved_proj.id, proj_dest_idx)
                    .is_ok()
                {
                    proj_dest_idx = proj_dest_idx.saturating_add(1);
                }
                let _ = self
                    .workspace
                    .set_project_collapsed(saved_proj.id, saved_proj.collapsed);
                let mut tab_dest_idx = 0usize;
                for saved_tab in &saved_proj.tabs {
                    if self.workspace.contains_tab(saved_tab.id)
                        && self
                            .workspace
                            .reorder_tab(saved_tab.id, saved_proj.id, tab_dest_idx)
                            .is_ok()
                    {
                        tab_dest_idx = tab_dest_idx.saturating_add(1);
                    }
                }
            }
            let fallback_active_project = self.workspace.active_project_id();
            for saved_proj in drag.pre_drag_workspace.projects() {
                let _ = self
                    .workspace
                    .select_tab(saved_proj.id, saved_proj.active_tab);
            }
            let restored_active_project = drag
                .pre_drag_workspace
                .active_project_id()
                .filter(|&pid| self.workspace.select_project(pid).is_ok());
            if restored_active_project.is_none()
                && let Some(fallback_pid) = fallback_active_project
            {
                let _ = self.workspace.select_project(fallback_pid);
            }
            self.reconcile_agent_composer_target();
            self.evict_hidden_tab_images(Some(window), cx);
            self.resync_visible_kitty_images(cx);
            self.sync_focus(window, cx);
        }
    }

    fn save_panel_width(&mut self, panel: Panel) {
        let widths = self.panels.widths;
        let (choice, width) = match panel {
            Panel::Sidebar => (Choice::SidebarWidth, widths.sidebar_width),
            Panel::AgentRoster => (Choice::AgentRosterWidth, widths.agent_roster_width),
        };
        if self.save_choice(choice, &width) {
            self.panels.keep_over_load();
        }
    }

    /// Saves the age chosen in Settings or in the open confirmation, which follows it.
    fn choose_forget_age(&mut self, age: ForgetAge) {
        if let Some(dialog) = self.peer_forget.dialog.as_mut()
            && dialog.age.is_some()
        {
            dialog.set_age(age);
            self.confirmation_scroll
                .set_offset(gpui::point(px(0.0), px(0.0)));
        }
        self.forget_age.age = age;
        if self.save_choice(Choice::ForgetAge, &age) {
            self.forget_age.keep_over_load();
        }
    }

    /// Ends a border drag that no button-up is going to end.
    fn end_panel_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.panels.dragged() {
            cx.stop_active_drag(window);
            if self.panels.finish() {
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
            Panel::AgentRoster => {
                let sidebar = if self.sidebar_open {
                    self.panels
                        .widths
                        .shown(Panel::Sidebar, sidebar_default, window_width)
                } else {
                    0.0
                };
                (AGENT_ROSTER_WIDTH_PX, window_width - sidebar)
            }
        }
    }

    fn drag_panel(&mut self, panel: Panel, pointer: f32, window: &Window, cx: &mut Context<Self>) {
        let (default, room) = self.panel_room(panel, window, cx);
        let started = self.panels.dragged().is_none();
        if self.panels.drag_to(panel, pointer, default, room) {
            if started && panel == Panel::Sidebar {
                self.hold_resizes_while_sidebar_drags(cx);
            }
            cx.notify();
        }
    }

    /// Keeps the resize hold open for as long as the drag lasts, pauses included, so shells get
    /// one settled size after the release.
    fn hold_resizes_while_sidebar_drags(&self, cx: &mut Context<Self>) {
        self.daemon.hold_resizes_for(SIDEBAR_TOGGLE_RESIZE_SETTLE);
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor()
                    .timer(SIDEBAR_TOGGLE_RESIZE_SETTLE / 2)
                    .await;
                let held = this.update(cx, |view, cx| {
                    let held =
                        view.panels.dragged() == Some(Panel::Sidebar) && cx.has_active_drag();
                    if held {
                        view.daemon.hold_resizes_for(SIDEBAR_TOGGLE_RESIZE_SETTLE);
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

    fn set_sidebar_open(&mut self, open: bool) {
        if self.sidebar_open != open {
            self.daemon.hold_resizes_for(SIDEBAR_TOGGLE_RESIZE_SETTLE);
            self.sidebar_open = open;
            self.forget_sidebar_clicks();
            if !open {
                self.hovered_sidebar_project = None;
                self.hovered_sidebar_tab = None;
            }
        }
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        // The panels move under the pointer.
        self.end_panel_drag(window, cx);
        self.set_sidebar_open(!self.sidebar_open);
        self.sync_focus(window, cx);
    }

    fn toggle_collapse_workspace(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        if self.workspace.toggle_project_collapsed(project_id).is_ok() {
            self.schedule_ui_state_save();
        }
        self.sync_focus(window, cx);
    }

    fn switch_workspace(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_inline_rename_if_active(window, cx);
        self.blur_agent_composer();
        let prev_pane = self.workspace.active_pane();
        let _ = self.workspace.select_project(project_id);
        self.reconcile_agent_composer_target();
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
            .workspace
            .projects()
            .iter()
            .find(|p| p.id == project_id)
            .map(|p| p.tabs.is_empty())
        else {
            return;
        };
        // With no tab row to click, the header is also how an empty workspace gets selected.
        if empty {
            self.switch_workspace(project_id, window, cx);
        }
        self.toggle_collapse_workspace(project_id, window, cx);
        self.sidebar_clicks
            .set(self.sidebar_clicks.get().toggled(project_id));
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

    fn is_pane_pinned_single_tab(&self, pane_id: PaneId) -> bool {
        self.workspace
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
        self.context_menu = Some(ContextMenuState { kind, position });
        self.sync_focus(window, cx);
    }

    fn dismiss_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.sync_focus(window, cx);
    }

    fn toggle_monitor_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.monitor_modal_open {
            self.monitor_modal_open = false;
        } else {
            self.close_transient_overlays(cx);
            self.monitor_modal_open = true;
            self.monitor_modal_generation = self.monitor_modal_generation.wrapping_add(1);
            if matches!(self.daemon_state, DaemonConnectionState::Connected) {
                self.daemon.list_pane_pids();
            }
            if let Some(monitor) = self.monitor.as_ref() {
                monitor.refresh_now();
            }
        }
        self.sync_focus(window, cx);
    }

    fn blocking_ask_order(&self) -> Vec<String> {
        self.control_plane
            .pending_asks
            .iter()
            .filter(|ask| {
                matches!(
                    ask.priority,
                    PendingAskPriority::P0Critical | PendingAskPriority::P1Approval
                )
            })
            .map(|ask| ask.ask_id.clone())
            .collect()
    }

    fn arm_approval_surface_mount_guard(&mut self) {
        if !self.is_approval_surface_visible() {
            self.asks_hub_action_guard_until = None;
            return;
        }
        if self.control_plane.blocking_ask_count() > 0 {
            let target = Instant::now() + ASKS_HUB_REORDER_ACTION_GUARD;
            let next = self
                .asks_hub_action_guard_until
                .map_or(target, |existing| existing.max(target));
            self.asks_hub_action_guard_until = Some(next);
        }
    }

    fn arm_asks_hub_action_guard_if_shifted(&mut self, before: Option<&[String]>) {
        if !self.is_approval_surface_visible() {
            return;
        }
        let Some(before) = before else {
            return;
        };
        let after = self.blocking_ask_order();
        if before != after.as_slice() {
            let target = Instant::now() + ASKS_HUB_REORDER_ACTION_GUARD;
            let next = self
                .asks_hub_action_guard_until
                .map_or(target, |existing| existing.max(target));
            self.asks_hub_action_guard_until = Some(next);
        }
    }

    fn toggle_agent_view_inspect_ask(&mut self, ask_id: &str) {
        if self.agent_view_expanded_ask_id.as_deref() == Some(ask_id) {
            self.agent_view_expanded_ask_id = None;
            return;
        }
        let valid = self
            .control_plane
            .pending_asks
            .iter()
            .any(|ask| ask.ask_id == ask_id && is_ask_resolvable(ask));
        if valid {
            self.agent_view_expanded_ask_id = Some(ask_id.to_owned());
        }
    }

    fn prune_agent_view_expanded_ask(&mut self) {
        if let Some(expanded_id) = self.agent_view_expanded_ask_id.as_deref() {
            let still_valid = self
                .control_plane
                .pending_asks
                .iter()
                .any(|ask| ask.ask_id == expanded_id && is_ask_resolvable(ask));
            if !still_valid {
                self.agent_view_expanded_ask_id = None;
            }
        }
    }

    /// Requests the exact command of the card now open, and drops any other.
    fn sync_exact_command(&mut self) {
        let target = self
            .control_plane
            .exact_target(self.agent_view_expanded_ask_id.as_deref());
        if let Some(target) = self.exact_view.sync(target) {
            self.daemon.request_exact_command(target);
        }
    }

    fn prune_expanded_timeline_events(&mut self) {
        self.expanded_timeline_events.retain(|id| {
            self.control_plane
                .timeline
                .iter()
                .any(|ev| ev.event_id == *id)
        });
    }

    fn set_timeline_filter(&mut self, pane_id: Option<PaneId>) {
        let target = pane_id.filter(|pid| self.workspace.contains_pane(*pid));
        if self.control_plane.set_timeline_filter_pane(target) {
            self.expanded_timeline_events.clear();
            self.reconcile_agent_composer_target();
            self.daemon.list_timeline(target, DEFAULT_TIMELINE_LIMIT);
        }
    }

    fn toggle_timeline_filter_pane(&mut self, pane_id: PaneId) {
        if self.control_plane.timeline_filter_pane == Some(pane_id) {
            self.set_timeline_filter(None);
        } else {
            self.set_timeline_filter(Some(pane_id));
        }
    }

    fn toggle_timeline_event_expanded(&mut self, event_id: &str) {
        if event_id.is_empty() {
            return;
        }
        if self.expanded_timeline_events.remove(event_id) {
            return;
        }
        let has_detail = self
            .control_plane
            .timeline
            .iter()
            .any(|ev| ev.event_id == event_id && !ev.summary.trim().is_empty());
        if !has_detail {
            return;
        }
        if self.expanded_timeline_events.len() >= MAX_TIMELINE_EVENTS {
            self.prune_expanded_timeline_events();
            if self.expanded_timeline_events.len() >= MAX_TIMELINE_EVENTS {
                let _ = self.expanded_timeline_events.pop_first();
            }
        }
        self.expanded_timeline_events.insert(event_id.to_owned());
    }

    fn resolve_agent_composer_target_pane(&self) -> Option<PaneId> {
        self.control_plane
            .timeline_filter_pane
            .filter(|pid| self.workspace.contains_pane(*pid))
            .or_else(|| {
                self.workspace
                    .active_pane()
                    .filter(|pid| self.workspace.contains_pane(*pid))
            })
    }

    fn focus_agent_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal_or_inline_focus()
            || !matches!(self.control_plane.surface_mode, SurfaceMode::AgentView)
            || !matches!(self.daemon_state, DaemonConnectionState::Connected)
            || self.redactor.is_none()
        {
            self.agent_composer_focused = false;
            return;
        }
        let Some(target) = self.resolve_agent_composer_target_pane() else {
            self.agent_composer_focused = false;
            return;
        };
        if self
            .agent_composer_target
            .is_some_and(|pinned| pinned != target)
        {
            self.clear_agent_composer();
        }
        self.agent_peer_filter_focused = false;
        // `Enter` is the composer's from here, also after it loses focus on its own.
        self.agent_peer_cursor = None;
        self.agent_composer_focused = true;
        self.agent_composer_target = Some(target);
        self.agent_composer_notice = None;
        window.focus(&self.focus_handle, cx);
    }

    fn focus_agent_peer_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blur_agent_composer();
        if !self.has_modal_or_inline_focus() {
            self.agent_peer_filter_focused = true;
            window.focus(&self.focus_handle, cx);
        }
    }

    /// Whether typing goes to the peer filter, which is only on screen for a long list.
    fn agent_peer_filter_captures_keys(&self) -> bool {
        self.agent_peer_filter_focused
            && self.control_plane.mthop_peers.len() > PEER_FILTER_MIN_PEERS
    }

    fn paste_into_agent_composer(&mut self, cx: &App) -> bool {
        if !self.agent_composer_focused
            || !matches!(self.control_plane.surface_mode, SurfaceMode::AgentView)
            || !matches!(self.daemon_state, DaemonConnectionState::Connected)
            || self.redactor.is_none()
        {
            return false;
        }
        self.reconcile_agent_composer_target();
        if !self.agent_composer_focused || self.agent_composer_target.is_none() {
            return true;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return false;
        };
        match append_composer_paste(&mut self.agent_composer_draft, &text) {
            Ok(_) => {
                self.agent_composer_notice = None;
                true
            }
            Err(ComposerPasteError::ExceedsLimit) => {
                self.agent_composer_notice = Some(SharedString::from(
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
        if !matches!(self.control_plane.surface_mode, SurfaceMode::AgentView)
            || self.has_modal_or_inline_focus()
        {
            return false;
        }
        if !matches!(self.daemon_state, DaemonConnectionState::Connected) || self.redactor.is_none()
        {
            self.blur_agent_composer();
            return true;
        }
        // A send drawn before a reconnect: the draft has no terminal until focused again.
        if self.agent_composer_target.is_none() {
            return false;
        }
        let current_resolved = self.resolve_agent_composer_target_pane();
        let pane_exists = self.workspace.contains_pane(expected_target);
        if !validate_composer_send_target(
            self.agent_composer_target,
            current_resolved,
            expected_target,
            pane_exists,
        ) {
            self.clear_agent_composer();
            return true;
        }
        let cleaned = sanitize_composer_input(&self.agent_composer_draft, MAX_COMPOSER_DRAFT_BYTES);
        if cleaned.trim().is_empty() {
            return false;
        }
        let mut bytes = Vec::with_capacity(cleaned.len().saturating_add(1));
        bytes.extend_from_slice(cleaned.as_bytes());
        bytes.push(b'\r');
        self.resume.memory.note_input(expected_target);
        if let Some(entry) = self.panes.get(&expected_target) {
            entry
                .canvas
                .update(cx, |canvas, _| canvas.forget_pending_scrolls());
        }
        if self.daemon.send_input_async(expected_target, bytes) {
            self.agent_composer_draft.clear();
            self.agent_composer_notice = None;
        } else {
            self.agent_composer_notice =
                Some(SharedString::from("Terminal input queue busy — try again"));
        }
        true
    }

    fn prune_truncated_ask_ids(&mut self) {
        self.truncated_ask_ids.retain(|id| {
            self.control_plane
                .pending_asks
                .iter()
                .any(|ask| ask.ask_id == *id)
        });
    }

    fn scroll_asks_hub_to_selected(&self) {
        if let Some(selected_id) = self.control_plane.asks_hub.selected_ask_id.as_deref()
            && let Some(idx) = self
                .control_plane
                .pending_asks
                .iter()
                .position(|ask| ask.ask_id == selected_id)
        {
            // The first ask sits under its group heading: scroll to the top so both show.
            let child = if idx == 0 {
                0
            } else {
                ask_list_child_index(&self.control_plane.pending_asks, idx)
            };
            self.asks_hub_scroll_handle.scroll_to_item(child);
        }
    }

    fn ask_is_actionable(&self, ask_id: &str) -> bool {
        self.control_plane
            .pending_asks
            .iter()
            .find(|ask| ask.ask_id == ask_id)
            .is_some_and(|ask| {
                let in_flight = ask
                    .approval_id
                    .is_some_and(|id| self.control_plane.is_resolution_in_flight(id));
                can_resolve_ask(ask, in_flight)
            })
    }

    /// Closes the deny field for anything but the person ending it.
    fn cancel_asks_hub_deny_reason_editing(&mut self) {
        self.asks_hub_deny
            .close(&self.control_plane.asks_hub.deny_reason_draft);
        self.control_plane.asks_hub.clear_deny_reason_draft();
    }

    fn end_asks_hub_deny_reason_editing(&mut self) {
        self.asks_hub_deny.end();
        self.control_plane.asks_hub.clear_deny_reason_draft();
    }

    fn payload_of(&self, ask_id: &str) -> Option<[u8; 32]> {
        self.control_plane
            .pending_asks
            .iter()
            .find(|ask| ask.ask_id == ask_id)
            .and_then(|ask| ask.payload_sha256)
    }

    /// A click on an ask. On another one it closes the field, and the shortcuts then wait for
    /// one more act.
    fn act_on_ask(&mut self, ask_id: &str) {
        match self.asks_hub_deny.editing() {
            Some(editing) if editing != ask_id => self.cancel_asks_hub_deny_reason_editing(),
            _ => self.asks_hub_deny.act(),
        }
    }

    /// Only the person asks for the field: "Deny with reason…".
    fn begin_deny_reason(&mut self, ask_id: String) {
        self.act_on_ask(&ask_id);
        if !self.control_plane.select_ask(&ask_id)
            || !self.ask_is_actionable(&ask_id)
            || self.asks_hub_deny.editing() == Some(ask_id.as_str())
        {
            return;
        }
        self.control_plane.asks_hub.clear_deny_reason_draft();
        let payload = self.payload_of(&ask_id);
        if let Some(kept) = self.asks_hub_deny.open(ask_id, payload) {
            self.control_plane.asks_hub.set_deny_reason_draft(&kept);
        }
    }

    /// Run after every change to the pending asks: a field and a kept text go with their
    /// approval and its command.
    fn sync_asks_hub_deny_reason_editing(&mut self) -> Option<String> {
        let editing = self.asks_hub_deny.editing().map(str::to_owned);
        let editing = editing.filter(|id| {
            let still_valid = self.control_plane.asks_hub.selected_ask_id.as_deref()
                == Some(id.as_str())
                && self.ask_is_actionable(id)
                && self.payload_of(id) == self.asks_hub_deny.payload_sha256();
            if !still_valid {
                self.cancel_asks_hub_deny_reason_editing();
            }
            still_valid
        });
        // Until the first snapshot of a connection an approval not listed may still be open.
        if self.control_plane.has_snapshot() {
            let asks = &self.control_plane.pending_asks;
            self.asks_hub_deny.forget_unless(|ask_id, payload| {
                asks.iter()
                    .any(|ask| ask.ask_id == ask_id && ask.payload_sha256 == payload)
            });
        }
        editing
    }

    fn open_asks_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        self.control_plane.open_asks_hub();
        self.asks_hub_generation = self.asks_hub_generation.wrapping_add(1);
        self.asks_hub_deny
            .list_opened(&self.control_plane.asks_hub.deny_reason_draft);
        self.control_plane.asks_hub.clear_deny_reason_draft();
        self.arm_approval_surface_mount_guard();
        self.scroll_asks_hub_to_selected();
        self.dismiss_on_hub_opened(cx);
        self.sync_control_plane_active();
        self.daemon
            .refresh_control_plane(self.control_plane.timeline_filter_pane);
        self.sync_focus(window, cx);
    }

    fn close_asks_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_asks_hub_deny_reason_editing();
        self.control_plane.close_asks_hub();
        if !self.is_approval_surface_visible() {
            self.asks_hub_action_guard_until = None;
        }
        self.sync_control_plane_active();
        self.sync_focus(window, cx);
    }

    fn toggle_asks_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.control_plane.asks_hub.open {
            self.close_asks_hub(window, cx);
        } else {
            self.open_asks_hub(window, cx);
        }
    }

    fn open_settings(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_transient_overlays(cx);
        let active_before = self.control_plane.is_control_plane_active();
        self.control_plane.open_settings(section);
        self.settings_scroll = ScrollHandle::new();
        self.settings_generation = self.settings_generation.wrapping_add(1);
        self.settings_animate_enter = !cx.global::<TermothTheme>().source.reduced_motion;
        self.open_terminal_font_rows(cx);
        self.read_daemon_settings();
        self.sync_control_plane_active();
        if active_before && matches!(section, SettingsSection::Hooks) {
            self.daemon
                .list_hook_events(Some(DEFAULT_HOOK_EVENTS_LIMIT));
        }
        self.sync_focus(window, cx);
    }

    /// Opens Settings on About, for the application menu.
    pub fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Settings closes what is open: a rename is committed, the asks list closes.
        self.dismiss_inline_rename_if_active(window, cx);
        self.open_settings(SettingsSection::About, window, cx);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.control_plane.close_settings();
        self.settings_animate_enter = false;
        self.copied_command = None;
        self._copy_reset_task = None;
        self.sync_control_plane_active();
        self.sync_focus(window, cx);
    }

    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.control_plane.settings_open {
            self.close_settings(window, cx);
        } else {
            self.open_settings(self.control_plane.settings_section, window, cx);
        }
    }

    fn select_settings_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        let active_before = self.control_plane.is_control_plane_active();
        self.control_plane.settings_section = section;
        self.settings_scroll = ScrollHandle::new();
        self.open_terminal_font_rows(cx);
        self.read_daemon_settings();
        self.sync_control_plane_active();
        if active_before && matches!(section, SettingsSection::Hooks) {
            self.daemon
                .list_hook_events(Some(DEFAULT_HOOK_EVENTS_LIMIT));
        }
    }

    fn set_surface_mode(&mut self, mode: SurfaceMode, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_inline_rename_if_active(window, cx);
        if self.control_plane.surface_mode == mode {
            self.sync_focus(window, cx);
            return;
        }
        if matches!(mode, SurfaceMode::AgentView) && self.find_bar.open {
            self.end_find(cx);
        }
        self.control_plane.set_surface_mode(mode);
        self.quota.close_sheet();
        if matches!(mode, SurfaceMode::AgentView) {
            self.read_quota(false);
        }
        if matches!(mode, SurfaceMode::Terminal) {
            self.clear_agent_composer();
            self.reset_peer_list_state();
            self.agent_view_expanded_ask_id = None;
            if !self.is_approval_surface_visible() {
                self.asks_hub_action_guard_until = None;
            }
        } else {
            self.arm_approval_surface_mount_guard();
        }
        self.sync_control_plane_active();
        if matches!(mode, SurfaceMode::AgentView) {
            self.daemon
                .refresh_control_plane(self.control_plane.timeline_filter_pane);
        }
        self.sync_focus(window, cx);
    }

    fn toggle_surface_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.control_plane.surface_mode {
            SurfaceMode::Terminal => SurfaceMode::AgentView,
            SurfaceMode::AgentView => SurfaceMode::Terminal,
        };
        self.set_surface_mode(next, window, cx);
    }

    fn resolve_ask_decision(&mut self, ask_id: &str, decision: ApprovalDecision) {
        // The exact command arriving can resize its card under the pointer, like a reorder.
        if self
            .asks_hub_action_guard_until
            .is_some_and(|until| Instant::now() < until)
            || self
                .exact_view
                .resized_within(ASKS_HUB_REORDER_ACTION_GUARD)
        {
            return;
        }
        // Only preserve the deny-reason draft when actively editing the exact target ask.
        if self.asks_hub_deny.editing() != Some(ask_id) {
            self.cancel_asks_hub_deny_reason_editing();
        }
        let _ = self.control_plane.select_ask(ask_id);
        let Some(req) = self.control_plane.begin_resolution(ask_id, decision) else {
            return;
        };
        // Sent from its own field.
        if self.asks_hub_deny.editing().is_some() {
            self.asks_hub_deny.end();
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
        self.daemon.resolve_approval(
            req.approval_id,
            req.expected_payload_sha256,
            req.decision,
            reason,
        );
    }

    fn jump_to_pane(
        &mut self,
        pane_id: PaneId,
        trigger: JumpTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace.contains_pane(pane_id) {
            return;
        }
        match trigger {
            JumpTrigger::Enter => self.enter_repeat_guard.arm(Instant::now()),
            JumpTrigger::Pointer => self.swallow_repeat_clicks = true,
            JumpTrigger::Direct => {}
        }
        self.keyless_pane = None;
        self.resumed_behind.take_if(|behind| *behind == pane_id);
        self.release_hook_inspector();
        self.cancel_asks_hub_deny_reason_editing();
        self.control_plane.close_asks_hub();
        self.clear_agent_composer();
        self.reset_peer_list_state();
        self.quota.close_sheet();
        self.agent_view_expanded_ask_id = None;
        self.control_plane.set_surface_mode(SurfaceMode::Terminal);
        if !self.is_approval_surface_visible() {
            self.asks_hub_action_guard_until = None;
        }
        self.sync_control_plane_active();
        let prev_pane = self.workspace.active_pane();
        let target_project = self
            .workspace
            .projects()
            .iter()
            .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
            .map(|p| (p.id, p.collapsed));
        if let Some((project_id, true)) = target_project {
            let _ = self.workspace.set_project_collapsed(project_id, false);
            self.schedule_ui_state_save();
        }
        let _ = self.workspace.select_pane(pane_id);
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn open_hook_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        self.control_plane.inspector_open = true;
        self.hook_inspector
            .reset(!cx.global::<TermothTheme>().source.reduced_motion);
        self.hook_labels_key = 0;
        self.control_plane.open_hook_history();
        self.refresh_hook_inspector_rows();
        self.sync_control_plane_active();
        self.daemon
            .reload_hook_events(Some(u32::try_from(MAX_HOOK_EVENTS).unwrap_or(u32::MAX)));
        self.sync_focus(window, cx);
    }

    /// Closes the panel and returns the history poll to its small page.
    fn release_hook_inspector(&mut self) {
        if !self.control_plane.inspector_open {
            return;
        }
        self.control_plane.inspector_open = false;
        self.control_plane.release_hook_history();
        self.daemon
            .list_hook_events(Some(DEFAULT_HOOK_EVENTS_LIMIT));
    }

    fn close_hook_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_hook_inspector();
        self.sync_control_plane_active();
        self.sync_focus(window, cx);
    }

    /// Redacts the titles of the named panes again only when a raw title changed.
    fn sync_hook_pane_labels(&mut self) {
        if !self.control_plane.inspector_open {
            return;
        }
        let open: Vec<PaneId> = self
            .hook_inspector
            .named_panes()
            .iter()
            .copied()
            .filter(|pane_id| self.workspace.contains_pane(*pane_id))
            .collect();
        let mut hasher = DefaultHasher::new();
        for pane_id in &open {
            let entry = self.panes.get(pane_id);
            (
                pane_id.0,
                self.workspace.pane_custom_title(*pane_id),
                entry.and_then(|e| e.title.as_deref()),
                entry.and_then(|e| e.cwd.as_deref()),
                // The fallback title comes from the project holding the pane.
                self.workspace
                    .projects()
                    .iter()
                    .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(*pane_id)))
                    .map(|p| &p.root_path),
            )
                .hash(&mut hasher);
        }
        let key = hasher.finish();
        if key == self.hook_labels_key {
            return;
        }
        self.hook_labels_key = key;
        let labels = open
            .into_iter()
            .map(|pane_id| {
                (
                    pane_id,
                    SharedString::from(self.pane_display_title(pane_id)),
                )
            })
            .collect();
        self.hook_inspector.set_pane_labels(labels);
    }

    fn refresh_hook_inspector_rows(&mut self) {
        if self.control_plane.inspector_open {
            self.hook_inspector.set_events(
                &self.control_plane.hook_events,
                self.control_plane.hook_instance,
            );
            self.sync_hook_pane_labels();
        }
    }

    fn apply_hook_inspector_filters(&mut self) {
        self.hook_inspector.apply_filters();
    }

    fn clear_hook_inspector_filters(&mut self) {
        self.hook_inspector.filters = Filters::default();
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
        let focus = self.hook_inspector.focus;
        let command = mods.platform || mods.control;
        match key {
            "escape" => self.close_hook_inspector(window, cx),
            _ if is_hook_inspector_shortcut(mods, key) => self.close_hook_inspector(window, cx),
            "tab" => self.hook_inspector.focus_step(!mods.shift),
            // With a row open, `Shift` reads its detail instead of moving the selection.
            "up" | "down" | "pageup" | "pagedown" | "home" | "end"
                if mods.shift && self.hook_inspector.has_open_detail() =>
            {
                self.hook_inspector.scroll_detail(match key {
                    "up" => SelectionMove::Up(1),
                    "down" => SelectionMove::Down(1),
                    "pageup" => SelectionMove::Up(0),
                    "pagedown" => SelectionMove::Down(0),
                    "home" => SelectionMove::First,
                    _ => SelectionMove::Last,
                });
            }
            "up" => self.hook_inspector.move_selection(SelectionMove::Up(1)),
            "down" => self.hook_inspector.move_selection(SelectionMove::Down(1)),
            // A step of zero is one page.
            "pageup" => self.hook_inspector.move_selection(SelectionMove::Up(0)),
            "pagedown" => self.hook_inspector.move_selection(SelectionMove::Down(0)),
            "home" => self.hook_inspector.move_selection(SelectionMove::First),
            "end" => self.hook_inspector.move_selection(SelectionMove::Last),
            "enter" if event.is_held => {}
            "enter" if command => {
                if let Some(pane_id) = self.hook_inspector.selected_pane() {
                    self.jump_to_pane(pane_id, JumpTrigger::Enter, window, cx);
                }
            }
            "enter" | "space" | "right" if focus.is_chip() => {
                self.hook_inspector.cycle_focused(true);
                self.apply_hook_inspector_filters();
            }
            "left" if focus.is_chip() => {
                self.hook_inspector.cycle_focused(false);
                self.apply_hook_inspector_filters();
            }
            "enter" if self.hook_inspector.has_no_match() => self.clear_hook_inspector_filters(),
            "enter" => self.hook_inspector.toggle_selected_detail(),
            "backspace" | "delete" => {
                if command {
                    self.hook_inspector.filters.text.clear();
                } else {
                    self.hook_inspector.pop_char();
                }
                self.apply_hook_inspector_filters();
            }
            _ if is_text_paste_shortcut(mods, key) => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.hook_inspector.push_text(&text);
                    self.apply_hook_inspector_filters();
                }
            }
            _ => {
                let typed = ks.key_char.as_deref().filter(|text| {
                    !command && !mods.alt && !text.chars().all(is_disallowed_ui_char)
                });
                if let Some(text) = typed {
                    self.hook_inspector.push_text(text);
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
                        this.hook_inspector.focus = focus;
                        cx.notify();
                    });
                })
            },
            on_cycle: {
                let view = view.clone();
                Rc::new(move |focus, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.hook_inspector.focus = focus;
                        this.hook_inspector.cycle_focused(true);
                        this.apply_hook_inspector_filters();
                        cx.notify();
                    });
                })
            },
            on_sort: {
                let view = view.clone();
                Rc::new(move |sort, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.hook_inspector.sort = sort;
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
                        this.hook_inspector.focus = InspectorFocus::List;
                        this.hook_inspector.toggle_detail(id);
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
        self.copied_command = Some(key);
        self._copy_reset_task = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = this.update(cx, |view, cx| {
                view.copied_command = None;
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
        let mut next = self.control_plane.asks_hub.deny_reason_draft.clone();
        next.push_str(&filtered);
        self.control_plane.asks_hub.set_deny_reason_draft(&next);
        true
    }

    fn pop_deny_reason_char(&mut self) -> bool {
        let mut next = self.control_plane.asks_hub.deny_reason_draft.clone();
        if next.pop().is_some() {
            self.control_plane.asks_hub.set_deny_reason_draft(&next);
            true
        } else {
            false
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

    fn set_daemon_build(
        &mut self,
        build: DaemonBuild,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.daemon_build = build;
        self.palette.offer_daemon_restart = self.daemon_build.offers_restart();
        // A confirmation never carries over to another connection.
        self.dismiss_on_connection_change(cx);
        let forget = self.peer_forget.dialog.take();
        let app_restart = self.update.dialog.take();
        let quitting = self.is_quit_under_way();
        let close = self.workspace_close.take();
        self.workspace_close_check = None;
        if quitting {
            // It asks again, or goes on without a connection. An unanswered question is dropped
            // below and the app stays.
            cx.defer_in(window, Self::quit_from_window);
        }
        if self.daemon_restart_dialog.take().is_some()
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
        if self.workspace.contains_pane(pane_id) {
            self.jump_to_pane(pane_id, trigger, window, cx);
        } else {
            if trigger == JumpTrigger::Enter {
                self.enter_repeat_guard.arm(Instant::now());
            }
            self.peer_notice = Some(PeerNotice {
                text: "That pane has closed".into(),
                expiry: None,
            });
            self.daemon.list_mthop_peers();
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

    fn person_at(&self) -> PersonAt {
        PersonAt {
            surface: self.control_plane.surface_mode,
            project: self.workspace.active_project_id(),
            pane: self.workspace.active_pane(),
            presses: self.presses,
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
            self.enter_repeat_guard.arm(Instant::now());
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
        if self.peer_resume.is_some() || self.refuse_while_disconnected(cx) {
            return false;
        }
        self.peer_notice = None;
        let size = self.default_terminal_size(cx);
        let sent = match account {
            Some(account) => self.daemon.resume_mthop_session_on(session, size, account),
            None => self.daemon.resume_mthop_session(session, size),
        };
        if sent {
            self.peer_resume = Some(PendingResume {
                key: session.key,
                asked: self.person_at(),
                slot: None,
            });
        }
        sent
    }

    /// Says something about a resume where the person can see it: over the peer list, or in the
    /// footer, which stays until dismissed.
    fn say_about_resume(&mut self, text: impl Into<SharedString>) {
        let text = text.into();
        if matches!(self.control_plane.surface_mode, SurfaceMode::AgentView) {
            self.peer_notice = Some(PeerNotice { text, expiry: None });
            // The notice stays until a few seconds after the new list is in.
            self.daemon.list_mthop_peers();
        } else {
            self.notices.resume = Some(text.into());
        }
    }

    /// The connection a resume was asked on is gone, so its pane, if any, has to be looked for.
    fn find_unheard_resume(&mut self) {
        if self.daemon.accepts_pane_ops() {
            self.daemon.list_panes();
            self.say_about_resume("Reconnected while resuming: a tab appears if it opened");
        } else {
            self.resume_unheard = true;
        }
    }

    /// The pane a resume from the peer list opened, or why there is none.
    fn read_resume_outcome(
        &mut self,
        outcome: Result<MthopResumeOutcome, String>,
        pane: &ResumedPane,
    ) -> Result<PaneId, SharedString> {
        match outcome {
            Ok(MthopResumeOutcome::Started(pane_id))
            | Ok(MthopResumeOutcome::Refused(MthopResumeRefusal::AlreadyResuming(Some(pane_id)))) => {
                Ok(pane_id)
            }
            Ok(MthopResumeOutcome::Refused(why)) => Err(resume_refusal_text(why).into()),
            Ok(MthopResumeOutcome::Failed(reason)) => Err(self.sanitize(&reason).into()),
            Err(reason) => {
                // The request may have gone through all the same.
                self.daemon.list_panes();
                // On a lost connection that list is dropped: list again after the next one.
                self.resume_unheard |= matches!(pane, ResumedPane::Lost);
                Err(self.sanitize(&reason).into())
            }
        }
    }

    /// Gives a resumed pane its tab, once, in the workspace it was asked from, and goes to it
    /// only if the person is still there.
    fn show_resumed(
        &mut self,
        asked: PersonAt,
        pane_id: PaneId,
        pane: ResumedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Judged before the tab is added, which may make it the active one.
        let follow = resume_takes_focus(asked, self.person_at(), self.has_modal_or_inline_focus());
        if !self.workspace.contains_pane(pane_id) {
            let summary = match pane {
                ResumedPane::Listed(summary) => summary,
                ResumedPane::Gone => {
                    self.say_about_resume("That pane has closed");
                    return;
                }
                ResumedPane::Unlisted | ResumedPane::Lost => {
                    self.daemon.list_panes();
                    self.say_about_resume("Could not look up the resumed terminal");
                    return;
                }
            };
            let keep = Selection::held(&self.workspace);
            if let Some(project_id) = asked.project {
                let cwd = summary
                    .cwd
                    .as_deref()
                    .and_then(sanitize_local_cwd)
                    .unwrap_or_else(|| self.default_cwd.clone());
                let title = self.initial_title_for_summary(Some(&summary), &cwd);
                let tab_id = self.alloc_tab_id();
                add_tab_behind(&mut self.workspace, project_id, tab_id, title, pane_id);
            }
            self.sync_panes(vec![summary], keep, false, window, cx);
            self.daemon.list_pane_pids();
            self.schedule_ui_state_save();
        }
        if follow {
            self.jump_to_pane(pane_id, JumpTrigger::Pointer, window, cx);
        } else {
            self.resumed_behind = Some(pane_id);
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
                    let held = matches!(view.control_plane.surface_mode, SurfaceMode::AgentView)
                        && view.peer_list_area.holds_pointer(window);
                    (!held).then(|| {
                        view.peer_forget.fading = true;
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
                view.peer_forget.report = None;
                view.peer_forget.fading = false;
                cx.notify();
            });
        })
    }

    fn expire_peer_notice(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = self.peer_notice.as_mut() else {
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
                view.peer_notice = None;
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
        let peers = self.agent_peer_items();
        let filter = effective_peer_filter(peers.len(), &self.agent_peer_filter.query);
        let offline_shown = offline_group_shown(self.agent_offline_peers_expanded, filter);
        let keys = clickable_peer_keys(&group_peers(&peers, filter), offline_shown);
        match key {
            "escape" => {
                let on_screen = self
                    .agent_peer_cursor
                    .is_some_and(|cursor| keys.contains(&cursor));
                if on_screen {
                    self.agent_peer_cursor = None;
                }
                on_screen
            }
            "up" | "down" => {
                self.agent_peer_cursor =
                    step_peer_cursor(&keys, self.agent_peer_cursor, key == "down");
                self.agent_peer_cursor_view.reveal();
                self.peer_cursor_aim = peers
                    .iter()
                    .find(|peer| Some(peer.key) == self.agent_peer_cursor)
                    .and_then(|peer| peer_action(peer, self.peer_resume.is_some()));
                self.agent_peer_cursor.is_some()
            }
            "enter" => {
                let selected = peers.iter().find(|peer| {
                    Some(peer.key) == self.agent_peer_cursor && keys.contains(&peer.key)
                });
                let Some(selected) = selected else {
                    return false;
                };
                // A row scrolled out of view is shown first; the next press goes to it.
                let reveal = self.agent_peer_cursor_view.is_out_of_view();
                if !held {
                    let shown = peer_action(selected, self.peer_resume.is_some());
                    // A row that changed under the cursor only shows what it does now.
                    let aimed = std::mem::replace(&mut self.peer_cursor_aim, shown);
                    if reveal {
                        self.agent_peer_cursor_view.reveal();
                    } else if let Some(action) = shown.filter(|_| aimed == shown) {
                        self.run_peer_action(action, JumpTrigger::Enter, window, cx);
                    }
                }
                true
            }
            "right" => {
                let selected = peers.iter().find(|peer| {
                    Some(peer.key) == self.agent_peer_cursor && keys.contains(&peer.key)
                });
                let Some(selected) = selected.filter(|peer| offers_account_resume(peer)) else {
                    return false;
                };
                if self.daemon.takes_quota() && self.peer_resume.is_none() {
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
        let (open, focus) = if let Some(dialog) = self.update.dialog.as_ref() {
            (Confirmation::AppRestart, button(dialog.restart_focused))
        } else if let Some(dialog) = self.workspace_close.as_ref() {
            let focus = button(dialog.confirm_focused);
            (Confirmation::CloseWorkspace, focus)
        } else if let Some(dialog) = self.daemon_restart_dialog.as_ref() {
            (Confirmation::DaemonRestart, button(dialog.restart_focused))
        } else if let Some(dialog) = self.peer_forget.dialog.as_ref() {
            age = dialog.age;
            can_confirm = dialog.plan().is_some();
            (Confirmation::ForgetPeers, dialog.focus)
        } else if let Some(dialog) = self.pastes.dialog.as_ref() {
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
                scroll_by_key(&self.confirmation_scroll, key);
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
        if let Some(dialog) = self.update.dialog.as_mut() {
            dialog.restart_focused = confirm;
        } else if let Some(dialog) = self.workspace_close.as_mut() {
            dialog.confirm_focused = confirm;
        } else if let Some(dialog) = self.daemon_restart_dialog.as_mut() {
            dialog.restart_focused = confirm;
        } else if let Some(dialog) = self.peer_forget.dialog.as_mut() {
            dialog.focus = focus;
        } else if let Some(dialog) = self.pastes.dialog.as_mut() {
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
        if self.peer_forget.running.is_some() || !self.control_plane.mthop_can_forget {
            return;
        }
        let peers = self.agent_peer_items();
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
        self.confirmation_scroll = ScrollHandle::new();
        self.peer_forget.dialog = Some(dialog);
        self.sync_focus(window, cx);
    }

    fn cancel_forget_peers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.peer_forget.dialog = None;
        self.sync_focus(window, cx);
    }

    /// Runs only from the confirmation dialog.
    fn confirm_forget_peers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self
            .peer_forget
            .dialog
            .as_ref()
            .and_then(ForgetDialog::plan)
        else {
            return;
        };
        self.peer_forget.dialog = None;
        self.sync_focus(window, cx);
        if self.peer_forget.running.is_some() {
            return;
        }
        self.peer_forget.leaving = None;
        self.peer_forget.fading = false;
        if self.daemon.forget_mthop_sessions(plan.requests()) {
            self.peer_forget.report = None;
            self.peer_forget.running = Some(plan);
        } else {
            self.peer_forget.report = Some(ForgetReport::nothing_forgotten(
                "Nothing was forgotten: the daemon is not connected.",
            ));
        }
    }

    fn open_daemon_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.daemon_build.offers_restart() {
            return;
        }
        self.close_transient_overlays(cx);
        self.confirmation_scroll = ScrollHandle::new();
        self.daemon_restart_dialog = Some(DaemonRestartDialog::open(Instant::now()));
        self.sync_focus(window, cx);
    }

    fn cancel_daemon_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.daemon_restart_dialog = None;
        self.sync_focus(window, cx);
    }

    /// Runs only from the confirmation dialog. The layout stays until another daemon answers.
    fn confirm_daemon_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.daemon_restart_dialog.take().is_none() {
            return;
        }
        if self.daemon_embedded || !matches!(self.daemon_state, DaemonConnectionState::Connected) {
            self.sync_focus(window, cx);
            return;
        }
        self.daemon_state = DaemonConnectionState::Reconnecting;
        self.set_daemon_build(DaemonBuild::Current, window, cx);
        self.notices.retry_restart();
        self.cancel_asks_hub_deny_reason_editing();
        self.asks_hub_action_guard_until = None;
        self.truncated_ask_ids.clear();
        self.agent_view_expanded_ask_id = None;
        // Blurred only: the draft outlives the restart.
        self.blur_agent_composer();
        self.expanded_timeline_events.clear();
        self.control_plane.on_disconnected();
        self.question_texts.clear();
        self.refresh_hook_inspector_rows();
        self.sync_all_pane_attention(cx);
        self.reset_connection_tracking(cx);
        self.daemon.restart_daemon();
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
        let mut mine = if self.workspace.projects().is_empty() {
            self.persisted_ui.clone()
        } else {
            self.close_transient_overlays(cx);
            self.live_drag = None;
            let mut mine = PersistedUiState::capture(&self.workspace, self.redactor.as_ref());
            mine.set_daemon_stamp(self.layout_daemon);
            self.write_sessions(&mut mine);
            mine
        };
        mine.keep_choices_of(&self.persisted_ui);
        // Before reading, so that no other window goes on from what is read here.
        let has_turn = self.resume.take_claim(self.ui_state_saver.as_ref());
        let saved = self.ui_state_saver.as_ref().map_or(
            Ok(LatestLayout {
                state: None,
                superseded: false,
            }),
            UiStateSaver::latest,
        );
        let file = saved.as_ref().ok().and_then(|latest| latest.state.as_ref());
        self.persisted_ui = layout_for_connection(mine, file, daemon, restarted);
        // Without a file this window's choices are the only ones.
        if let Some(saver) = self.ui_state_saver.as_ref() {
            let choices = saver.with_choices(&self.persisted_ui);
            self.panels.load(choices.panels);
            self.forget_age.load(choices.forget_age);
            self.reduced_motion.load(choices.reduced_motion, cx);
            self.ask_before_closing.load(choices.ask_before_closing);
            self.terminal_font.saved.load(&choices.terminal_font);
            self.new_terminals.saved.load(&choices.new_terminals);
            self.pastes.warning.load(choices.paste_warning);
            self.copy_on_select.load(choices.copy_on_select);
            self.clipboard_write.load(choices.clipboard_write);
            self.apply_copy_on_select(cx);
        }
        self.apply_terminal_font(cx);
        self.persisted_hydrated = false;
        for (_, removed) in std::mem::take(&mut self.panes) {
            removed
                .canvas
                .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
        }
        self.agent_bar = AgentBar::default();
        self.workspace = WorkspaceTree::new();
        // The terminals were listed before this window had the turn, so what the file says was
        // opened is looked at once more, with a new list.
        let recall = self
            .persisted_ui
            .workspaces
            .iter()
            .flat_map(|ws| &ws.recall);
        let settled = recall
            .into_iter()
            .all(|tab| tab.opened.is_empty() && tab.asked.is_empty());
        self.resume.reset(has_turn && settled);
        self.section_motion.clear();
        self.hovered_sidebar_project = None;
        self.hovered_sidebar_tab = None;
        saved
    }

    /// Selects the workspace this window had active, matched by folder and preferably name.
    fn reselect_workspace(&mut self, name: &str, root_path: &Path) -> bool {
        let projects = self.workspace.projects();
        let found = projects
            .iter()
            .find(|p| p.root_path == root_path && p.name == name)
            .or_else(|| projects.iter().find(|p| p.root_path == root_path))
            .map(|p| p.id);
        found.is_some_and(|id| self.workspace.select_project(id).is_ok())
    }

    /// Moves off a workspace with no terminal, now or on its way, when another one has some.
    fn select_workspace_with_tabs(&mut self) {
        if self
            .workspace
            .active_project()
            .is_some_and(|p| !p.tabs.is_empty() || self.resume.has_recall(p.id))
        {
            return;
        }
        let with_tabs = self
            .workspace
            .projects()
            .iter()
            .find(|p| !p.tabs.is_empty());
        if let Some(id) = with_tabs.map(|p| p.id) {
            let _ = self.workspace.select_project(id);
        }
    }

    fn reset_connection_tracking(&mut self, cx: &mut Context<Self>) {
        self.last_reported_sizes.clear();
        let canvases: Vec<Entity<TerminalCanvas>> = self
            .panes
            .values_mut()
            .map(|entry| {
                entry.last_applied_seq = None;
                entry.canvas.clone()
            })
            .collect();
        for canvas in canvases {
            canvas.update(cx, |canvas, cx| {
                canvas.reset_reported_size();
                cx.notify();
            });
        }
        if let Some(monitor) = self.monitor.as_ref() {
            monitor.clear_targets();
        }
        self.pane_pids = (None, Vec::new());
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
                if !matches!(self.daemon_state, DaemonConnectionState::Connected)
                    || self.has_modal_or_inline_focus()
                    || matches!(self.control_plane.surface_mode, SurfaceMode::AgentView)
                {
                    return;
                }
                self.resume.memory.note_input(pane_id);
                self.daemon.send_input_async(pane_id, bytes.clone());
            }
            TerminalCanvasEvent::Paste(bytes) => self.send_pasted(pane_id, bytes, cx),
            TerminalCanvasEvent::CopyAll => self.copy_all(pane_id, cx),
            TerminalCanvasEvent::ConfirmPaste(text) => {
                if self.takes_paste(cx) {
                    self.ask_paste(canvas, text, window, cx);
                }
            }
            TerminalCanvasEvent::Resize(size) => {
                let prev = self.last_reported_sizes.get(&pane_id).copied();
                if prev != Some(*size) {
                    let immediate = prev.is_none();
                    self.last_reported_sizes.insert(pane_id, *size);
                    self.daemon.resize_pane(pane_id, *size, immediate);
                }
            }
            TerminalCanvasEvent::Focused(focused_pane_id) => {
                let focused = *focused_pane_id;
                let prev_pane = self.workspace.active_pane();
                let changed = prev_pane != Some(focused);
                if changed {
                    let _ = self.workspace.select_pane(focused);
                    self.reconcile_agent_composer_target();
                    self.sync_find_after_pane_switch(prev_pane, cx);
                    cx.notify();
                }
                if self.inline_rename.is_some() {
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
                if self.palette.open
                    || self.monitor_modal_open
                    || self.control_plane.asks_hub.open
                    || self.control_plane.settings_open
                    || self.control_plane.inspector_open
                    || self.context_menu.is_some()
                    || self.daemon_restart_dialog.is_some()
                    || self.peer_forget.dialog.is_some()
                    || self.update.dialog_open()
                    || self.workspace_close.is_some()
                    || self.pastes.dialog.is_some()
                    || self.quota.sheet_open()
                    || matches!(self.control_plane.surface_mode, SurfaceMode::AgentView)
                {
                    return;
                }
                self.handle_canvas_scroll(pane_id, *lines, cx);
            }
            TerminalCanvasEvent::Scroll(to) => self.daemon.scroll_pane(pane_id, *to),
            TerminalCanvasEvent::ContextMenu(position) => {
                if !self.has_overlay()
                    && !matches!(self.control_plane.surface_mode, SurfaceMode::AgentView)
                {
                    self.open_terminal_menu(pane_id, *position, window, cx);
                }
            }
            TerminalCanvasEvent::Mouse(input) => {
                let covered = self.has_overlay()
                    || matches!(self.control_plane.surface_mode, SurfaceMode::AgentView);
                if !covered || matches!(input, MouseInput::Release { .. }) {
                    if matches!(input, MouseInput::Press { .. } | MouseInput::Wheel { .. }) {
                        self.resume.memory.note_input(pane_id);
                    }
                    self.daemon.mouse_input(pane_id, *input);
                }
            }
        }
    }

    fn handle_canvas_scroll(&mut self, pane_id: PaneId, lines: i32, cx: &mut Context<Self>) {
        if lines == 0 {
            return;
        }
        let Some(entry) = self.panes.get(&pane_id) else {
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
        if self.daemon.takes_mouse() {
            // The daemon makes the arrow keys, from the modes the program has when they get there.
            // One that tracks the mouse keeps them: with Shift held there is no history to move.
            if !viewport.key_mode_state().mouse_tracking {
                let input = MouseInput::Wheel {
                    rows: lines,
                    at: MousePosition::default(),
                    mods: KeyModifiers::default(),
                };
                self.resume.memory.note_input(pane_id);
                self.daemon.mouse_input(pane_id, input);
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
        self.resume.memory.note_input(pane_id);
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
                pane_tags,
                embedded,
                daemon_build,
                daemon,
                restarted,
                connection_generation,
            } => {
                if !self.daemon.accept_connection(connection_generation) {
                    return;
                }
                tracing::info!(
                    existing_panes = existing_panes.len(),
                    embedded,
                    connection_generation,
                    "connected to termothd"
                );
                self.daemon_state = DaemonConnectionState::Connected;
                self.daemon_embedded = embedded;
                self.daemon_error = None;
                self.set_daemon_build(daemon_build, window, cx);
                self.notices.connected();
                self.cancel_asks_hub_deny_reason_editing();
                self.asks_hub_action_guard_until = None;
                self.truncated_ask_ids.clear();
                self.agent_view_expanded_ask_id = None;
                self.expanded_timeline_events.clear();
                self.control_plane.on_connected(connection_generation);
                self.mthop_notice.questions.reconnected();
                // A wait that went on while disconnected has no known start.
                self.waiting_seen_ms.clear();
                self.agent_bar.panes.forget_reports();
                self.refresh_hook_inspector_rows();
                self.sync_all_pane_attention(cx);
                self.reset_connection_tracking(cx);
                self.reset_quota();
                let changed = !same_daemon(self.layout_daemon, daemon, restarted);
                let none_live = existing_panes.is_empty();
                // A tree with live terminals on the same daemon is kept as it is, and unsaved:
                // another window may have written a newer layout since.
                let rebuild = changed || none_live || !self.persisted_hydrated;
                let previous = self
                    .workspace
                    .active_project()
                    .map(|p| (p.name.clone(), p.root_path.clone()));
                let was_bare =
                    Selection::held(&self.workspace).is_some_and(|selected| selected.bare);
                let reloaded = rebuild.then(|| self.reload_layout(daemon, restarted, window, cx));
                // A failed read or a dropped layout is no reason to write: another window's file
                // may be, or is, newer.
                let unread = matches!(reloaded, Some(Err(_)));
                let (saved, hold_save) = match reloaded {
                    Some(Ok(latest)) => (latest.state, latest.superseded),
                    Some(Err(err)) => {
                        tracing::warn!(
                            kind = err.kind(),
                            "could not read workspace-ui.json; keeping the layout in memory"
                        );
                        (None, true)
                    }
                    None => (None, false),
                };
                if rebuild {
                    self.hold_autosave.set(hold_save);
                }
                self.layout_daemon = daemon;
                // Set aside while the terminals are listed: a reconcile here would judge the
                // draft against a half-built tree.
                let pinned = self.agent_composer_target.take();
                let live: HashSet<PaneId> = existing_panes.iter().map(|p| p.pane_id).collect();
                self.resume.set_tags(pane_tags);
                self.resume.retry_failed();
                if !rebuild {
                    self.follow_file(|pane| live.contains(&pane));
                }
                self.sync_existing_panes(existing_panes, window, cx);
                if !unread && self.resume.opens_tabs() {
                    // Read in this window's turn, the file is the newest there is, and it must
                    // say what is opened from now on.
                    self.hold_autosave.set(false);
                }
                self.drop_dead_pane_status(&live, cx);
                if rebuild {
                    let reselected =
                        previous.is_some_and(|(name, root)| self.reselect_workspace(&name, &root));
                    if !reselected && !changed {
                        self.select_workspace_with_tabs();
                    }
                    if was_bare && reselected {
                        self.keyless_pane = self.workspace.active_pane();
                    }
                    self.sync_focus(window, cx);
                }
                let prev_pane = self.workspace.active_pane();
                self.carry_agent_composer_draft(pinned, !changed, &live);
                if self.workspace.active_pane() != prev_pane {
                    self.sync_find_after_pane_switch(prev_pane, cx);
                    self.sync_focus(window, cx);
                }
                // No workspace at all: `sync_existing_panes` asked for the first terminal.
                let mut auto_spawn = none_live && self.workspace.projects().is_empty();
                // Saved tabs come back, and then no other terminal is needed.
                self.resume_recall(cx);
                if (changed || none_live)
                    && let Some(project) = self.workspace.active_project()
                    && project.tabs.is_empty()
                    && !self.resume.has_recall(project.id)
                {
                    let project_id = project.id;
                    self.action_new_tab_in_project(project_id, cx);
                    auto_spawn = true;
                }
                self.hold_spawn_save = hold_save && auto_spawn;
                let unsaved = self
                    .ui_state_saver
                    .as_ref()
                    .is_some_and(UiStateSaver::has_unsaved);
                if rebuild
                    && !hold_save
                    && !self.workspace.projects().is_empty()
                    && (unsaved || self.layout_snapshot() != saved)
                {
                    self.schedule_ui_state_save();
                }
                self.save_if_due();
                self.daemon.list_pane_pids();
                self.sync_control_plane_active();
                // The list above may be older than the pane a lost resume opened.
                if std::mem::take(&mut self.resume_unheard) {
                    self.find_unheard_resume();
                }
            }
            DaemonUiEvent::ConnectionFailed {
                connection_generation,
                message,
                retry,
            } => {
                // Also while waiting, when no connection is active to compare against.
                if !self.daemon.is_current_generation(connection_generation) {
                    return;
                }
                self.daemon_state = DaemonConnectionState::Disconnected;
                self.daemon_embedded = false;
                self.set_daemon_build(DaemonBuild::Current, window, cx);
                self.cancel_asks_hub_deny_reason_editing();
                self.asks_hub_action_guard_until = None;
                self.truncated_ask_ids.clear();
                self.agent_view_expanded_ask_id = None;
                self.blur_agent_composer();
                self.expanded_timeline_events.clear();
                self.daemon_error = Some(self.sanitize(&message));
                if self.control_plane.accepts_generation(connection_generation) {
                    self.control_plane.on_disconnected();
                    self.question_texts.clear();
                    self.refresh_hook_inspector_rows();
                }
                self.sync_all_pane_attention(cx);
                self.reset_connection_tracking(cx);
                self.find_disconnected(cx);
                if retry {
                    self.daemon.wait_for_daemon(connection_generation);
                }
            }
            DaemonUiEvent::Disconnected {
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                self.daemon_state = DaemonConnectionState::Disconnected;
                self.daemon_embedded = false;
                self.set_daemon_build(DaemonBuild::Current, window, cx);
                self.cancel_asks_hub_deny_reason_editing();
                self.asks_hub_action_guard_until = None;
                self.truncated_ask_ids.clear();
                self.agent_view_expanded_ask_id = None;
                self.blur_agent_composer();
                self.expanded_timeline_events.clear();
                self.control_plane.on_disconnected();
                self.resume.connection_lost();
                self.question_texts.clear();
                self.refresh_hook_inspector_rows();
                self.sync_all_pane_attention(cx);
                self.reset_connection_tracking(cx);
                self.reset_quota();
                self.find_disconnected(cx);
                self.daemon.wait_for_daemon(connection_generation);
            }
            DaemonUiEvent::Find {
                ticket,
                reply,
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    self.find_answered(ticket, reply, cx);
                }
            }
            DaemonUiEvent::AgentReports {
                reports,
                waits,
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    self.apply_agent_reports(&reports, &waits, cx);
                }
            }
            DaemonUiEvent::PaneList {
                panes,
                pane_tags,
                asked_at,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                if self.resume.defer_pane_list(asked_at) {
                    return;
                }
                let live: HashSet<PaneId> = panes
                    .iter()
                    .filter(|pane| !matches!(pane.status, PaneStatus::Exited { .. }))
                    .map(|pane| pane.pane_id)
                    .collect();
                self.resume.set_tags(pane_tags);
                self.follow_file(|pane| live.contains(&pane));
                // Asked for to find panes that have no tab; the others stay as they are.
                let missing: Vec<PaneSummary> = panes
                    .into_iter()
                    .filter(|pane| !self.workspace.contains_pane(pane.pane_id))
                    .collect();
                // An empty list would ask for a first terminal.
                if missing.is_empty() {
                    self.adopt_recorded(&HashMap::new());
                } else {
                    self.sync_existing_panes(missing, window, cx);
                    self.daemon.list_pane_pids();
                    self.autosave_layout();
                }
                self.save_if_due();
                self.spawn_next_recall(cx);
            }
            DaemonUiEvent::PanePids {
                daemon_pid,
                panes,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                if let Some(monitor) = self.monitor.as_ref() {
                    monitor.update_pane_pids(daemon_pid, &panes);
                }
                self.pane_pids = (Some(daemon_pid), panes);
            }
            DaemonUiEvent::PaneSpawned {
                pane_id,
                purpose,
                initial_size,
                initial_cwd,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                self.on_pane_spawned(pane_id, purpose, initial_size, initial_cwd, window, cx);
            }
            DaemonUiEvent::RecallFailed {
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    self.recall_failed(cx);
                }
            }
            DaemonUiEvent::PaneGone {
                pane_id,
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    self.replace_gone(pane_id, cx);
                }
            }
            DaemonUiEvent::PaneAttached {
                attached,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                let pane_id = attached.pane_id;
                if !self.workspace.contains_pane(pane_id) {
                    tracing::debug!(
                        %pane_id,
                        "ignoring PaneAttached for pane no longer present in workspace"
                    );
                    self.daemon.detach_pane(pane_id);
                    return;
                }
                self.resume.pane_shown(pane_id);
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
                            self.find_pane_attached(pane_id, cx);
                            if self.workspace.active_pane() == Some(pane_id)
                                && !self.has_modal_or_inline_focus()
                                && matches!(self.control_plane.surface_mode, SurfaceMode::Terminal)
                            {
                                self.focus_active_canvas(window, cx);
                            }
                            return;
                        }
                        if !stale_seq {
                            entry.status = status;
                            entry.title = attached.summary.title.clone();
                            if attached.summary.cwd.is_some() {
                                entry.cwd = attached.summary.cwd.clone();
                            }
                            entry.last_applied_seq = Some(seq);
                        }
                        (Some(canvas), needs_resync, stale_seq)
                    } else {
                        (None, false, false)
                    };
                let effective_status = self.effective_pane_status(pane_id);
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
                            canvas.set_pane_status(effective_status, cx);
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
                if !is_stale_seq
                    && let Some(&live_size) = self.last_reported_sizes.get(&pane_id)
                    && (live_size != attached.summary.size
                        || live_size.cols != attached.frame.cols
                        || live_size.rows != attached.frame.rows)
                {
                    self.daemon.resize_pane(pane_id, live_size, true);
                }
                if self.workspace.active_pane() == Some(pane_id)
                    && !self.has_modal_or_inline_focus()
                    && matches!(self.control_plane.surface_mode, SurfaceMode::Terminal)
                {
                    self.focus_active_canvas(window, cx);
                }
                self.find_pane_attached(pane_id, cx);
            }
            DaemonUiEvent::RenderDelta {
                pane_id,
                seq,
                delta,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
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
                self.sync_find_summary_from_active_canvas(pane_id, cx);
            }
            DaemonUiEvent::KeyModeChanged {
                pane_id,
                key_mode,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                if let Some(canvas) = self.panes.get(&pane_id).map(|e| e.canvas.clone()) {
                    canvas.update(cx, |canvas, cx| {
                        if let Err(err) = canvas.sync_key_modes(key_mode, cx) {
                            tracing::debug!(%pane_id, error = %err, "failed to sync key mode state");
                        }
                    });
                }
            }
            DaemonUiEvent::PaneStatusUpdate {
                update,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                self.apply_pane_status_update(update, cx);
            }
            DaemonUiEvent::PaneClosed {
                pane_id,
                connection_generation,
                ..
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                let prev_pane = self.workspace.active_pane();
                self.cancel_or_commit_rename_before_close(None, None, Some(pane_id), window, cx);
                if let Some(removed) = self.panes.remove(&pane_id) {
                    removed
                        .canvas
                        .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
                }
                self.last_reported_sizes.remove(&pane_id);
                let close_outcome = self.workspace.close_pane(pane_id);
                self.cleanup_closed_pane_control_plane(pane_id);
                if let Ok(ClosePaneOutcome::Promoted {
                    new_active_pane, ..
                }) = close_outcome
                {
                    self.refresh_tab_metadata_for_pane(new_active_pane);
                }
                self.prune_stale_overlays();
                self.evict_hidden_tab_images(Some(window), cx);
                self.resync_visible_kitty_images(cx);
                self.sync_find_after_pane_switch(prev_pane, cx);
                self.sync_focus(window, cx);
                self.daemon.list_pane_pids();
                self.autosave_layout();
            }
            DaemonUiEvent::ApprovalRequest {
                request,
                event_seq,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                let before_blocking = self
                    .is_approval_surface_visible()
                    .then(|| self.blocking_ask_order());
                let raw_detail_len = match (
                    request.redacted_command.is_empty(),
                    request.reason.is_empty(),
                ) {
                    (false, false) => request
                        .redacted_command
                        .len()
                        .saturating_add(request.reason.len())
                        .saturating_add(" — ".len()),
                    (false, true) => request.redacted_command.len(),
                    (true, false) => request.reason.len(),
                    (true, true) => 0,
                };
                let target_pane = (request.pane_id.0 != 0).then_some(request.pane_id);
                let sanitized = ApprovalRequest {
                    approval_id: request.approval_id,
                    pane_id: request.pane_id,
                    summary: self.sanitize_control_plane_multiline(&request.summary),
                    redacted_command: self
                        .sanitize_control_plane_multiline(&request.redacted_command),
                    payload_sha256: request.payload_sha256,
                    risk_level: request.risk_level,
                    reason: self
                        .sanitize_control_plane_text(&request.reason, MAX_PROTOCOL_TEXT_BYTES),
                };
                let was_waiting =
                    target_pane.is_some_and(|pane_id| self.pane_waiting(pane_id).is_some());
                if self
                    .control_plane
                    .on_approval_request(&sanitized, event_seq)
                {
                    if raw_detail_len >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD
                        || sanitized.redacted_command.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD
                        || sanitized.reason.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD
                    {
                        self.truncated_ask_ids
                            .insert(format!("approval-{}", request.approval_id.0));
                    }
                    self.prune_truncated_ask_ids();
                    self.prune_agent_view_expanded_ask();
                    self.arm_asks_hub_action_guard_if_shifted(before_blocking.as_deref());
                    let _ = self.sync_asks_hub_deny_reason_editing();
                    if let Some(pane_id) = target_pane {
                        if !was_waiting {
                            self.note_waiting_started(pane_id);
                        }
                        self.sync_pane_attention(pane_id, cx);
                    }
                }
            }
            // The control plane refresh this notice triggers happens in the runtime.
            DaemonUiEvent::ClipboardWrite {
                pane_id,
                text,
                connection_generation,
            } => {
                if self.daemon.accept_connection(connection_generation) {
                    self.apply_clipboard_write(pane_id, text, window, cx);
                }
            }
            DaemonUiEvent::DropLeftOut { left_out, total } => {
                self.notices.daemon_failed(DaemonNotice {
                    text: format!(
                        "Drop left out {left_out} of {total} files: their names cannot be typed safely here."
                    ),
                    important: false,
                });
                cx.notify();
            }
            DaemonUiEvent::PaneText {
                outcome,
                connection_generation,
                ..
            } => {
                if self.daemon.accept_connection(connection_generation) {
                    self.apply_pane_text(outcome, cx);
                }
            }
            DaemonUiEvent::HookEventNotice { .. } => {}
            DaemonUiEvent::ApprovalResolved {
                approval_id,
                applied,
                reason,
                event_seq,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                let before_blocking = self
                    .is_approval_surface_visible()
                    .then(|| self.blocking_ask_order());
                let safe_reason = reason.as_deref().map(|r| self.sanitize(r));
                let affected_pane = self.control_plane.pane_for_approval(approval_id);
                self.control_plane.on_approval_resolved(
                    approval_id,
                    applied,
                    safe_reason,
                    Some(event_seq),
                );
                self.prune_truncated_ask_ids();
                self.prune_agent_view_expanded_ask();
                self.arm_asks_hub_action_guard_if_shifted(before_blocking.as_deref());
                let _ = self.sync_asks_hub_deny_reason_editing();
                if let Some(pane_id) = affected_pane {
                    self.sync_pane_attention(pane_id, cx);
                } else {
                    self.sync_all_pane_attention(cx);
                }
            }
            DaemonUiEvent::PendingAsksSnapshot {
                mut asks,
                snapshot_seq,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                let before_blocking = self
                    .is_approval_surface_visible()
                    .then(|| self.blocking_ask_order());
                let mut snapshot_truncated_ids: HashSet<String> = HashSet::new();
                for ask in &mut asks {
                    let raw_truncated = ask.detail.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD;
                    ask.title = self.sanitize_control_plane_multiline(&ask.title);
                    ask.detail = self.sanitize_control_plane_multiline(&ask.detail);
                    if raw_truncated || ask.detail.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD {
                        snapshot_truncated_ids.insert(
                            bounded_utf8_prefix(&ask.ask_id, MAX_PROTOCOL_TAG_BYTES).to_owned(),
                        );
                    }
                }
                let prev_gen = self.control_plane.snapshot_generation;
                self.control_plane.apply_pending_asks(asks, snapshot_seq);
                if self.control_plane.snapshot_generation != prev_gen {
                    self.truncated_ask_ids.extend(snapshot_truncated_ids);
                    self.prune_truncated_ask_ids();
                    self.prune_agent_view_expanded_ask();
                    self.arm_asks_hub_action_guard_if_shifted(before_blocking.as_deref());
                    let _ = self.sync_asks_hub_deny_reason_editing();
                    self.sync_all_pane_attention(cx);
                    self.refresh_question_texts();
                    self.observe_mthop_questions(window, cx);
                }
            }
            DaemonUiEvent::MthopPeersSnapshot {
                mut peers,
                places,
                accounts,
                can_forget,
                bus,
                read_ms,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                for peer in &mut peers {
                    peer.name =
                        self.sanitize_control_plane_text(&peer.name, MAX_PROTOCOL_TAG_BYTES);
                    peer.agent = peer
                        .agent
                        .as_deref()
                        .map(|a| self.sanitize_control_plane_text(a, MAX_PROTOCOL_TAG_BYTES));
                }
                self.control_plane.mthop_bus = bus;
                self.control_plane.apply_mthop_peers(peers);
                // The peers settle who a question's title names.
                self.refresh_question_texts();
                self.control_plane.mthop_places = places;
                self.mthop_notice.questions.peers_read(read_ms);
                self.control_plane.mthop_accounts = accounts;
                self.control_plane.mthop_can_forget = can_forget;
                // The card follows the sessions as soon as they are known.
                self.observe_mthop_questions(window, cx);
                self.expire_peer_notice(cx);
                self.observe_sessions();
                cx.notify();
            }
            DaemonUiEvent::MthopResumeSlow {
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    if self.quota.say_slow(STILL_RESUMING) {
                        // Said where the account was chosen.
                    } else if matches!(self.control_plane.surface_mode, SurfaceMode::AgentView) {
                        self.say_about_resume(STILL_RESUMING);
                    } else {
                        self.notices.resume_slow = true;
                    }
                }
            }
            DaemonUiEvent::MthopResumeFinished {
                outcome,
                pane,
                connection_generation,
            } => {
                let Some(pending) = self.peer_resume.take() else {
                    return;
                };
                self.notices.resume_slow = false;
                self.peer_notice
                    .take_if(|notice| notice.text.as_ref() == STILL_RESUMING);
                if self.daemon.is_accepted_generation(connection_generation) {
                    match pending.slot {
                        Some(slot) => {
                            self.finish_slot_resume(pending, slot, outcome, pane, window, cx);
                        }
                        None => {
                            self.finish_row_resume(pending, outcome, pane, window, cx);
                            self.resume_next(cx);
                        }
                    }
                } else {
                    self.find_unheard_resume();
                }
            }
            DaemonUiEvent::MthopQuotaRead {
                quota,
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    self.take_quota(quota);
                }
            }
            DaemonUiEvent::MthopForgetFinished { reply } => {
                if let Some(plan) = self.peer_forget.running.take() {
                    let report = plan.report(&reply, |raw| self.sanitize(raw));
                    self.peer_forget.leaving = report
                        .leaves_by_itself()
                        .then(|| self.dismiss_peer_report_later(window, cx));
                    self.peer_forget.report = Some(report);
                    // Forgetting also deletes messages, which may have been open questions.
                    self.daemon.list_mthop_peers_and_asks();
                }
            }
            DaemonUiEvent::TimelineSnapshot {
                pane_id,
                mut events,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                for ev in &mut events {
                    ev.kind = self.sanitize_control_plane_text(&ev.kind, MAX_PROTOCOL_TAG_BYTES);
                    ev.summary = self.sanitize_control_plane_multiline(&ev.summary);
                }
                self.control_plane.apply_timeline(pane_id, events);
                self.prune_expanded_timeline_events();
            }
            DaemonUiEvent::HookHistorySnapshot {
                update,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                // New events alone cannot refill a history that was cleared.
                if matches!(update, HookHistoryUpdate::New { .. })
                    && !self.control_plane.hook_events_loaded
                {
                    let limit = if self.control_plane.inspector_open {
                        u32::try_from(MAX_HOOK_EVENTS).unwrap_or(u32::MAX)
                    } else {
                        DEFAULT_HOOK_EVENTS_LIMIT
                    };
                    self.daemon.reload_hook_events(Some(limit));
                    return;
                }
                if self.control_plane.apply_hook_history(update) {
                    self.refresh_hook_inspector_rows();
                }
            }
            DaemonUiEvent::HookEventsFailed {
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                self.control_plane.hook_events_failed = true;
            }
            DaemonUiEvent::ApprovalResolutionOutcome {
                approval_id,
                kind,
                reason,
                event_seq,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                let before_blocking = self
                    .is_approval_surface_visible()
                    .then(|| self.blocking_ask_order());
                let safe_reason = reason.as_deref().map(|r| self.sanitize(r));
                let affected_pane = self.control_plane.pane_for_approval(approval_id);
                self.control_plane.on_approval_resolution_outcome(
                    approval_id,
                    kind,
                    safe_reason,
                    event_seq,
                );
                self.prune_truncated_ask_ids();
                self.prune_agent_view_expanded_ask();
                self.arm_asks_hub_action_guard_if_shifted(before_blocking.as_deref());
                let _ = self.sync_asks_hub_deny_reason_editing();
                if let Some(pane_id) = affected_pane {
                    self.sync_pane_attention(pane_id, cx);
                } else {
                    self.sync_all_pane_attention(cx);
                }
            }
            DaemonUiEvent::ExactCommand { target, reply } => {
                self.exact_view.apply(target, reply);
                cx.notify();
            }
            DaemonUiEvent::Error {
                context,
                message,
                reason,
            } => {
                let safe_message = self.sanitize(&message);
                tracing::warn!(context, error = %safe_message, "daemon RPC reported error");
                // No first terminal is coming, so the next tab opened by hand is saved.
                if context == "spawn_pane" {
                    self.hold_spawn_save = false;
                }
                let notice = DaemonNotice {
                    text: daemon_error_notice(context, reason),
                    important: context == "restart_daemon",
                };
                self.notices.daemon_failed(notice);
                cx.notify();
            }
        }
        self.open_clicked_notification(window, cx);
        self.sync_notifications(cx);
    }

    fn sync_existing_panes(
        &mut self,
        existing: Vec<PaneSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `None` on an empty tree, where the saved layout picks the selection.
        let keep = Selection::held(&self.workspace);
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
            let effective_status = self.effective_pane_status(pane_id);
            if let Some(canvas) = target_canvas {
                canvas.update(cx, |canvas, cx| {
                    canvas.set_pane_status(effective_status, cx);
                });
            }
            if let Some(cwd) = summary.cwd.as_deref() {
                self.watch_path(Path::new(cwd));
            }
            ordered_ids.push(pane_id);
            summary_by_id.insert(pane_id, summary);
        }

        // First hydration on connect restores persisted workspace order, colors, collapse flags,
        // pinned tabs, and custom tab/pane names for live panes.
        let mut hydrated_panes: HashSet<PaneId> = HashSet::new();
        if !self.persisted_hydrated && self.workspace.projects().is_empty() {
            let saved_workspaces = self.persisted_ui.workspaces.clone();
            let mut saved_active = None;
            for ws in saved_workspaces {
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
                let project_id = self.alloc_project_id();
                let root_path = sanitize_local_cwd(&ws.root_path)
                    .or_else(|| {
                        matched_tabs
                            .first()
                            .and_then(|(_, ids)| ids.first())
                            .and_then(|id| summary_by_id.get(id))
                            .and_then(|s| s.cwd.as_deref())
                            .and_then(sanitize_local_cwd)
                    })
                    .unwrap_or_else(|| self.default_cwd.clone());
                self.watch_path(&root_path);
                let ws_name = if !ws.name.trim().is_empty() && ws.name.trim() != "/" {
                    ws.name.clone()
                } else {
                    default_workspace_name(&root_path, self.home_dir.as_deref())
                };

                if self
                    .workspace
                    .add_empty_project(project_id, ws_name, root_path.clone())
                    .is_err()
                {
                    continue;
                }
                let _ = self.workspace.set_project_color(project_id, ws_color);
                let _ = self
                    .workspace
                    .set_project_collapsed(project_id, ws_collapsed);
                if ws.active {
                    saved_active = Some(project_id);
                }

                let mut pinned_tab_ids: Vec<TabId> = Vec::new();
                let mut selected_tab = None;
                for (persisted_tab, live_panes) in matched_tabs {
                    self.resume.adopt_tab(&persisted_tab, &live_panes);
                    let Some(&first_pane) = live_panes.first() else {
                        continue;
                    };
                    let tab_id = self.alloc_tab_id();
                    let initial_title =
                        self.initial_title_for_summary(summary_by_id.get(&first_pane), &root_path);
                    let live = live_panes.iter().map(|&pane| (pane.0, pane)).collect();
                    if let Some(root) = split_of(&persisted_tab, &live) {
                        let _ = add_split_tab(
                            &mut self.workspace,
                            project_id,
                            tab_id,
                            initial_title,
                            &root,
                        );
                    }

                    if let Some(custom) = persisted_tab.custom_title {
                        let _ = self.workspace.rename_tab(tab_id, Some(custom));
                    }
                    for (raw_pane_id, custom_pane_title) in persisted_tab.pane_titles {
                        let pid = PaneId(raw_pane_id);
                        if live_panes.contains(&pid) {
                            let _ = self.workspace.rename_pane(pid, Some(custom_pane_title));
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
                    let _ = self.workspace.toggle_pin_tab(pinned_id);
                }
                if let Some(tab_id) = selected_tab {
                    let _ = self.workspace.select_tab(project_id, tab_id);
                }
                self.queue_recall(project_id, ws.recall);
            }
            if let Some(project_id) = saved_active {
                let _ = self.workspace.select_project(project_id);
            }
            self.persisted_hydrated = true;
        }

        if for_waiting_tabs {
            let recorded = self.adopt_recorded(&summary_by_id);
            ordered_ids.retain(|pane_id| !recorded.contains(pane_id));
            let tree = &self.workspace;
            self.resume
                .hold_unrecorded(&mut ordered_ids, |pane| tree.contains_pane(pane));
        }

        if summary_by_id.is_empty() {
            if self.workspace.projects().is_empty() {
                let cwd = self.new_terminal_cwd(self.default_cwd.clone(), None, None);
                self.spawn_pane_request(cwd, None, SpawnPurpose::Initial, cx);
            }
            return;
        }

        let keep = keep.or_else(|| Selection::of(&self.workspace));
        let mut attached_any = false;
        for pane_id in ordered_ids {
            let Some(summary) = summary_by_id.get(&pane_id) else {
                continue;
            };
            let pane_cwd = summary
                .cwd
                .as_deref()
                .and_then(sanitize_local_cwd)
                .unwrap_or_else(|| self.default_cwd.clone());

            if !self.workspace.contains_pane(pane_id) {
                let tab_title = self.initial_title_for_summary(Some(summary), &pane_cwd);
                if let Some(existing_project_id) = self.find_project_by_path(&pane_cwd) {
                    let tab_id = self.alloc_tab_id();
                    let _ = self
                        .workspace
                        .add_tab(existing_project_id, tab_id, tab_title, pane_id);
                } else {
                    let project_id = self.alloc_project_id();
                    let tab_id = self.alloc_tab_id();
                    let saved_meta = self.persisted_ui.find_workspace_by_root(&pane_cwd).cloned();
                    let project_name = saved_meta
                        .as_ref()
                        .filter(|ws| !ws.name.trim().is_empty() && ws.name.trim() != "/")
                        .map(|ws| ws.name.clone())
                        .unwrap_or_else(|| {
                            default_workspace_name(&pane_cwd, self.home_dir.as_deref())
                        });
                    let _ = self.workspace.add_project(
                        project_id,
                        project_name,
                        pane_cwd,
                        tab_id,
                        tab_title,
                        pane_id,
                    );
                    if let Some(ws) = saved_meta {
                        let _ = self
                            .workspace
                            .set_project_color(project_id, ws.resolved_color());
                        let _ = self
                            .workspace
                            .set_project_collapsed(project_id, ws.collapsed);
                    }
                }
            }

            self.refresh_tab_metadata_for_pane(pane_id);
            self.daemon.attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
            attached_any = true;
        }
        if let Some(keep) = keep
            && let Some(pane_id) = keep.restore(&mut self.workspace)
        {
            self.keyless_pane = Some(pane_id);
        }
        if for_waiting_tabs {
            self.show_ready_recalls(true, window, cx);
        }

        if attached_any {
            self.reconcile_agent_composer_target();
            self.sync_focus(window, cx);
        }
    }

    fn initial_title_for_summary(
        &self,
        summary: Option<&PaneSummary>,
        fallback_cwd: &Path,
    ) -> String {
        let osc = summary
            .and_then(|s| s.title.as_deref())
            .map(|raw| self.sanitize(raw));
        let cwd = summary
            .and_then(|s| s.cwd.as_deref())
            .map(|raw| self.sanitize_path(raw));
        let fallback = self.sanitized_tab_fallback_title(fallback_cwd);
        smart_session_title(None, osc.as_deref(), cwd.as_deref(), &fallback)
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
                    self.terminal_font.apply_to(&mut canvas, cx);
                    canvas.set_copy_on_select(
                        self.copy_on_select
                            .choice
                            .unwrap_or(text_keys::COPY_ON_SELECT_DEFAULT),
                    );
                    canvas
                });
                let canvas_sub =
                    cx.subscribe_in(&canvas, window, move |view, canvas, event, window, cx| {
                        view.handle_canvas_event(pane_id, canvas, event, window, cx);
                    });
                Some(slot.insert(PaneEntry {
                    canvas,
                    told_cwd: false,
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
        initial_cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        if matches!(purpose, SpawnPurpose::Recall { .. }) {
            self.place_recalled(pane_id, initial_size, initial_cwd, window, cx);
            return;
        }
        if let SpawnPurpose::Reopen { dead, .. } = purpose {
            self.place_reopened(dead, pane_id, initial_size, initial_cwd, window, cx);
            return;
        }
        let prev_pane = self.workspace.active_pane();
        let cols = initial_size.cols.max(1);
        let rows = initial_size.rows.max(1);
        let valid_initial_cwd = initial_cwd
            .as_deref()
            .and_then(Path::to_str)
            .and_then(sanitize_local_cwd);
        if let Some(entry) = self.ensure_pane_entry(pane_id, cols, rows, window, cx)
            && entry.cwd.is_none()
            && let Some(cwd) = valid_initial_cwd.as_ref()
        {
            entry.cwd = Some(cwd.to_string_lossy().into_owned());
        }
        if let Some(cwd) = valid_initial_cwd.as_ref() {
            self.watch_path(cwd);
        }

        let effective_cwd = valid_initial_cwd.unwrap_or_else(|| self.default_cwd.clone());

        match purpose {
            SpawnPurpose::Initial => {
                let project_id = self.alloc_project_id();
                let tab_id = self.alloc_tab_id();
                let saved_meta = (!self.persisted_hydrated)
                    .then(|| {
                        self.persisted_ui
                            .find_workspace_by_root(&effective_cwd)
                            .cloned()
                    })
                    .flatten();
                let default_ws_name =
                    default_workspace_name(&effective_cwd, self.home_dir.as_deref());
                let default_tab_title = self.sanitized_tab_fallback_title(&effective_cwd);
                let project_name = saved_meta
                    .as_ref()
                    .filter(|ws| !ws.name.trim().is_empty() && ws.name.trim() != "/")
                    .map(|ws| ws.name.clone())
                    .unwrap_or(default_ws_name);
                let _ = self.workspace.add_project(
                    project_id,
                    project_name,
                    effective_cwd,
                    tab_id,
                    default_tab_title,
                    pane_id,
                );
                if let Some(ws) = saved_meta {
                    let _ = self
                        .workspace
                        .set_project_color(project_id, ws.resolved_color());
                    let _ = self
                        .workspace
                        .set_project_collapsed(project_id, ws.collapsed);
                }
                self.persisted_hydrated = true;
            }
            SpawnPurpose::NewTab { project_id } => {
                let tab_id = self.alloc_tab_id();
                let tab_title = self.sanitized_tab_fallback_title(&effective_cwd);
                if self
                    .workspace
                    .add_tab(project_id, tab_id, tab_title.clone(), pane_id)
                    .is_err()
                {
                    let new_project_id = self.alloc_project_id();
                    let ws_name = default_workspace_name(&effective_cwd, self.home_dir.as_deref());
                    let _ = self.workspace.add_project(
                        new_project_id,
                        ws_name,
                        effective_cwd,
                        tab_id,
                        tab_title,
                        pane_id,
                    );
                } else {
                    let _ = self.workspace.set_project_collapsed(project_id, false);
                }
            }
            SpawnPurpose::Split { target_pane, axis } => {
                if self
                    .workspace
                    .split_pane(target_pane, axis, pane_id)
                    .is_err()
                {
                    let tab_id = self.alloc_tab_id();
                    let tab_title = self.sanitized_tab_fallback_title(&effective_cwd);
                    if let Some(project_id) = self.workspace.active_project_id() {
                        let _ = self
                            .workspace
                            .add_tab(project_id, tab_id, tab_title, pane_id);
                    } else {
                        let project_id = self.alloc_project_id();
                        let ws_name =
                            default_workspace_name(&effective_cwd, self.home_dir.as_deref());
                        let _ = self.workspace.add_project(
                            project_id,
                            ws_name,
                            effective_cwd,
                            tab_id,
                            tab_title,
                            pane_id,
                        );
                    }
                }
            }
            SpawnPurpose::NewWorkspace { name, root_path } => {
                let project_id = self.alloc_project_id();
                let tab_id = self.alloc_tab_id();
                self.watch_path(&root_path);
                let tab_title = self.sanitized_tab_fallback_title(&root_path);
                let _ = self
                    .workspace
                    .add_project(project_id, name, root_path, tab_id, tab_title, pane_id);
            }
            SpawnPurpose::Recall { .. } | SpawnPurpose::Reopen { .. } => {}
            SpawnPurpose::Restart { replacing_pane } => {
                self.cleanup_closed_pane_control_plane(replacing_pane);
                if self
                    .workspace
                    .split_pane(replacing_pane, SplitAxis::Horizontal, pane_id)
                    .is_ok()
                {
                    let close_outcome = self.workspace.close_pane(replacing_pane);
                    if let Some(removed) = self.panes.remove(&replacing_pane) {
                        removed
                            .canvas
                            .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
                    }
                    self.last_reported_sizes.remove(&replacing_pane);
                    if let Ok(ClosePaneOutcome::Promoted {
                        new_active_pane, ..
                    }) = close_outcome
                    {
                        self.refresh_tab_metadata_for_pane(new_active_pane);
                    }
                    self.daemon.close_pane(replacing_pane, false);
                    self.prune_stale_overlays();
                } else {
                    let tab_id = self.alloc_tab_id();
                    let tab_title = self.sanitized_tab_fallback_title(&effective_cwd);
                    if let Some(project_id) = self.workspace.active_project_id() {
                        let _ = self
                            .workspace
                            .add_tab(project_id, tab_id, tab_title, pane_id);
                    } else {
                        let project_id = self.alloc_project_id();
                        let ws_name =
                            default_workspace_name(&effective_cwd, self.home_dir.as_deref());
                        let _ = self.workspace.add_project(
                            project_id,
                            ws_name,
                            effective_cwd,
                            tab_id,
                            tab_title,
                            pane_id,
                        );
                    }
                }
            }
        }

        self.reconcile_agent_composer_target();
        self.evict_hidden_tab_images(Some(window), cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.daemon.attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
        self.daemon.list_pane_pids();
        if !std::mem::take(&mut self.hold_spawn_save) {
            self.schedule_ui_state_save();
        }
    }

    fn apply_pane_status_update(&mut self, update: PaneStatusUpdate, cx: &mut Context<Self>) {
        let pane_id = update.pane_id;
        let status = update.status;
        let last_exit_code = update.last_exit_code;
        let new_cwd = update.cwd.clone();
        // A pane that already waited keeps its start, known or not.
        let started_waiting =
            status == PaneStatus::NeedsYou && self.pane_waiting(pane_id).is_none();
        let target_canvas = if let Some(entry) = self.panes.get_mut(&pane_id) {
            entry.status = status;
            if status != PaneStatus::NeedsYou {
                self.agent_bar.panes.end_wait(pane_id);
            }
            if update.title.is_some() {
                entry.title = update.title;
            }
            if update.cwd.is_some() {
                entry.told_cwd |= entry.cwd.is_some() && entry.cwd != update.cwd;
                entry.cwd = update.cwd;
            }
            if last_exit_code.is_some() {
                entry.last_exit_code = last_exit_code;
            }
            Some(entry.canvas.clone())
        } else {
            None
        };
        if started_waiting {
            self.note_waiting_started(pane_id);
        }
        let effective_status = self.effective_pane_status(pane_id);
        if let Some(canvas) = target_canvas {
            canvas.update(cx, |canvas, cx| {
                canvas.set_pane_status(effective_status, cx);
            });
        }
        if let Some(cwd) = new_cwd.as_deref() {
            self.watch_path(Path::new(cwd));
        }
        self.refresh_tab_metadata_for_pane(pane_id);
    }

    fn effective_pane_status(&self, pane_id: PaneId) -> PaneStatus {
        let base = self
            .panes
            .get(&pane_id)
            .map_or(PaneStatus::Idle, |entry| entry.status);
        // Without the daemon a live state is only the last one heard.
        if !matches!(self.daemon_state, DaemonConnectionState::Connected)
            && !matches!(base, PaneStatus::Exited { .. })
        {
            return PaneStatus::Idle;
        }
        match self.control_plane.pane_attention_override(pane_id) {
            Some(PaneAttentionState::Stuck) => PaneStatus::Stuck,
            Some(PaneAttentionState::NeedsYou) => match base {
                PaneStatus::Stuck => PaneStatus::Stuck,
                PaneStatus::Exited { code } if code != 0 && code != crate::chrome::UNKNOWN_EXIT => {
                    PaneStatus::Exited { code }
                }
                _ => PaneStatus::NeedsYou,
            },
            None => base,
        }
    }

    fn sync_pane_attention(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        let effective = self.effective_pane_status(pane_id);
        if let Some(canvas) = self.panes.get(&pane_id).map(|entry| entry.canvas.clone()) {
            canvas.update(cx, |canvas, cx| {
                canvas.set_pane_status(effective, cx);
            });
        }
        self.refresh_tab_metadata_for_pane(pane_id);
    }

    fn sync_all_pane_attention(&mut self, cx: &mut Context<Self>) {
        let pane_ids: Vec<PaneId> = self.panes.keys().copied().collect();
        for pane_id in pane_ids {
            self.sync_pane_attention(pane_id, cx);
        }
    }

    fn refresh_tab_metadata_for_pane(&mut self, pane_id: PaneId) {
        self.forget_ended_wait(pane_id);
        let target_tab = self
            .workspace
            .projects()
            .iter()
            .flat_map(|project| project.tabs.iter())
            .find(|tab| tab.root.contains_pane(pane_id))
            .map(|tab| (tab.id, tab.active_pane, tab.root.pane_ids()));

        let Some((tab_id, tab_active_pane, tab_pane_ids)) = target_tab else {
            return;
        };

        let cursor_state = aggregate_cursor_state(
            tab_pane_ids
                .iter()
                .map(|id| pane_status_to_cursor_state(self.effective_pane_status(*id))),
        );

        let resolved_title = self.panes.get(&tab_active_pane).and_then(|entry| {
            let osc = entry.title.as_deref().map(|raw| self.sanitize(raw));
            let cwd = entry.cwd.as_deref().map(|raw| self.sanitize_path(raw));
            let resumed = self.resumed_name(tab_active_pane);
            let resolved = smart_session_title(resumed, osc.as_deref(), cwd.as_deref(), "");
            (!resolved.is_empty()).then_some(resolved)
        });

        let _ = self
            .workspace
            .set_tab_metadata(tab_id, resolved_title, cursor_state);
    }

    fn active_cwd(&self) -> PathBuf {
        let pane_cwd = self
            .workspace
            .active_pane()
            .and_then(|pane_id| self.panes.get(&pane_id))
            .and_then(|p| p.cwd.as_deref());
        let project_root = self
            .workspace
            .active_project()
            .map(|p| p.root_path.as_path());
        resolve_quick_terminal_cwd(
            pane_cwd,
            project_root,
            self.home_dir.as_deref(),
            &self.default_cwd,
        )
    }

    fn pane_cwd_for(&self, pane_id: PaneId) -> PathBuf {
        let pane_cwd = self.panes.get(&pane_id).and_then(|p| p.cwd.as_deref());
        let project_root = self
            .workspace
            .projects()
            .iter()
            .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
            .map(|p| p.root_path.as_path());
        resolve_quick_terminal_cwd(
            pane_cwd,
            project_root,
            self.home_dir.as_deref(),
            &self.default_cwd,
        )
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
        let validated_cwd = cwd
            .to_str()
            .and_then(sanitize_local_cwd)
            .or_else(|| self.default_cwd.to_str().and_then(sanitize_local_cwd));
        let request = SpawnPaneRequest {
            cwd: validated_cwd.map(|p| p.to_string_lossy().into_owned()),
            shell: self.shell_for_new_terminal(),
            args: Vec::new(),
            env: Vec::new(),
            size,
        };
        self.daemon.spawn_pane(request, title, purpose);
    }

    fn action_quick_terminal(&mut self, cx: &App) {
        self.blur_agent_composer();
        self.reconcile_agent_composer_target();
        let project = self.workspace.active_project_id();
        let from = self.workspace.active_pane();
        let cwd = self.new_terminal_cwd(self.active_cwd(), from, project);
        if let Some(project_id) = project {
            self.spawn_pane_request(cwd, None, SpawnPurpose::NewTab { project_id }, cx);
        } else {
            self.spawn_pane_request(cwd, None, SpawnPurpose::Initial, cx);
        }
    }

    fn action_new_tab(&mut self, cx: &App) {
        self.action_quick_terminal(cx);
    }

    fn action_new_tab_in_project(&mut self, project_id: ProjectId, cx: &App) {
        self.blur_agent_composer();
        self.reconcile_agent_composer_target();
        let _ = self.workspace.set_project_collapsed(project_id, false);
        let active = self.workspace.active_project_id() == Some(project_id);
        let from = self.workspace.active_pane().filter(|_| active);
        let cwd = if active {
            self.active_cwd()
        } else {
            let project_root = self
                .workspace
                .projects()
                .iter()
                .find(|p| p.id == project_id)
                .map(|p| p.root_path.as_path());
            resolve_quick_terminal_cwd(
                None,
                project_root,
                self.home_dir.as_deref(),
                &self.default_cwd,
            )
        };
        let cwd = self.new_terminal_cwd(cwd, from, Some(project_id));
        self.spawn_pane_request(cwd, None, SpawnPurpose::NewTab { project_id }, cx);
    }

    /// Whether a terminal action must be dropped, saying why in the footer.
    fn refuse_while_disconnected(&mut self, cx: &mut Context<Self>) -> bool {
        if self.daemon.accepts_pane_ops() {
            return false;
        }
        self.notices.offline = true;
        cx.notify();
        true
    }

    fn action_split(&mut self, axis: SplitAxis, cx: &mut Context<Self>) {
        let Some(target_pane) = self.workspace.active_pane() else {
            self.action_new_tab(cx);
            return;
        };
        self.action_split_pane(target_pane, axis, cx);
    }

    fn action_split_pane(&mut self, target_pane: PaneId, axis: SplitAxis, cx: &mut Context<Self>) {
        if self.refuse_while_disconnected(cx) {
            return;
        }
        let cwd = self.pane_cwd_for(target_pane);
        self.spawn_pane_request(cwd, None, SpawnPurpose::Split { target_pane, axis }, cx);
    }

    fn action_close_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Protect single-pane pinned tabs from accidental close until unpinned.
        if let Some(tab) = self.workspace.active_tab()
            && tab.pinned
            && tab.pane_count() <= 1
        {
            return;
        }
        let Some(pane_id) = self.workspace.active_pane() else {
            return;
        };
        self.request_close(CloseTarget::Pane(pane_id), window, cx);
    }

    fn action_close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(is_pinned) = self
            .workspace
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
            .workspace
            .projects()
            .iter()
            .flat_map(|p| p.tabs.iter())
            .find(|t| t.id == tab_id)
            .map(|t| t.root.pane_ids())
        else {
            return;
        };
        self.cancel_or_commit_rename_before_close(None, Some(tab_id), None, window, cx);
        let prev_pane = self.workspace.active_pane();
        if self.hovered_sidebar_tab == Some(tab_id) {
            self.hovered_sidebar_tab = None;
        }
        for pane_id in pane_ids {
            let _ = self.workspace.close_pane(pane_id);
            if let Some(removed) = self.panes.remove(&pane_id) {
                removed
                    .canvas
                    .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
            }
            self.last_reported_sizes.remove(&pane_id);
            self.cleanup_closed_pane_control_plane(pane_id);
            self.daemon.close_pane(pane_id, false);
        }
        self.prune_stale_overlays();
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.daemon.list_pane_pids();
        self.schedule_ui_state_save();
    }

    fn action_close_workspace(
        &mut self,
        project_id: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A workspace without terminals asks nothing of the daemon.
        let has_panes = self
            .workspace
            .projects()
            .iter()
            .any(|p| p.id == project_id && !p.tabs.is_empty())
            || self.resume.has_shells(project_id);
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
        if self.hovered_sidebar_project == Some(project_id) {
            self.hovered_sidebar_project = None;
        }
        let prev_pane = self.workspace.active_pane();
        let Ok(mut pane_ids) = self.workspace.close_project(project_id) else {
            return;
        };
        pane_ids.extend(self.resume.drop_workspace(project_id, &self.workspace));
        for pane_id in pane_ids {
            if let Some(removed) = self.panes.remove(&pane_id) {
                removed
                    .canvas
                    .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
            }
            self.last_reported_sizes.remove(&pane_id);
            self.cleanup_closed_pane_control_plane(pane_id);
            self.daemon.close_pane(pane_id, false);
        }
        self.prune_stale_overlays();
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.daemon.list_pane_pids();
        self.schedule_ui_state_save();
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
        let prev_pane = self.workspace.active_pane();
        let close_outcome = self.workspace.close_pane(pane_id);
        if let Some(removed) = self.panes.remove(&pane_id) {
            removed
                .canvas
                .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
        }
        self.last_reported_sizes.remove(&pane_id);
        self.cleanup_closed_pane_control_plane(pane_id);
        if let Ok(ClosePaneOutcome::Promoted {
            new_active_pane, ..
        }) = close_outcome
        {
            self.refresh_tab_metadata_for_pane(new_active_pane);
        }
        self.daemon.close_pane(pane_id, false);
        self.prune_stale_overlays();
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.daemon.list_pane_pids();
        self.schedule_ui_state_save();
    }

    fn action_toggle_pin_tab(&mut self, tab_id: TabId) {
        if self.workspace.toggle_pin_tab(tab_id).is_ok() {
            self.schedule_ui_state_save();
        }
    }

    fn action_toggle_zoom_pane(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.toggle_zoom_pane(tab_id, pane_id).is_ok() {
            self.reconcile_agent_composer_target();
            self.sync_focus(window, cx);
        }
    }

    fn action_toggle_active_pane_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.workspace.active_tab() {
            let tab_id = tab.id;
            let pane_id = tab.active_pane;
            self.action_toggle_zoom_pane(tab_id, pane_id, window, cx);
        }
    }

    fn action_cycle_workspace_color(&mut self) {
        let Some(project) = self.workspace.active_project() else {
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
                .workspace
                .set_project_color(project_id, next_color)
                .is_ok()
        {
            self.schedule_ui_state_save();
        }
    }

    fn action_new_workspace(&mut self, cx: &App) {
        self.blur_agent_composer();
        self.reconcile_agent_composer_target();
        // A new workspace has no folder of its own yet.
        let from = self.workspace.active_pane();
        let cwd = self.new_terminal_cwd(self.active_cwd(), from, None);
        let base_name = default_workspace_name(&cwd, self.home_dir.as_deref());
        let name = if self
            .workspace
            .projects()
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&base_name))
        {
            let mut n = self.workspace.projects().len().saturating_add(1).max(2);
            loop {
                let candidate = format!("Workspace {n}");
                if !self
                    .workspace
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
        self.reconcile_agent_composer_target();
        let Some(active_pane) = self.workspace.active_pane() else {
            self.action_new_tab(cx);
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
        if self.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
        let prev_pane = self.workspace.active_pane();
        let _ = self.workspace.focus_direction(direction);
        self.reconcile_agent_composer_target();
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn action_select_tab_index(
        &mut self,
        one_based_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_rename.is_some() {
            self.commit_inline_rename(window, cx);
        }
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
        self.reconcile_agent_composer_target();
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn scroll_active_pane(&self, command: ScrollCommand, cx: &mut Context<Self>) -> bool {
        let Some(canvas) = self
            .workspace
            .active_pane()
            .and_then(|pane_id| self.panes.get(&pane_id))
            .map(|entry| entry.canvas.clone())
        else {
            return false;
        };
        canvas.update(cx, |canvas, cx| canvas.scroll_command(command, cx))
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
            if let Some(entry) = self.panes.get(&pane_id)
                && entry.canvas.read(cx).viewport().needs_kitty_resync()
            {
                self.daemon.attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
            }
        }
    }

    fn execute_palette_command(
        &mut self,
        cmd: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette.close();
        match cmd {
            PaletteCommand::QuickTerminal => self.action_quick_terminal(cx),
            PaletteCommand::SelectAll
            | PaletteCommand::ClearTerminal
            | PaletteCommand::NextTab
            | PaletteCommand::PreviousTab
            | PaletteCommand::LastTab => self.action_palette_text_or_tab(cmd, window, cx),
            PaletteCommand::NewTab => self.action_new_tab(cx),
            PaletteCommand::NewWorkspace => self.action_new_workspace(cx),
            PaletteCommand::RenameWorkspace => {
                if let Some(project_id) = self.workspace.active_project_id() {
                    self.set_sidebar_open(true);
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
                if let Some(tab) = self.workspace.active_tab() {
                    let tab_id = tab.id;
                    self.set_sidebar_open(true);
                    if let Some(project_id) = self.workspace.active_project_id() {
                        let _ = self.workspace.set_project_collapsed(project_id, false);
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
                if let Some(tab) = self.workspace.active_tab() {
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
                    self.set_sidebar_open(true);
                    if let Some(project_id) = self.workspace.active_project_id() {
                        let _ = self.workspace.set_project_collapsed(project_id, false);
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
                if let Some(tab) = self.workspace.active_tab() {
                    let tab_id = tab.id;
                    self.action_toggle_pin_tab(tab_id);
                }
            }
            PaletteCommand::CycleWorkspaceColor => self.action_cycle_workspace_color(),
            PaletteCommand::SplitRight => self.action_split(SplitAxis::Horizontal, cx),
            PaletteCommand::SplitDown => self.action_split(SplitAxis::Vertical, cx),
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
                self.open_settings(SettingsSection::General, window, cx);
                cx.notify();
                return;
            }
            PaletteCommand::ResumeHere => {
                if let Some(pane_id) = self.workspace.active_pane() {
                    self.resume_here(pane_id, cx);
                }
            }
            PaletteCommand::ResumeAll => self.resume_all(cx),
            PaletteCommand::DismissResume => {
                if let Some(pane_id) = self.workspace.active_pane() {
                    self.dismiss_resume(pane_id, cx);
                }
            }
            PaletteCommand::About => {
                self.open_settings(SettingsSection::About, window, cx);
            }
            PaletteCommand::RestartDaemon => {
                self.open_daemon_restart(window, cx);
                cx.notify();
                return;
            }
            PaletteCommand::RefreshControlPlane => {
                self.daemon
                    .refresh_control_plane(self.control_plane.timeline_filter_pane);
            }
            PaletteCommand::FindInTerminal => {
                if matches!(self.control_plane.surface_mode, SurfaceMode::AgentView) {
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
        if self.workspace.active_pane() != Some(pane_id)
            || !self.panes.contains_key(&pane_id)
            || self.has_modal_or_inline_focus()
            || !matches!(self.control_plane.surface_mode, SurfaceMode::Terminal)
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
            || self.agent_composer_focused
            || self.agent_peer_filter_focused;
        // Aimed at a dialog that has just closed on its answer.
        if self
            .enter_repeat_guard
            .late_for_answer(key, mods, aimed, Instant::now())
        {
            self.enter_repeat_guard
                .arm_pressed(key, Instant::now(), cx.compositor_name());
            cx.stop_propagation();
            return;
        }
        let awaited = self.awaits_answer();
        let open: Vec<bool> = self.open_to_keys().collect();
        self.route_key_down(event, window, cx);
        let closed = open
            .into_iter()
            .zip(self.open_to_keys())
            .any(|(was, is)| was && !is);
        if awaited || self.awaits_answer() || closed {
            self.enter_repeat_guard
                .arm_pressed(key, Instant::now(), cx.compositor_name());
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
        let arrow_repeats = self.arrow_down.repeats(key, event.is_held, Instant::now());

        // 0. Escape cancels an active live-reordering drag and restores pre-drag order cleanly.
        if key == "escape" && self.live_drag.is_some() {
            self.cancel_live_drag(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self
            .enter_repeat_guard
            .drops(key, event.is_held, Instant::now())
        {
            cx.stop_propagation();
            return;
        }
        // A shortcut is how the keyboard asks for a tab; plain typing is not.
        if (mods.platform || mods.control)
            && let Some(pane_id) = self.keyless_pane.take()
            && self.hand_keyboard_over(pane_id, &event.keystroke, window, cx)
        {
            cx.stop_propagation();
            return;
        }
        self.presses = self.presses.wrapping_add(1);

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
        if self.inline_rename.is_some() {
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
                    if let Some(rename) = self.inline_rename.as_mut() {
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
                    if let Some(rename) = self.inline_rename.as_mut()
                        && rename.clear_selection()
                    {
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {
                    if is_text_select_all_shortcut(mods, key) {
                        if let Some(rename) = self.inline_rename.as_mut()
                            && rename.select_all()
                        {
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if is_text_paste_shortcut(mods, key) {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                            && let Some(rename) = self.inline_rename.as_mut()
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
                        && let Some(rename) = self.inline_rename.as_mut()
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

        // 2. Floating context menu captures Escape and blocks stray typing into terminal.
        if self.context_menu.is_some() {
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
        if self.palette.open {
            if text_keys::is_palette_shortcut(mods, key) {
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
                    if is_text_paste_shortcut(mods, key) {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            self.palette.push_str(&text);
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
                        self.palette.push_str(text);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
            }
        }

        if self.control_plane.inspector_open {
            self.handle_hook_inspector_key(event, window, cx);
            return;
        }

        // Paging the exact command never moves the selection or types into the deny reason.
        if self.control_plane.asks_hub.open
            && matches!(key, "pageup" | "pagedown")
            && self
                .exact_view
                .scroll_page(ExactSurface::AsksHub, key == "pagedown")
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        // 4. Pending Asks Hub modal captures navigation, CAS approve/deny, inspect, jump, and Esc.
        if self.control_plane.asks_hub.open {
            if self.asks_hub_deny.editing().is_some() {
                let Some(editing_ask_id) = self.sync_asks_hub_deny_reason_editing() else {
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
                        if !event.is_held
                            && !mods.function
                            && !mods.control
                            && !mods.platform
                            && !mods.alt
                            && !mods.shift
                            && self.control_plane.asks_hub.selected_ask_id.as_deref()
                                == Some(editing_ask_id.as_str())
                            && self.ask_is_actionable(&editing_ask_id)
                        {
                            self.resolve_ask_decision(&editing_ask_id, ApprovalDecision::Deny);
                        } else if self.control_plane.asks_hub.selected_ask_id.as_deref()
                            != Some(editing_ask_id.as_str())
                            || !self.ask_is_actionable(&editing_ask_id)
                        {
                            self.cancel_asks_hub_deny_reason_editing();
                        }
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "backspace" | "delete" => {
                        if mods.platform || mods.control {
                            self.control_plane.asks_hub.clear_deny_reason_draft();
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
                        self.asks_hub_deny.act();
                    }
                    if key == "up" {
                        self.control_plane.select_prev_ask();
                    } else {
                        self.control_plane.select_next_ask();
                    }
                    self.scroll_asks_hub_to_selected();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" => {
                    if self.asks_hub_deny.shortcut(key) == Some(HubShortcut::Jump)
                        && let Some(pane_id) = self
                            .control_plane
                            .selected_ask()
                            .and_then(|ask| ask.pane_id)
                            .filter(|pid| self.workspace.contains_pane(*pid))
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
                            self.asks_hub_deny.shortcut(&key.to_ascii_lowercase())
                    {
                        let selected = self.control_plane.selected_ask().map(|a| a.ask_id.clone());
                        match (shortcut, selected) {
                            (HubShortcut::Approve, Some(ask_id)) => {
                                self.resolve_ask_decision(&ask_id, ApprovalDecision::Approve);
                            }
                            (HubShortcut::Deny, Some(ask_id)) => {
                                self.resolve_ask_decision(&ask_id, ApprovalDecision::Deny);
                            }
                            (HubShortcut::Inspect, Some(ask_id)) => {
                                self.control_plane.toggle_inspect_ask(&ask_id);
                            }
                            (HubShortcut::Dismiss, Some(ask_id)) => {
                                self.ask_dismiss_questions(Some(&ask_id));
                            }
                            (HubShortcut::DismissOld, _) => self.ask_dismiss_questions(None),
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

        // 5. Settings & Tools sheet captures Escape and toggle shortcut cleanly.
        if self.control_plane.settings_open {
            if key == "escape"
                || (is_chrome_primary_modifier(mods) && is_settings_shortcut_key(key))
            {
                self.close_settings(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if is_hook_inspector_shortcut(mods, key) {
                self.open_hook_inspector(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if let Some(command) = font_zoom_command(mods, key) {
                self.run_font_command(command, cx);
                cx.notify();
            } else if self.handle_attention_key(key, mods, cx)
                || self.handle_terminal_font_key(key, mods, cx)
            {
                cx.notify();
            }
            if !ks.is_modifier_key() {
                cx.stop_propagation();
            }
            return;
        }

        // 6. System Monitor modal captures Escape and toggle shortcut cleanly.
        if self.monitor_modal_open {
            if key == "escape"
                || (is_chrome_secondary_shift_modifier(mods) && key.eq_ignore_ascii_case("m"))
            {
                self.monitor_modal_open = false;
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
        let in_agent_view = matches!(self.control_plane.surface_mode, SurfaceMode::AgentView);

        if in_agent_view
            && matches!(key, "pageup" | "pagedown")
            && self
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
                        self.action_split(SplitAxis::Vertical, cx);
                        self.sync_focus(window, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                "n" => {
                    self.action_new_workspace(cx);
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
                    self.toggle_surface_mode(window, cx);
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
            self.palette.open_fresh();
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
                    self.action_quick_terminal(cx);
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
                    self.action_new_tab(cx);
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
                        self.action_split(SplitAxis::Horizontal, cx);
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
                        if self.agent_composer_focused && self.paste_into_agent_composer(cx) {
                            cx.notify();
                        }
                        if self.agent_peer_filter_captures_keys()
                            && let Some(text) =
                                cx.read_from_clipboard().and_then(|item| item.text())
                            && self.agent_peer_filter.push_str(&text)
                        {
                            cx.notify();
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if self.find_bar.open {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                            && self.find_bar.push_str(&text)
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

        // The peer list keys work from the filter too, never from the composer.
        if in_agent_view
            && !self.agent_composer_focused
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
                    if self.agent_peer_filter.query.is_empty() {
                        self.agent_peer_filter_focused = false;
                    } else {
                        self.agent_peer_filter.query.clear();
                    }
                }
                "enter" | "tab" => {}
                "backspace" | "delete" => {
                    if mods.platform || mods.control {
                        self.agent_peer_filter.query.clear();
                    } else {
                        self.agent_peer_filter.pop_char();
                    }
                }
                _ => {
                    if is_text_paste_shortcut(mods, key) {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            self.agent_peer_filter.push_str(&text);
                        }
                    } else if !mods.control
                        && !mods.platform
                        && !mods.alt
                        && let Some(text) = ks.key_char.as_deref()
                    {
                        self.agent_peer_filter.push_str(text);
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
        if in_agent_view && self.agent_composer_focused {
            if self.redactor.is_none()
                || !matches!(self.daemon_state, DaemonConnectionState::Connected)
            {
                self.blur_agent_composer();
                if !ks.is_modifier_key() {
                    cx.stop_propagation();
                }
                cx.notify();
                return;
            }
            self.reconcile_agent_composer_target();
            if !self.agent_composer_focused || self.agent_composer_target.is_none() {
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
                        if let Some(expected_target) = self.agent_composer_target {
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
                    let had_notice = self.agent_composer_notice.take().is_some();
                    let changed = if mods.platform || mods.control {
                        let had = !self.agent_composer_draft.is_empty();
                        self.agent_composer_draft.clear();
                        had
                    } else {
                        self.agent_composer_draft.pop().is_some()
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
                        match append_composer_input(&mut self.agent_composer_draft, text) {
                            ComposerInputOutcome::Appended => {
                                self.agent_composer_notice = None;
                                cx.notify();
                            }
                            ComposerInputOutcome::LimitReached => {
                                self.agent_composer_notice =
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
                        self.find_changed(find::When::AfterPause, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {
                    if is_text_paste_shortcut(mods, key) {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                            && self.find_bar.push_str(&text)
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
                        && self.find_bar.push_str(text)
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
    fn peer_open(&self, name: &str) -> Option<bool> {
        self.control_plane
            .mthop_peers
            .iter()
            .find(|peer| peer.name == name)
            .map(|peer| peer.status != MthopPeerStatus::Offline)
    }

    fn refresh_question_texts(&mut self) {
        let texts = self
            .control_plane
            .pending_asks
            .iter()
            .filter_map(|ask| {
                let (asker, asked) = agent_question_parties(ask, &self.control_plane.mthop_peers)?;
                let line = ask.detail.lines().find(|line| !line.trim().is_empty());
                // Redacted whole, then cut: a cut could split a secret past recognising.
                let line = self.sanitize(line.unwrap_or_default().trim());
                let cut = bounded_utf8_prefix(&line, MAX_QUESTION_LINE_BYTES);
                let first_line = if cut.len() < line.len() {
                    format!("{cut}…")
                } else {
                    line
                };
                let text = QuestionText {
                    asker: SharedString::from(self.sanitize(asker)),
                    asked: SharedString::from(self.sanitize(asked)),
                    first_line: SharedString::from(first_line),
                };
                Some((ask.ask_id.clone(), text))
            })
            .collect();
        self.question_texts = texts;
    }

    /// The peers as the Agent View shows them, sanitised.
    fn agent_peer_items(&self) -> Vec<AgentPeerItem> {
        let mut questions: HashMap<&str, Vec<AskedQuestion>> = HashMap::new();
        for ask in &self.control_plane.pending_asks {
            if let Some((asker, asked)) =
                agent_question_parties(ask, &self.control_plane.mthop_peers)
            {
                let text = self.question_texts.get(&ask.ask_id);
                questions.entry(asker).or_default().push(AskedQuestion {
                    asked: text.map(|text| text.asked.clone()).unwrap_or_default(),
                    asked_open: self.peer_open(asked),
                    sent_at_ms: ask.created_at_ms,
                    first_line: text.map(|text| text.first_line.clone()).unwrap_or_default(),
                });
            }
        }

        self.control_plane
            .mthop_peers
            .iter()
            .enumerate()
            .map(|(index, peer)| {
                let sanitized_name = self.sanitize(&peer.name);
                let name = if sanitized_name.trim().is_empty() {
                    SharedString::from("peer")
                } else {
                    SharedString::from(sanitized_name)
                };
                let agent = peer
                    .agent
                    .as_deref()
                    .map(|raw| self.sanitize(raw))
                    .filter(|s| !s.trim().is_empty())
                    .map(SharedString::from);
                let place = self.control_plane.mthop_places.get(index);
                let link = match place.map(|place| place.location) {
                    None => PeerLink::Unknown,
                    Some(MthopPeerLocation::InPane(pane_id))
                        if self.workspace.contains_pane(pane_id) =>
                    {
                        PeerLink::InPane {
                            pane_id,
                            title: SharedString::from(self.pane_display_title(pane_id)),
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
    ) -> (Option<SharedString>, SharedString) {
        let tab_cwd = self.pane_cwd_or_project(tab.active_pane, project);
        let git_branch = self
            .git_snapshot_for_path(&tab_cwd)
            .map(|summary| summary.head_label);
        let folded_path = self.sanitize_path(&tab_cwd.to_string_lossy());
        let foreground_proc = self
            .monitor_state
            .foreground_process(tab.active_pane)
            .map(|raw| self.sanitize(raw));
        resolve_tab_subline(
            display_title,
            git_branch.as_deref(),
            &folded_path,
            foreground_proc.as_deref(),
            badge,
        )
    }

    fn build_titlebar_state(&self, is_fullscreen: bool, window_width: f32) -> TitlebarState {
        let (active_workspace, active_tab) = match self.workspace.active_project() {
            Some(project) => {
                let ws_name = SharedString::from(self.sanitize(&project.name));
                let tab_name = project
                    .tabs
                    .iter()
                    .find(|t| t.id == project.active_tab)
                    .map(|tab| SharedString::from(self.tab_display_title(tab, project)));
                (Some(ws_name), tab_name)
            }
            None => (None, None),
        };
        TitlebarState {
            sidebar_open: self.sidebar_open,
            waiting: self.any_pane_waiting(),
            is_fullscreen,
            window_width,
            active_workspace,
            active_tab,
            surface_mode: self.control_plane.surface_mode,
            pending_asks_count: self.control_plane.actionable_ask_count(),
            highest_ask_priority: self.control_plane.highest_priority(),
            asks_hub_open: self.control_plane.asks_hub.open,
            settings_open: self.control_plane.settings_open,
            update: self.update.updates.notice(),
        }
    }

    fn build_asks_hub_item(
        &self,
        ask: &PendingAskSummary,
        selected_id: Option<&str>,
        expanded_id: Option<&str>,
    ) -> AsksHubAskItem {
        let resolvable = is_ask_resolvable(ask);
        let in_flight = ask
            .approval_id
            .is_some_and(|id| self.control_plane.is_resolution_in_flight(id));
        let live_pane_id = ask.pane_id.filter(|pid| self.workspace.contains_pane(*pid));
        let pane_label = live_pane_id.map(|pid| SharedString::from(self.pane_display_title(pid)));
        let parties = agent_question_parties(ask, &self.control_plane.mthop_peers);
        let question = parties.map(|(asker, asked)| AgentQuestion {
            asker: SharedString::from(self.sanitize(asker)),
            asked: SharedString::from(self.sanitize(asked)),
            asked_open: self.peer_open(asked),
            age: format_age(unix_now_ms(), ask.created_at_ms).map(SharedString::from),
        });
        let expanded = expanded_id == Some(ask.ask_id.as_str());
        let is_hook = ask.source == PendingAskSource::HookApproval;
        let text = card_text(
            |raw| self.sanitize_control_plane_multiline(raw),
            &ask.title,
            &ask.detail,
            is_hook,
            self.truncated_ask_ids.contains(&ask.ask_id),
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
            SharedString::from(self.sanitize(&ask.detail))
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
                .filter(|_| expanded && resolvable)
                .and_then(|id| self.exact_view.content(id).cloned()),
            question,
        }
    }

    fn build_asks_hub_feedback(&self) -> Option<AsksHubFeedback> {
        self.control_plane
            .asks_hub
            .last_feedback
            .as_ref()
            .map(|fb| {
                let detail = fb
                    .detail
                    .as_deref()
                    .map(|raw| self.sanitize(raw))
                    .filter(|s| !s.trim().is_empty());
                let message = match detail {
                    Some(text) => SharedString::from(format!("{} · {text}", fb.approval_id)),
                    None => SharedString::from(format!("{}", fb.approval_id)),
                };
                AsksHubFeedback {
                    kind: fb.kind,
                    message,
                }
            })
    }

    fn build_asks_hub_model(&self) -> AsksHubModel {
        let selected_id = self.control_plane.asks_hub.selected_ask_id.as_deref();
        let expanded_id = self.control_plane.asks_hub.expanded_ask_id.as_deref();

        let items = self
            .control_plane
            .pending_asks
            .iter()
            .map(|ask| self.build_asks_hub_item(ask, selected_id, expanded_id))
            .collect();

        let feedback = self.build_asks_hub_feedback();

        let deny_reason_editing = self.asks_hub_deny.editing().is_some_and(|editing_id| {
            selected_id == Some(editing_id) && self.ask_is_actionable(editing_id)
        });
        let deny_reason_draft = if deny_reason_editing {
            SharedString::from(self.sanitize_control_plane_text(
                &self.control_plane.asks_hub.deny_reason_draft,
                MAX_DENY_REASON_DRAFT_BYTES,
            ))
        } else {
            SharedString::from("")
        };

        AsksHubModel {
            open_generation: self.asks_hub_generation,
            total_count: self.control_plane.total_pending_asks(),
            blocking_count: self.control_plane.blocking_ask_count(),
            items,
            feedback,
            deny_reason_editing,
            deny_reason_draft,
            keys_held: self.asks_hub_deny.keys_held(),
            dismiss: self.dismiss_view(),
        }
    }

    fn pane_has_hook_capability(&self, pane_id: PaneId) -> bool {
        self.control_plane.hook_events.iter().any(|ev| {
            ev.event.pane_id == Some(pane_id)
                && same_run(ev.instance_id, self.control_plane.hook_instance)
        }) || self
            .control_plane
            .pending_asks
            .iter()
            .any(|ask| ask.source == PendingAskSource::HookApproval && ask.pane_id == Some(pane_id))
    }

    fn pane_cwd_basename(&self, pane_id: PaneId, project: &ProjectState) -> String {
        let cwd = self.pane_cwd_or_project(pane_id, project);
        let folded = self.sanitize_path(&cwd.to_string_lossy());
        if folded == "~" {
            return "~".to_owned();
        }
        cwd.file_name()
            .and_then(|name| name.to_str())
            .map(|name| self.sanitize(name))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s != "/" && s != "\\")
            .unwrap_or(folded)
    }

    fn build_agent_view_model(&self) -> AgentViewModel {
        let active_pane = self
            .workspace
            .active_pane()
            .filter(|pid| self.workspace.contains_pane(*pid));
        let timeline_filter_pane = self
            .control_plane
            .timeline_filter_pane
            .filter(|pid| self.workspace.contains_pane(*pid));
        let timeline_filter_label =
            timeline_filter_pane.map(|pid| SharedString::from(self.pane_display_title(pid)));

        let mut sessions: Vec<AgentSessionItem> = Vec::new();
        let mut seen_panes: HashSet<PaneId> = HashSet::new();
        for project in self.workspace.projects() {
            for tab in &project.tabs {
                for pane_id in tab.root.pane_ids() {
                    if !seen_panes.insert(pane_id) {
                        continue;
                    }
                    let status = self.effective_pane_status(pane_id);
                    sessions.push(AgentSessionItem {
                        pane_id,
                        title: SharedString::from(self.pane_display_title(pane_id)),
                        cwd_basename: SharedString::from(self.pane_cwd_basename(pane_id, project)),
                        badge: self.pane_badge(pane_id),
                        cursor_state: pane_status_to_cursor_state(status),
                        has_hook_capability: self.pane_has_hook_capability(pane_id),
                        is_active_pane: active_pane == Some(pane_id),
                        is_timeline_filtered: timeline_filter_pane == Some(pane_id),
                    });
                }
            }
        }

        let peers = self.agent_peer_items();

        let expanded_ask_id = self.agent_view_expanded_ask_id.as_deref();
        let inline_approvals: Vec<AsksHubAskItem> =
            filter_inline_approvals(&self.control_plane.pending_asks)
                .into_iter()
                .map(|ask| self.build_asks_hub_item(ask, None, expanded_ask_id))
                .collect();

        let redactor_available = self.redactor.is_some();
        let timeline: Vec<AgentTimelineItem> = self
            .control_plane
            .timeline
            .iter()
            .rev()
            .map(|ev| {
                let live_pane_id = ev.pane_id.filter(|pid| self.workspace.contains_pane(*pid));
                let pane_label =
                    live_pane_id.map(|pid| SharedString::from(self.pane_display_title(pid)));
                let expanded =
                    !ev.event_id.is_empty() && self.expanded_timeline_events.contains(&ev.event_id);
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

        let daemon_connected = matches!(self.daemon_state, DaemonConnectionState::Connected);
        let composer_target_pane = self.resolve_agent_composer_target_pane();
        let composer_target_label =
            composer_target_pane.map(|pid| SharedString::from(self.pane_display_title(pid)));
        let composer_draft =
            if redactor_available {
                SharedString::from(self.sanitize_control_plane_text(
                    &self.agent_composer_draft,
                    MAX_COMPOSER_DRAFT_BYTES,
                ))
            } else {
                SharedString::from("")
            };
        let composer_can_send = daemon_connected
            && redactor_available
            && composer_target_pane.is_some_and(|target| {
                validate_composer_send_target(
                    self.agent_composer_target,
                    composer_target_pane,
                    target,
                    self.workspace.contains_pane(target),
                )
            })
            && !self.agent_composer_draft.trim().is_empty();

        AgentViewModel {
            total_panes: sessions.len(),
            total_peers: peers.len(),
            mthop_bus: self.control_plane.mthop_bus,
            mthop_cmd_copied: self.copied_command == Some(MTHOP_INSTALL_COMMAND),
            total_pending_asks: self.control_plane.total_pending_asks(),
            agent_questions_count: self
                .control_plane
                .total_pending_asks()
                .saturating_sub(self.control_plane.actionable_ask_count()),
            blocking_asks_count: self.control_plane.blocking_ask_count(),
            now_ms: unix_now_ms(),
            peer_filter: SharedString::from(self.agent_peer_filter.query.clone()),
            peer_filter_focused: self.agent_peer_filter_focused,
            offline_expanded: self.agent_offline_peers_expanded,
            peer_cursor: self.agent_peer_cursor,
            peer_notice: self.peer_notice.as_ref().map(|notice| notice.text.clone()),
            resuming: self.peer_resume.map(|pending| pending.key),
            can_forget: self.control_plane.mthop_can_forget,
            forget_age: self.forget_age.age,
            forgetting: self.peer_forget.running.clone(),
            peer_report: self.peer_forget.report.clone(),
            peer_report_fading: self.peer_forget.fading,
            peer_list_area: self.peer_list_area.clone(),
            dialog_open: self.daemon_restart_dialog.is_some()
                || self.peer_forget.dialog.is_some()
                || self.update.dialog_open()
                || self.workspace_close.is_some()
                || self.quota.sheet_open(),
            quota_low: self.quota.low_accounts(unix_now_ms()),
            offer_account_resume: self.daemon.takes_quota(),
            cursor_view: self.agent_peer_cursor_view.clone(),
            highest_ask_priority: self.control_plane.highest_priority(),
            timeline_filter_pane,
            timeline_filter_label,
            focused_pane_id: active_pane,
            sessions,
            peers,
            inline_approvals,
            feedback: self.build_asks_hub_feedback(),
            timeline,
            composer_target_pane,
            composer_target_label,
            composer_draft,
            composer_notice: self.agent_composer_notice.clone(),
            composer_focused: self.agent_composer_focused && redactor_available,
            composer_can_send,
            redactor_available,
            daemon_connected,
        }
    }

    fn build_settings_sheet_model(&self, cx: &App) -> SettingsSheetModel {
        let hook_events = self
            .control_plane
            .hook_events
            .iter()
            .take(usize::try_from(DEFAULT_HOOK_EVENTS_LIMIT).unwrap_or(usize::MAX))
            .map(|entry| {
                let ev = &entry.event;
                let agent = self.sanitize(&ev.agent_kind);
                let agent_kind = if agent.trim().is_empty() {
                    SharedString::from("agent")
                } else {
                    SharedString::from(agent)
                };
                let name = self.sanitize(&ev.hook_name);
                let hook_name = if name.trim().is_empty() {
                    SharedString::from("hook")
                } else {
                    SharedString::from(name)
                };
                let mut detail = self.sanitize(&ev.detail);
                if entry.detail_kind == HookDetailKind::Description && !detail.is_empty() {
                    detail.insert_str(0, "Agent's description: ");
                }
                let detail = SharedString::from(detail);
                let outcome = ev
                    .outcome
                    .as_deref()
                    .map(|raw| self.sanitize(raw))
                    .filter(|s| !s.trim().is_empty())
                    .map(SharedString::from);

                SettingsHookEventItem {
                    hook_event_id: ev.hook_event_id,
                    agent_kind,
                    hook_name,
                    detail,
                    outcome,
                    exit_code: ev.exit_code,
                    duration_ms: ev.duration_ms,
                    created_at_ms: ev.created_at_ms,
                }
            })
            .collect();

        SettingsSheetModel {
            open_generation: self.settings_generation,
            animate_enter: self.settings_animate_enter,
            active_section: self.control_plane.settings_section,
            daemon_state: self.daemon_state.clone(),
            daemon_embedded: self.daemon_embedded,
            daemon_build: self.daemon_build.clone(),
            details_copied: self.copied_command == Some(about::DETAILS_COPIED),
            terminal_font: self.terminal_font.model(cx),
            new_terminals: self.new_terminals.model(self.terminal_font.focus),
            attention: self.notifications.model(&self.reduced_motion),
            daemon_rows: self.daemon_rows_model(),
            surface_mode: self.control_plane.surface_mode,
            pending_asks_count: self.control_plane.actionable_ask_count(),
            hook_cmd_copied: self.copied_command == Some(TERMOTH_HOOK_SETUP_COMMAND),
            forget_age: self.forget_age.age,
            check_updates: self.update_checks_enabled(),
            update_line: self
                .update
                .updates
                .status_line(self.update_checks_enabled())
                .into(),
            update_found: self.update.updates.notice().is_some(),
            update_checking: self.update.updates.is_checking(),
            update_problem: self.update.switch.problem(),
            scroll: self.settings_scroll.clone(),
            hook_events,
        }
    }

    fn build_sidebar_items(&self) -> Vec<SidebarProjectItem> {
        let now = Instant::now();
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
                    .enumerate()
                    .map(|(tab_idx, tab)| {
                        let panes = tab
                            .root
                            .pane_ids()
                            .into_iter()
                            .map(|pane_id| {
                                let status = self.effective_pane_status(pane_id);
                                SidebarPaneItem {
                                    id: pane_id,
                                    label: SharedString::from(self.pane_display_title(pane_id)),
                                    badge: self.pane_badge(pane_id),
                                    active: is_active_project
                                        && tab.id == project.active_tab
                                        && tab.active_pane == pane_id,
                                    cursor_state: pane_status_to_cursor_state(status),
                                }
                            })
                            .collect();

                        let title = self.tab_display_title(tab, project);
                        let badge = self.tab_badge(tab);
                        let (subline_branch, subline_detail) =
                            self.build_tab_subline(tab, project, &title, badge);
                        let shortcut_hint = if is_active_project {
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
                            active: tab.id == project.active_tab,
                            hovered: self.hovered_sidebar_tab == Some(tab.id),
                            cursor_state: tab.cursor_state,
                            waiting: self.sidebar_waiting(tab),
                            panes,
                        }
                    })
                    .collect();

                SidebarProjectItem {
                    id: project.id,
                    name: SharedString::from(self.sanitize(&project.name)),
                    color: project.color,
                    collapsed: project.collapsed,
                    body_mounted: !project.collapsed
                        || self
                            .section_motion
                            .get(&project.id)
                            .is_some_and(|m| m.is_running(now)),
                    active: is_active_project,
                    hovered: self.hovered_sidebar_project == Some(project.id),
                    git,
                    tabs,
                    closing: self.is_checking_workspace(project.id),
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
            .and_then(|pane_id| self.panes.get(&pane_id).map(|entry| (pane_id, entry)))
        {
            Some((pane_id, entry)) => {
                let viewport = entry.canvas.read(cx).viewport();
                (
                    viewport.cols(),
                    viewport.rows(),
                    matches!(self.daemon_state, DaemonConnectionState::Connected)
                        .then(|| self.effective_pane_status(pane_id)),
                )
            }
            None => (DEFAULT_COLS, DEFAULT_ROWS, None),
        };

        let telemetry = self.monitor_state.snapshot().map(|snap| FooterTelemetry {
            host_cpu_percent: snap.host_cpu_percent,
            host_memory_percent: snap.host_memory_percent(),
            termoth_rss_bytes: snap.total_termoth_rss_bytes(),
        });

        FooterModel {
            daemon_state: self.daemon_state.clone(),
            cwd_display,
            git,
            cols,
            rows,
            pane_status,
            waiting_label: self
                .workspace
                .active_pane()
                .and_then(|pane_id| self.pane_waiting(pane_id))
                .map(crate::attention::Waiting::label),
            telemetry,
            monitor_open: self.monitor_modal_open,
            daemon_notice: match &self.daemon_build {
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
            daemon_restart_offered: self.daemon_build.offers_restart(),
            resumed_behind: self.resumed_behind.is_some(),
            dialog_open: self.daemon_restart_dialog.is_some()
                || self.peer_forget.dialog.is_some()
                || self.update.dialog_open()
                || self.workspace_close.is_some()
                || self.quota.sheet_open(),
            error_notice: self.notices.text().map(SharedString::from),
            notice_is_error: self.notices.has_error(),
        }
    }

    fn build_pane_headers(
        &self,
        tab: &TabState,
        project: &ProjectState,
    ) -> HashMap<PaneId, PaneHeaderInfo> {
        let mut map = HashMap::new();
        let resumable = self.resumable_panes();
        for pane_id in tab.root.pane_ids() {
            let status = self.effective_pane_status(pane_id);
            map.insert(
                pane_id,
                PaneHeaderInfo {
                    title: SharedString::from(self.pane_display_title(pane_id)),
                    badge: self.pane_badge(pane_id),
                    cursor_state: pane_status_to_cursor_state(status),
                    resume: self.resume_header(pane_id, &resumable),
                    agent: self.agent_header(pane_id, tab, project),
                },
            );
        }
        map
    }

    fn build_monitor_modal_model(&self) -> MonitorModalModel {
        let active_pane = self.workspace.active_pane();
        let mut rows: Vec<MonitorModalPaneRow> = Vec::new();
        let mut seen: HashSet<PaneId> = HashSet::new();

        // First include panes present in the sorted monitor snapshot (CPU desc, RSS desc).
        for usage in self.monitor_state.sorted_panes() {
            if !self.workspace.contains_pane(usage.pane_id) {
                continue;
            }
            seen.insert(usage.pane_id);
            let status = self.effective_pane_status(usage.pane_id);
            rows.push(MonitorModalPaneRow {
                pane_id: usage.pane_id,
                title: SharedString::from(self.pane_display_title(usage.pane_id)),
                badge: self.pane_badge(usage.pane_id),
                cursor_state: pane_status_to_cursor_state(status),
                foreground_process: usage
                    .foreground_process
                    .as_deref()
                    .map(|p| SharedString::from(self.sanitize(p))),
                process_count: usage.process_count,
                cpu_percent: usage.cpu_percent,
                rss_bytes: usage.rss_bytes,
                active: active_pane == Some(usage.pane_id),
                pinned_protected: self.is_pane_pinned_single_tab(usage.pane_id),
            });
        }

        // Also include any live workspace panes not yet sampled by the monitor.
        for project in self.workspace.projects() {
            for tab in &project.tabs {
                for pane_id in tab.root.pane_ids() {
                    if !seen.insert(pane_id) {
                        continue;
                    }
                    let status = self.effective_pane_status(pane_id);
                    rows.push(MonitorModalPaneRow {
                        pane_id,
                        title: SharedString::from(self.pane_display_title(pane_id)),
                        badge: self.pane_badge(pane_id),
                        cursor_state: pane_status_to_cursor_state(status),
                        foreground_process: None,
                        process_count: 0,
                        cpu_percent: 0.0,
                        rss_bytes: 0,
                        active: active_pane == Some(pane_id),
                        pinned_protected: self.is_pane_pinned_single_tab(pane_id),
                    });
                }
            }
        }

        MonitorModalModel {
            open_generation: self.monitor_modal_generation,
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
                        this.set_sidebar_open(true);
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
                        if this.workspace.set_project_color(project_id, color).is_ok() {
                            this.schedule_ui_state_save();
                        }
                        if let Some(menu) = this.context_menu.as_mut()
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
                        this.action_new_tab_in_project(project_id, cx);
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
                        this.action_toggle_pin_tab(tab_id);
                        cx.notify();
                    });
                })
            },
            on_split_tab_right: {
                let view = view.clone();
                Rc::new(move |project_id, tab_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        let _ = this.workspace.select_tab(project_id, tab_id);
                        this.reconcile_agent_composer_target();
                        this.action_split(SplitAxis::Horizontal, cx);
                        cx.notify();
                    });
                })
            },
            on_split_tab_down: {
                let view = view.clone();
                Rc::new(move |project_id, tab_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        let _ = this.workspace.select_tab(project_id, tab_id);
                        this.reconcile_agent_composer_target();
                        this.action_split(SplitAxis::Vertical, cx);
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
                        this.action_split_pane(pane_id, SplitAxis::Horizontal, cx);
                        cx.notify();
                    });
                })
            },
            on_split_pane_down: {
                let view = view.clone();
                Rc::new(move |pane_id, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_context_menu(window, cx);
                        this.action_split_pane(pane_id, SplitAxis::Vertical, cx);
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
                        if !this.is_pane_pinned_single_tab(pane_id) {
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
                            this.resume_or_go(pane_id, window, cx);
                        });
                    })
                },
                on_resume_all: {
                    let view = view.clone();
                    Rc::new(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_context_menu(window, cx);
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
                        this.daemon
                            .refresh_control_plane(this.control_plane.timeline_filter_pane);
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
            on_return_to_terminal: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.set_surface_mode(SurfaceMode::Terminal, window, cx);
                        cx.notify();
                    });
                })
            },
            on_set_timeline_filter: {
                let view = view.clone();
                Rc::new(move |pane_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.set_timeline_filter(pane_id);
                        cx.notify();
                    });
                })
            },
            on_toggle_pane_filter: {
                let view = view.clone();
                Rc::new(move |pane_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.toggle_timeline_filter_pane(pane_id);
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
                        this.resolve_ask_decision(&ask_id, ApprovalDecision::Approve);
                        cx.notify();
                    });
                })
            },
            on_deny_ask: {
                let view = view.clone();
                Rc::new(move |ask_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.resolve_ask_decision(&ask_id, ApprovalDecision::Deny);
                        cx.notify();
                    });
                })
            },
            on_toggle_inspect_ask: {
                let view = view.clone();
                Rc::new(move |ask_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.toggle_agent_view_inspect_ask(&ask_id);
                        cx.notify();
                    });
                })
            },
            on_dismiss_feedback: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.control_plane.asks_hub.clear_feedback();
                        cx.notify();
                    });
                })
            },
            on_toggle_timeline_event: {
                let view = view.clone();
                Rc::new(move |event_id, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.blur_agent_composer();
                        this.toggle_timeline_event_expanded(&event_id);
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
                        this.agent_offline_peers_expanded = !this.agent_offline_peers_expanded;
                        cx.notify();
                    });
                })
            },
            on_press_peer: {
                let view = view.clone();
                Rc::new(move |action, _, cx| {
                    let _ = view.update(cx, |this, _| this.peer_press = Some(action));
                })
            },
            on_click_peer: {
                let view = view.clone();
                Rc::new(move |action, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        // A row that changed between press and release does nothing.
                        if this.peer_press.take() == Some(action) {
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
                        let age = Some(this.forget_age.age);
                        this.ask_forget_peers(&keys, age, window, cx);
                        cx.notify();
                    });
                })
            },
            on_dismiss_peer_report: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.peer_forget.report = None;
                        this.peer_forget.leaving = None;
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
        self.sync_hook_pane_labels();
        self.sync_exact_command();
        self.sync_resume_commands();
        // Safety net: if a drag ended outside any drop target (or outside the window), clean up
        // the ghost placeholder immediately on the very next frame and persist any live reorder.
        if self.live_drag.is_some() && !cx.has_active_drag() {
            self.finish_live_drag_from_render(window, cx);
        }

        let is_fullscreen = window.is_fullscreen() || window.is_simple_fullscreen();
        if is_fullscreen != self.was_fullscreen {
            self.was_fullscreen = is_fullscreen;
            if cfg!(target_os = "macos") {
                self.daemon.begin_fullscreen_resize_settle();
            }
            if self.context_menu.take().is_some() {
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
            && let Some(panel) = self.panels.dragged()
            && self.panels.finish()
        {
            self.save_panel_width(panel);
        }

        let mut theme = cx.global::<TermothTheme>().clone();
        let view = cx.entity().downgrade();
        let viewport_size = window.viewport_size();
        let window_width = f32::from(viewport_size.width);
        // Everything laid out from the sidebar width follows the chosen one.
        theme.geometry.sidebar_width = px(self.panels.widths.shown(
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
                        if this.panels.reset(panel) {
                            this.save_panel_width(panel);
                            cx.notify();
                        }
                    });
                })
            },
            grab: Rc::clone(&self.panels.grab),
        };

        let dragging_workspace = match self.live_drag.as_ref().map(|d| d.kind) {
            Some(LiveDragKind::Workspace(pid)) => Some(pid),
            _ => None,
        };
        let dragging_tab = match self.live_drag.as_ref().map(|d| d.kind) {
            Some(LiveDragKind::Tab(tab_id)) => Some(tab_id),
            _ => None,
        };
        let dragging_pane = match self.live_drag.as_ref().map(|d| d.kind) {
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
        let titlebar_state = self.build_titlebar_state(is_fullscreen, window_width);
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
                        if !matches!(this.control_plane.surface_mode, SurfaceMode::AgentView) {
                            this.action_split(SplitAxis::Horizontal, cx);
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
                        if !matches!(this.control_plane.surface_mode, SurfaceMode::AgentView) {
                            this.action_split(SplitAxis::Vertical, cx);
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
                        if this.palette.open {
                            this.palette.close();
                        } else {
                            this.close_transient_overlays(cx);
                            this.palette.open_fresh();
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
            if self.has_overlay() {
                self.forget_sidebar_clicks();
            }
            // Drags snap the accordions so drop-target geometry never moves under the pointer.
            let animate_accordion = !theme.source.reduced_motion && self.live_drag.is_none();
            self.sync_section_motion(animate_accordion);
            let sidebar_projects = self.build_sidebar_items();
            let sidebar_actions = SidebarActions {
                on_toggle_collapse_project: {
                    let view = view.clone();
                    Rc::new(move |project_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.click_workspace_header(project_id, window, cx);
                        });
                    })
                },
                clicks: Rc::clone(&self.sidebar_clicks),
                on_press: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, _| {
                            this.pressed_while_moving = this.is_accordion_animating();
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
                            if let Some(proj) = this
                                .workspace
                                .projects()
                                .iter()
                                .find(|p| p.id == project_id)
                            {
                                let current_color = proj.color;
                                let active = this.workspace.active_project_id() == Some(project_id);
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
                                if this.hovered_sidebar_project != Some(project_id) {
                                    this.hovered_sidebar_project = Some(project_id);
                                    cx.notify();
                                }
                            } else if this.hovered_sidebar_project == Some(project_id) {
                                this.hovered_sidebar_project = None;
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
                            if matches!(this.control_plane.surface_mode, SurfaceMode::AgentView) {
                                this.leave_agent_view_surface();
                            }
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
                            this.action_toggle_pin_tab(tab_id);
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
                                .workspace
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
                                if this.hovered_sidebar_tab != Some(tab_id) {
                                    this.hovered_sidebar_tab = Some(tab_id);
                                    cx.notify();
                                }
                            } else if this.hovered_sidebar_tab == Some(tab_id) {
                                this.hovered_sidebar_tab = None;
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
                            if matches!(this.control_plane.surface_mode, SurfaceMode::AgentView) {
                                this.leave_agent_view_surface();
                            }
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
                                .workspace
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
                            this.action_new_tab_in_project(project_id, cx);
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
                list_scroll: self.sidebar_scroll.clone(),
                on_scroll_list: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, _| this.sidebar_reveal = None);
                    })
                },
                on_new_workspace: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.dismiss_inline_rename_if_active(window, cx);
                            this.action_new_workspace(cx);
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
                            this.action_quick_terminal(cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_dismiss_rename: Rc::clone(&on_dismiss_rename),
            };
            self.reveal_sidebar_row(&theme, &sidebar_projects, window);
            render_sidebar(
                &theme,
                &sidebar_projects,
                self.inline_rename.as_ref(),
                dragging_workspace,
                dragging_tab,
                animate_accordion,
                &sidebar_actions,
            )
        };

        // Gone, or on screen: nothing left to point at.
        let on_screen = matches!(self.control_plane.surface_mode, SurfaceMode::Terminal)
            .then(|| self.workspace.active_pane())
            .flatten();
        let workspace = &self.workspace;
        self.resumed_behind
            .take_if(|pane| on_screen == Some(*pane) || !workspace.contains_pane(*pane));

        // Footer wiring.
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
                        if let Some(pane_id) = this.resumed_behind {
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
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.notices = FooterNotices::default();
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
                        this.request_reconnect();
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
        let canvas_element = if matches!(self.control_plane.surface_mode, SurfaceMode::AgentView) {
            let sidebar_occupied = if self.sidebar_open {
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
            let agent_model = self.build_agent_view_model();
            let roster_border = PanelBorder {
                panel: Panel::AgentRoster,
                width: self.panels.widths.shown(
                    Panel::AgentRoster,
                    AGENT_ROSTER_WIDTH_PX,
                    agent_content_w,
                ),
                dragged: self.panels.dragged() == Some(Panel::AgentRoster),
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
                &self.agent_roster_scroll_handle,
                &self.agent_stream_scroll_handle,
                &roster_border,
                &agent_actions,
            )
        } else if let Some(active_tab) = self.workspace.active_tab()
            && let Some(project) = self
                .workspace
                .projects()
                .iter()
                .find(|project| project.tabs.iter().any(|tab| tab.id == active_tab.id))
        {
            let active_tab_id = active_tab.id;
            let split_root = active_tab.root.clone();
            let active_pane = active_tab.active_pane;
            let zoomed_pane = active_tab.zoomed_pane;
            let split_pane_count = split_root.pane_count();
            let pane_headers = self.build_pane_headers(active_tab, project);

            let on_resize: SplitResizeCallback = {
                let view = view.clone();
                Rc::new(move |path, ratio, _, cx| {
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
                            if matches!(this.control_plane.surface_mode, SurfaceMode::AgentView) {
                                this.leave_agent_view_surface();
                            }
                            let prev_pane = this.workspace.active_pane();
                            let _ = this.workspace.select_pane(pane_id);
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
                            this.action_split_pane(pane_id, axis, cx);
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
                            if !this.is_pane_pinned_single_tab(pane_id) {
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
                            this.live_drag = None;
                            this.last_drag_end = Some(Instant::now());
                            if this.workspace.swap_panes(tab_id, pane_a, pane_b).is_ok() {
                                this.schedule_ui_state_save();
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
                                .workspace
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

            let panes = &self.panes;
            let pane_theme = theme.clone();
            let render_pane = |pane_id: PaneId,
                               is_focused: bool,
                               span: PaneSpan,
                               _window: &mut Window,
                               cx: &mut App|
             -> AnyElement {
                if let Some(entry) = panes.get(&pane_id) {
                    // The find bar keeps the focus, not the mouse of the active pane.
                    let active_under_find =
                        is_focused && self.find_bar.open && self.inline_rename.is_none();
                    entry.canvas.update(cx, |canvas, _| {
                        canvas.set_active_under_find(active_under_find);
                    });
                }
                let canvas = path_drop::target(
                    pane_id,
                    view.clone(),
                    render_pane_canvas(
                        pane_id,
                        panes.get(&pane_id).map(|entry| entry.canvas.clone()),
                        &pane_theme,
                    ),
                );
                if !(is_focused && self.find_bar.open) {
                    return canvas;
                }
                let (chosen, height) = panes.get(&pane_id).map_or((None, px(0.0)), |entry| {
                    entry.canvas.read(cx).chosen_match_area()
                });
                let can_jump = panes
                    .get(&pane_id)
                    .is_some_and(|entry| !entry.canvas.read(cx).viewport().alt_screen());
                let place = FindPlace {
                    left: span.left,
                    width: span.width,
                    height: height.as_f32(),
                    at_bottom: span.at_bottom,
                    can_jump,
                    chosen,
                    over_neighbours: !self.has_overlay(),
                    hold: self.find_search.awaits_answer(),
                };
                div()
                    .relative()
                    .size_full()
                    .child(canvas)
                    .child(render_find_bar(
                        &pane_theme,
                        &self.find_bar,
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
                    - if self.sidebar_open {
                        f32::from(theme.geometry.sidebar_width)
                    } else {
                        0.0
                    })
                .max(0.0),
                pane_headers: &pane_headers,
                inline_rename: self.inline_rename.as_ref(),
                dragging_pane,
                theme: &theme,
                on_resize: &on_resize,
                pane_actions: &pane_actions,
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

        // With no terminal to hold it, the bar that takes the keys still shows.
        if self.find_bar.open
            && matches!(self.control_plane.surface_mode, SurfaceMode::Terminal)
            && self.workspace.active_pane().is_none()
        {
            let sidebar = if self.sidebar_open {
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
                &self.find_bar,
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
        let sidebar_target = if self.sidebar_open { 1.0_f32 } else { 0.0_f32 };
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
            dragged: self.panels.dragged() == Some(Panel::Sidebar),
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
        if self.sidebar_open {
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
                            this.keyless_pane = None;
                            // The second click of a double-click is part of the first.
                            if event.click_count <= 1 {
                                this.presses = this.presses.wrapping_add(1);
                                this.swallow_repeat_clicks = false;
                            } else if this.swallow_repeat_clicks {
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
                                this.presses = this.presses.wrapping_add(1);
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
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.dismiss_inline_rename_if_active(window, cx);
                    if this.blur_agent_composer() {
                        cx.notify();
                    }
                    if !window.default_prevented()
                        && !this.has_modal_or_inline_focus()
                        && matches!(this.control_plane.surface_mode, SurfaceMode::Terminal)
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
                        && matches!(this.control_plane.surface_mode, SurfaceMode::Terminal)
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
                this.enter_repeat_guard.released(key);
                this.arrow_down.released(key);
            }))
            // The card and hand of a link follow the modifier, also over a pane without focus.
            .on_modifiers_changed(
                cx.listener(|this, event: &ModifiersChangedEvent, window, cx| {
                    // The release of a key let go while `Cmd` was down never comes.
                    if this.command_down && !event.modifiers.platform {
                        this.enter_repeat_guard.release_may_be_lost(Instant::now());
                        this.arrow_down.release_may_be_lost(Instant::now());
                    }
                    this.command_down = event.modifiers.platform;
                    for pane in this.panes.values() {
                        pane.canvas.update(cx, |canvas, cx| {
                            canvas.modifiers_changed(event.modifiers, window, cx);
                        });
                    }
                }),
            )
            .capture_any_mouse_down(cx.listener(|this, _, _, _| {
                this.enter_repeat_guard.clicked();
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
        root = root.children(self.render_mthop_notice(&theme, window, view.clone()));

        // Opaque floating System & Termoth Monitor modal (zero backdrop blur).
        if self.monitor_modal_open {
            let modal_model = self.build_monitor_modal_model();
            let modal_actions = MonitorModalActions {
                on_dismiss: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.monitor_modal_open = false;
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
                            let prev_pane = this.workspace.active_pane();
                            this.swallow_repeat_clicks = true;
                            this.monitor_modal_open = false;
                            if matches!(this.control_plane.surface_mode, SurfaceMode::AgentView) {
                                this.leave_agent_view_surface();
                            }
                            let _ = this.workspace.select_pane(pane_id);
                            this.evict_hidden_tab_images(Some(window), cx);
                            this.resync_visible_kitty_images(cx);
                            this.sync_find_after_pane_switch(prev_pane, cx);
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_close_pane: {
                    let view = view.clone();
                    Rc::new(move |pane_id, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            if !this.is_pane_pinned_single_tab(pane_id) {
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
        if self.control_plane.asks_hub.open {
            let asks_model = self.build_asks_hub_model();
            let asks_actions = AsksHubActions {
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
                            this.daemon
                                .refresh_control_plane(this.control_plane.timeline_filter_pane);
                            this.check_dismiss_support(cx);
                            cx.notify();
                        });
                    })
                },
                on_dismiss_feedback: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.control_plane.asks_hub.clear_feedback();
                            cx.notify();
                        });
                    })
                },
                on_select_ask: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.act_on_ask(&ask_id);
                            if this.control_plane.select_ask(&ask_id) {
                                cx.notify();
                            }
                        });
                    })
                },
                on_approve: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.resolve_ask_decision(&ask_id, ApprovalDecision::Approve);
                            cx.notify();
                        });
                    })
                },
                on_deny: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.resolve_ask_decision(&ask_id, ApprovalDecision::Deny);
                            cx.notify();
                        });
                    })
                },
                on_toggle_inspect: {
                    let view = view.clone();
                    Rc::new(move |ask_id, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.act_on_ask(&ask_id);
                            this.control_plane.toggle_inspect_ask(&ask_id);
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
                            this.begin_deny_reason(ask_id);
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
                            this.ask_dismiss_questions(Some(&ask_id));
                            cx.notify();
                        });
                    })
                },
                on_dismiss_old_questions: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.ask_dismiss_questions(None);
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
            root = root.child(render_asks_hub(
                &theme,
                &asks_model,
                viewport_size,
                &self.asks_hub_scroll_handle,
                &asks_actions,
            ));
            self.see_mthop_rows(window);
        }
        self.wake_for_mthop_notice(cx);

        // Opaque `Cmd+,` / `Ctrl+Shift+,` Settings & Tools sheet (zero backdrop blur).
        if self.control_plane.settings_open {
            let settings_model = self.build_settings_sheet_model(cx);
            let settings_actions = SettingsSheetActions {
                on_dismiss: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.close_settings(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_select_section: {
                    let view = view.clone();
                    Rc::new(move |section, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.select_settings_section(section, cx);
                            cx.notify();
                        });
                    })
                },
                on_attention: {
                    let view = view.clone();
                    Rc::new(move |command, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.run_attention_command(command, cx);
                        });
                    })
                },
                on_daemon_settings_command: {
                    let view = view.clone();
                    Rc::new(move |command, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.run_daemon_settings_command(command, cx);
                        });
                    })
                },
                on_new_terminal_command: {
                    let view = view.clone();
                    Rc::new(move |command, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.run_new_terminal_command(command, cx);
                        });
                    })
                },
                on_font_command: {
                    let view = view.clone();
                    Rc::new(move |command, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.run_font_command(command, cx);
                            cx.notify();
                        });
                    })
                },
                on_select_forget_age: {
                    let view = view.clone();
                    Rc::new(move |age, _, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.choose_forget_age(age);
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
                on_toggle_surface_mode: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.close_settings(window, cx);
                            this.toggle_surface_mode(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_open_monitor: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.toggle_monitor_modal(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_copy_hook_command: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.copy_command(TERMOTH_HOOK_SETUP_COMMAND, cx);
                            cx.notify();
                        });
                    })
                },
                on_refresh_hooks: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.daemon
                                .list_hook_events(Some(DEFAULT_HOOK_EVENTS_LIMIT));
                            cx.notify();
                        });
                    })
                },
                on_open_inspector: {
                    let view = view.clone();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.open_hook_inspector(window, cx);
                            cx.notify();
                        });
                    })
                },
                on_copy_details: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let daemon = about::daemon_report(
                                &this.daemon_state,
                                this.daemon_embedded,
                                &this.daemon_build,
                            );
                            this.copy_text(about::copy_details(&daemon), about::DETAILS_COPIED, cx);
                            cx.notify();
                        });
                    })
                },
                on_open_link: Rc::new(|url, _, cx| cx.open_url(url)),
                on_toggle_update_checks: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.toggle_update_checks(cx);
                            cx.notify();
                        });
                    })
                },
                on_check_updates: {
                    let view = view.clone();
                    Rc::new(move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.check_for_updates(true, cx);
                            cx.notify();
                        });
                    })
                },
            };
            root = root.child(render_settings_sheet(
                &theme,
                &settings_model,
                viewport_size,
                &settings_actions,
            ));
        }

        if self.control_plane.inspector_open {
            let model = HookInspectorModel {
                state: &self.hook_inspector,
                status: HistoryStatus {
                    connected: self.control_plane.active_connection_generation().is_some(),
                    loaded: self.control_plane.hook_events_loaded,
                    load_failed: self.control_plane.hook_events_failed,
                    full_pending: self.control_plane.hook_full_pending,
                    cut: self.control_plane.hook_cut,
                    older_daemon: self.control_plane.hook_events_loaded
                        && self.control_plane.hook_instance.is_none(),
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
        root = root.children(self.render_quota(&theme, viewport_size, view.clone()));

        root = root.children(self.render_paste_warning(&theme, view.clone()));

        if let Some(dialog) = &self.daemon_restart_dialog {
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
                &self.confirmation_scroll,
                &restart_actions,
            ));
        }

        if let Some(dialog) = &self.peer_forget.dialog {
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
                &self.confirmation_scroll,
                &forget_actions,
                choice,
            ));
        }

        root = root.children(self.render_dismiss_confirmation(&theme, view.clone()));
        root = root.children(self.render_app_restart(&theme, view.clone()));
        root = root.children(self.render_workspace_close(&theme, view.clone()));

        // Opaque `Cmd/Ctrl+Shift+P` Command Palette overlay (zero backdrop blur).
        if self.palette.open {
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
                            this.palette.close();
                            this.sync_focus(window, cx);
                            cx.notify();
                        });
                    })
                },
            };
            root = root.child(render_palette(&theme, &self.palette, &palette_actions));
        }

        // Opaque floating context menu popover for workspaces, tabs, and panes (zero blur).
        if let Some(menu_state) = self.context_menu.as_ref() {
            let menu_actions = self.build_context_menu_actions(view);
            let offer = match menu_state.kind {
                ContextMenuKind::Pane { pane_id, .. } => {
                    self.resume_header(pane_id, &self.resumable_panes())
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

const NOT_CONNECTED_NOTICE: &str = "Not connected to the daemon. Reconnect, then try again.";
const STILL_RESUMING: &str = "Still resuming: the tab appears when the daemon answers";

/// What becomes of the composer draft's terminal after the terminals or the selection changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DraftTarget {
    /// `None` is a draft without a terminal, which no pane closing can discard.
    Pinned(Option<PaneId>),
    /// The person moved to another terminal.
    Discard,
}

/// `lives` says whether the pinned terminal is still there.
fn draft_target(pinned: Option<PaneId>, resolved: Option<PaneId>, lives: bool) -> DraftTarget {
    match pinned.filter(|_| lives) {
        Some(target) if resolved != Some(target) => DraftTarget::Discard,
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
    fn footer_errors_stay_until_dismissed_while_the_missing_daemon_does_not() {
        let failed = |text: &str| super::DaemonNotice {
            text: text.to_owned(),
            important: false,
        };
        let mut notices = super::FooterNotices {
            resume: Some("refused".to_owned()),
            offline: true,
            ..super::FooterNotices::default()
        };
        notices.daemon_failed(failed("spawn failed"));
        notices.connected();
        assert_eq!(notices.text().as_deref(), Some("refused · spawn failed"));
        // A later error takes the daemon's slot, never the resume's.
        notices.daemon_failed(failed("split failed"));
        assert_eq!(notices.text().as_deref(), Some("refused · split failed"));
    }

    #[test]
    fn a_composer_draft_is_discarded_only_when_the_person_moves_away()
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
                DraftTarget::Discard,
            ),
        ] {
            assert_eq!(got, want, "{case}");
        }
        Ok(())
    }
}
