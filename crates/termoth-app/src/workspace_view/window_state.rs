//! What belongs to one window: its focus, overlays and dialogs, drag, panels, scrolls,
//! footer notices and its copy of the choices it shows.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyWindowHandle, FocusHandle, ScrollHandle, SharedString, Subscription, Task};
use termoth_protocol::PaneId;
use termoth_ui::layout::{ProjectId, TabId};

use super::agent_drafts::AgentDrafts;
use super::canvas_binding::CanvasBinding;
use super::deny_field::DenyField;
use super::held_keys::{ArrowDown, EnterRepeatGuard};
use super::mthop_notice::MthopNotice;
use super::new_terminals::NewTerminals;
use super::paste::Pastes;
use super::reduced_motion::Motion;
use super::resume::ResumeView;
use super::settings_screen::SettingsScreen;
use super::terminal_font::TerminalFont;
use super::update_flow::UpdateFlow;
use super::{FooterNotices, LiveDragState, PeerNotice, dismiss, find, quota, workspace_close};
use crate::app_model::WindowKey;
use crate::ask_before_closing::AskBeforeClosing;
use crate::chrome::InlineRenameState;
use crate::chrome::accordion::SectionMotion;
use crate::chrome::agents::{AgentsPage, PeerAction, PeerCursorView, PeerListArea};
use crate::chrome::click_sequence::ClickSequence;
use crate::chrome::context_menu::ContextMenuState;
use crate::chrome::daemon_restart::DaemonRestartDialog;
use crate::chrome::find_bar::FindState;
use crate::chrome::hook_inspector::HookInspectorState;
use crate::chrome::palette::PaletteState;
use crate::chrome::panel_resize::PanelResize;
use crate::chrome::peer_actions::{PeerForget, SavedForgetAge};
use crate::control_plane_state::ControlPlaneView;
use crate::exact_view::ExactViewState;
use crate::state_persist::SavedSwitch;

/// One per window.
pub(super) struct WindowState {
    pub(super) key: WindowKey,
    pub(super) focus_handle: FocusHandle,
    /// Where a click on a notification comes, once the window is drawn.
    pub(super) handle: Option<AnyWindowHandle>,
    /// This window's hold on the terminals it shows.
    pub(super) canvases: HashMap<PaneId, CanvasBinding>,
    pub(super) control_plane: ControlPlaneView,
    pub(super) daemon_restart_dialog: Option<DaemonRestartDialog>,
    pub(super) notices: FooterNotices,
    pub(super) hook_inspector: HookInspectorState,
    /// Hash of the raw pane titles behind the inspector's pane labels.
    pub(super) hook_labels_key: u64,
    pub(super) asks_hub_generation: u64,
    pub(super) asks_hub_deny: DenyField,
    pub(super) asks_hub_scroll_handle: ScrollHandle,
    pub(super) asks_hub_action_guard_until: Option<Instant>,
    pub(super) agent_roster_scroll_handle: ScrollHandle,
    pub(super) agent_stream_scroll_handle: ScrollHandle,
    pub(super) agent_view_expanded_ask_id: Option<String>,
    /// The page of Agents on screen, and the one it was reached from.
    pub(super) agents_page: AgentsPage,
    pub(super) agents_page_from: Option<AgentsPage>,
    /// The unredacted command of the open approval card, held only while it is open.
    pub(super) exact_view: ExactViewState,
    pub(super) expanded_timeline_events: BTreeSet<String>,
    pub(super) agent_composer_focused: bool,
    /// Agent View peer list filter; only its query is used.
    pub(super) agent_peer_filter: FindState,
    pub(super) agent_peer_filter_focused: bool,
    pub(super) agent_offline_peers_expanded: bool,
    /// The peer the arrow keys are on, by the daemon's key.
    pub(super) agent_peer_cursor: Option<u64>,
    pub(super) agent_peer_cursor_view: PeerCursorView,
    pub(super) peer_list_area: PeerListArea,
    /// The text of the open confirmation; new for each one.
    pub(super) confirmation_scroll: ScrollHandle,
    pub(super) resume: ResumeView,
    pub(super) mthop_notice: MthopNotice,
    pub(super) quota: quota::QuotaSheet,
    pub(super) peer_forget: PeerForget,
    pub(super) question_dismiss: dismiss::QuestionDismiss,
    pub(super) workspace_close: Option<workspace_close::CloseDialog>,
    pub(super) workspace_close_check: Option<workspace_close::CloseCheck>,
    /// Set while the peer list header says why a click did not go through.
    pub(super) peer_notice: Option<PeerNotice>,
    /// A resumed pane opened behind the person, until they see it.
    pub(super) resumed_behind: Option<PaneId>,
    /// What the row under the mouse button showed when it went down.
    pub(super) peer_press: Option<PeerAction>,
    /// What the row the arrows are on showed when they got there.
    pub(super) peer_cursor_aim: Option<PeerAction>,
    /// Keys, clicks and wheel moves so far; a double-click counts once.
    pub(super) presses: u64,
    /// A pane shown on a workspace that had no terminal: it gets no keys until the person
    /// clicks, uses a shortcut or goes to it.
    pub(super) keyless_pane: Option<PaneId>,
    /// A press went to a pane: the rest of its click sequence must not reach that terminal.
    pub(super) swallow_repeat_clicks: bool,
    pub(super) enter_repeat_guard: EnterRepeatGuard,
    /// The key that decided an ask, whose repeats must not decide the next one.
    pub(super) decision_key: EnterRepeatGuard,
    pub(super) arrow_down: ArrowDown,
    /// Whether `Cmd` was down at the latest change of the modifiers.
    pub(super) command_down: bool,
    pub(super) sidebar_scroll: ScrollHandle,
    /// A jumped-to pane whose sidebar row still has to scroll into view.
    pub(super) sidebar_reveal: Option<PaneId>,
    pub(super) agent_composer_draft: String,
    /// Drafts of other terminals, set aside while the box writes elsewhere.
    pub(super) agent_drafts: AgentDrafts,
    /// The terminal the arrows are on in Overview, and where its row is drawn.
    pub(super) agent_row_cursor: Option<PaneId>,
    pub(super) agent_row_view: PeerCursorView,
    /// A terminal's page had its timeline listed, so the window's filter is to be listed again.
    pub(super) agent_page_listed: bool,
    pub(super) agent_composer_target: Option<PaneId>,
    pub(super) agent_composer_notice: Option<SharedString>,
    pub(super) settings: SettingsScreen,
    pub(super) copied_command: Option<&'static str>,
    pub(super) _copy_reset_task: Option<Task<()>>,
    pub(super) monitor_modal_open: bool,
    pub(super) monitor_modal_generation: u64,
    pub(super) panels: PanelResize,
    pub(super) forget_age: SavedForgetAge,
    pub(super) reduced_motion: Motion,
    pub(super) ask_before_closing: SavedSwitch<AskBeforeClosing>,
    pub(super) update: UpdateFlow,
    pub(super) hovered_sidebar_project: Option<ProjectId>,
    pub(super) hovered_sidebar_tab: Option<TabId>,
    pub(super) sidebar_open: bool,
    pub(super) was_fullscreen: bool,
    pub(super) palette: PaletteState,
    pub(super) find_bar: FindState,
    pub(super) find_search: find::FindSearch,
    pub(super) inline_rename: Option<InlineRenameState>,
    pub(super) context_menu: Option<ContextMenuState>,
    pub(super) live_drag: Option<LiveDragState>,
    pub(super) last_drag_end: Option<Instant>,
    pub(super) sidebar_clicks: Rc<Cell<ClickSequence>>,
    /// Whether sidebar rows were sliding at the latest press on the sidebar.
    pub(super) pressed_while_moving: bool,
    pub(super) section_motion: HashMap<ProjectId, SectionMotion>,
    /// The Settings row, which moves rows as a section does.
    pub(super) settings_motion: SectionMotion,
    pub(super) terminal_font: TerminalFont,
    pub(super) new_terminals: NewTerminals,
    pub(super) pastes: Pastes,
    /// "Copy on select".
    pub(super) copy_on_select: SavedSwitch,
    pub(super) clipboard_write: SavedSwitch,
    pub(super) _focus_sub: Subscription,
    pub(super) _focus_lost_sub: Subscription,
    pub(super) _window_activation_sub: Subscription,
    pub(super) _exact_view_sub: Subscription,
    pub(super) _app_quit_sub: Subscription,
    pub(super) _pid_poll_task: Task<()>,
}
