//! What Agents is drawn from, and what a press on it does.

use std::fmt;

use gpui::SharedString;
use termoth_protocol::{
    ApprovalLevel, MthopBusState, MthopResumeRequest, PaneId, PendingAskPriority,
    PendingAskSummary, TimelineActor, TimelineDiffOrigin,
};
use termoth_theme::CursorState;
use termoth_ui::SessionBadgeKind;

use super::{AgentPeerItem, AgentsPage, PeerAction, PeerCursorView, PeerListArea};
use crate::chrome::asks_hub::{AsksHubAskItem, AsksHubFeedback};
use crate::chrome::footer::Notice;
use crate::chrome::peer_actions::{ForgetAge, ForgetPlan, ForgetReport};
use crate::chrome::{UiAction, UiCallback};
use crate::control_plane_state::is_ask_resolvable;

/// Filters daemon pending asks down to CAS-resolvable blocking approvals (`P0`/`P1`
/// `HookApproval` entries with both an `approval_id` and a non-zero 32-byte SHA-256 digest)
/// eligible for inline approval cards inside Agent View.
///
/// Read-only `P2` `mthop` messages, `P3` decision files, and zero-digest asks are strictly
/// excluded so inline Approve/Deny controls never mount on non-resolvable items.
#[must_use]
pub fn filter_inline_approvals(asks: &[PendingAskSummary]) -> Vec<&PendingAskSummary> {
    asks.iter().filter(|ask| is_ask_resolvable(ask)).collect()
}
/// Pre-sanitized active session row displayed in the Agent View left roster.
///
/// Free-text fields (`title`, `cwd_basename`) are omitted from [`fmt::Debug`] (printing byte
/// lengths only) so structured logs never leak pane titles or paths.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentSessionItem {
    pub pane_id: PaneId,
    pub title: SharedString,
    pub cwd_basename: SharedString,
    /// The name of the workspace it is in.
    pub workspace: SharedString,
    pub badge: SessionBadgeKind,
    pub cursor_state: CursorState,
    /// Why it waits for the person, in the words of its sidebar row.
    pub waiting: Option<&'static str>,
    pub has_hook_capability: bool,
    pub is_active_pane: bool,
    pub is_timeline_filtered: bool,
}

impl fmt::Debug for AgentSessionItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentSessionItem")
            .field("pane_id", &self.pane_id)
            .field("title_len", &self.title.len())
            .field("cwd_basename_len", &self.cwd_basename.len())
            .field("workspace_len", &self.workspace.len())
            .field("badge", &self.badge)
            .field("cursor_state", &self.cursor_state)
            .field("waiting", &self.waiting)
            .field("has_hook_capability", &self.has_hook_capability)
            .field("is_active_pane", &self.is_active_pane)
            .field("is_timeline_filtered", &self.is_timeline_filtered)
            .finish()
    }
}

/// Pre-sanitized redacted activity timeline row rendered inside the Agent View main stream.
///
/// Identifier and free-text fields (`event_id`, `pane_label`, `kind`, `summary`, `detail`) are
/// omitted from [`fmt::Debug`] (printing byte lengths only) so structured logs never leak
/// activity summaries or details.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentTimelineItem {
    pub event_id: String,
    pub pane_id: Option<PaneId>,
    pub pane_label: Option<SharedString>,
    pub actor: TimelineActor,
    pub kind: SharedString,
    pub summary: SharedString,
    pub detail: SharedString,
    pub diff_origin: Option<TimelineDiffOrigin>,
    pub timestamp_ms: u64,
    pub expanded: bool,
}

impl fmt::Debug for AgentTimelineItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentTimelineItem")
            .field("event_id_len", &self.event_id.len())
            .field("pane_id", &self.pane_id)
            .field("pane_label_len", &self.pane_label.as_deref().map(str::len))
            .field("actor", &self.actor)
            .field("kind_len", &self.kind.len())
            .field("summary_len", &self.summary.len())
            .field("detail_len", &self.detail.len())
            .field("diff_origin", &self.diff_origin)
            .field("timestamp_ms", &self.timestamp_ms)
            .field("expanded", &self.expanded)
            .finish()
    }
}

/// What waits for the person in the terminal whose page is on screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentPageCounts {
    /// Requests of this terminal.
    pub asks_here: usize,
    /// Questions between agents that only the person can unstick, asked to this terminal.
    pub stuck_here: usize,
}

/// Complete pre-sanitized snapshot passed into [`render_agent_view`](super::render_agent_view).
///
/// All free-text labels and the bottom composer draft are omitted from [`fmt::Debug`] (printing
/// byte lengths and item summaries only) so structured logs never leak commands or titles.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentViewModel {
    /// The page on screen, and the one it was reached from.
    pub page: AgentsPage,
    pub page_from: Option<AgentsPage>,
    /// All zero away from a terminal's page.
    pub page_counts: AgentPageCounts,
    /// The terminal the arrows are on in Overview, and where its row is drawn.
    pub row_cursor: Option<PaneId>,
    pub row_view: PeerCursorView,
    /// The approval level the daemon says it is at.
    pub approval_level: Option<ApprovalLevel>,
    pub total_panes: usize,
    pub total_peers: usize,
    pub mthop_bus: Option<MthopBusState>,
    pub mthop_cmd_copied: bool,
    pub total_pending_asks: usize,
    /// The part of [`Self::total_pending_asks`] that is between agents.
    pub agent_questions_count: usize,
    /// The part of [`Self::agent_questions_count`] that only the person can unstick.
    pub questions_need_you: usize,
    pub blocking_asks_count: usize,
    /// Wall clock used to show how long ago each peer was used.
    pub now_ms: u64,
    pub peer_filter: SharedString,
    pub peer_filter_focused: bool,
    pub offline_expanded: bool,
    /// The peer the arrow keys are on.
    pub peer_cursor: Option<u64>,
    /// Said in the section header: why a click did not go through.
    pub peer_notice: Option<Notice>,
    /// The session whose pane is being opened.
    pub resuming: Option<u64>,
    /// Whether closed sessions can be forgotten.
    pub can_forget: bool,
    /// The saved age "Forget N closed" starts at.
    pub forget_age: ForgetAge,
    /// The request to forget that is running.
    pub forgetting: Option<ForgetPlan>,
    /// How the last request to forget ended.
    pub peer_report: Option<ForgetReport>,
    /// A successful report is fading out.
    pub peer_report_fading: bool,
    /// Where the list was last drawn.
    pub peer_list_area: PeerListArea,
    /// A dialog is over the view, so no tooltip shows.
    pub dialog_open: bool,
    /// Accounts with a limit that is low, said on the quota button.
    pub quota_low: usize,
    /// Whether a closed session is offered another account.
    pub offer_account_resume: bool,
    pub cursor_view: PeerCursorView,
    pub highest_ask_priority: Option<PendingAskPriority>,
    pub timeline_filter_pane: Option<PaneId>,
    pub timeline_filter_label: Option<SharedString>,
    pub focused_pane_id: Option<PaneId>,
    pub sessions: Vec<AgentSessionItem>,
    pub peers: Vec<AgentPeerItem>,
    pub inline_approvals: Vec<AsksHubAskItem>,
    pub feedback: Option<AsksHubFeedback>,
    pub timeline: Vec<AgentTimelineItem>,
    /// Whether the list of `timeline` has arrived.
    pub timeline_settled: bool,
    pub composer_target_pane: Option<PaneId>,
    pub composer_target_label: Option<SharedString>,
    pub composer_draft: SharedString,
    pub composer_notice: Option<SharedString>,
    pub composer_focused: bool,
    pub composer_can_send: bool,
    pub redactor_available: bool,
    pub daemon_connected: bool,
}

impl fmt::Debug for AgentViewModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentViewModel")
            .field("page", &self.page)
            .field("total_panes", &self.total_panes)
            .field("total_peers", &self.total_peers)
            .field("total_pending_asks", &self.total_pending_asks)
            .field("blocking_asks_count", &self.blocking_asks_count)
            .field("highest_ask_priority", &self.highest_ask_priority)
            .field("timeline_filter_pane", &self.timeline_filter_pane)
            .field(
                "timeline_filter_label_len",
                &self.timeline_filter_label.as_deref().map(str::len),
            )
            .field("focused_pane_id", &self.focused_pane_id)
            .field("sessions", &self.sessions)
            .field("peers", &self.peers)
            .field("inline_approvals", &self.inline_approvals)
            .field("feedback", &self.feedback)
            .field("timeline", &self.timeline)
            .field("composer_target_pane", &self.composer_target_pane)
            .field(
                "composer_target_label_len",
                &self.composer_target_label.as_deref().map(str::len),
            )
            .field("composer_draft_len", &self.composer_draft.len())
            .field(
                "composer_notice_len",
                &self.composer_notice.as_deref().map(str::len),
            )
            .field("composer_focused", &self.composer_focused)
            .field("composer_can_send", &self.composer_can_send)
            .field("redactor_available", &self.redactor_available)
            .field("daemon_connected", &self.daemon_connected)
            .finish()
    }
}

/// Interactive callbacks wired from Page 2 Agent View back into `WorkspaceView`.
pub struct AgentViewActions {
    pub on_show_page: UiCallback<AgentsPage>,
    pub on_show_approval_level: UiAction,
    /// Shows what one terminal did.
    pub on_show_terminal: UiCallback<PaneId>,
    pub on_refresh: UiAction,
    pub on_copy_mthop_command: UiAction,
    pub on_open_asks_hub: UiAction,
    pub on_set_timeline_filter: UiCallback<Option<PaneId>>,
    pub on_jump_to_pane: UiCallback<PaneId>,
    pub on_approve_ask: UiCallback<String>,
    pub on_deny_ask: UiCallback<String>,
    pub on_toggle_inspect_ask: UiCallback<String>,
    pub on_dismiss_feedback: UiAction,
    pub on_toggle_timeline_event: UiCallback<String>,
    pub on_focus_composer: UiAction,
    pub on_blur_composer: UiAction,
    pub on_send_composer: UiCallback<PaneId>,
    pub on_focus_peer_filter: UiAction,
    pub on_toggle_offline_peers: UiAction,
    /// The mouse went down on a row that showed this.
    pub on_press_peer: UiCallback<PeerAction>,
    /// A click on a row, with what it shows now.
    pub on_click_peer: UiCallback<PeerAction>,
    /// Opens the confirmation for the closed sessions with these keys.
    pub on_ask_forget: UiCallback<Vec<u64>>,
    /// The same for the closed group, where an age picks among them.
    pub on_ask_forget_closed: UiCallback<Vec<u64>>,
    pub on_dismiss_peer_report: UiAction,
    pub on_dismiss_peer_notice: UiAction,
    pub on_open_quota: UiAction,
    /// Opens the choice of account for the closed session a row showed.
    pub on_choose_account: UiCallback<MthopResumeRequest>,
}

impl fmt::Debug for AgentViewActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentViewActions").finish_non_exhaustive()
    }
}

impl AgentViewModel {
    /// The asks that only the person answers: those between agents are not counted.
    #[must_use]
    pub fn asks_for_you(&self) -> usize {
        self.total_pending_asks
            .saturating_sub(self.agent_questions_count)
    }

    /// All that waits for the person: their asks and the questions between agents that are stuck.
    #[must_use]
    pub fn waits_for_you(&self) -> usize {
        self.asks_for_you() + self.questions_need_you
    }
}
