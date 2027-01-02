//! The view's side of [`crate::attention`].

use std::collections::HashSet;
use std::time::Instant;

use gpui::{App, Context, SharedString, Window};
use termoth_protocol::{PaneId, PaneStatus};
use termoth_ui::TermothTheme;
use termoth_ui::layout::{ProjectId, TabState};

use super::shared_state::SharedState;
use super::{JumpTrigger, WorkspaceView, unix_now_ms};
use crate::agent_panes::Reported;
use crate::attention::{WaitReason, Waiting, next_waiting, pane_waiting};
use crate::chrome::UNKNOWN_EXIT;
use crate::chrome::sidebar::{SidebarProjectItem, SidebarWaiting, reveal_pane_row};
use crate::control_plane_state::SurfaceMode;

impl WorkspaceView {
    /// [`Self::pane_waiting`], or a wait known only from what the agent reports.
    pub(super) fn pane_needs_you(&self, pane_id: PaneId, cx: &App) -> Option<Waiting> {
        self.shared.read(cx).pane_needs_you(pane_id)
    }

    /// The wait a pending ask makes, leaving out the pane status, which a task inside an agent
    /// changes too.
    pub(super) fn pane_ask_waiting(&self, pane_id: PaneId, cx: &App) -> Option<Waiting> {
        self.shared
            .read(cx)
            .waiting_with_status(pane_id, PaneStatus::Idle)
    }

    /// A terminal the daemon no longer lists after a reconnect has ended, and waits for nobody.
    pub(super) fn drop_dead_pane_status(&mut self, live: &HashSet<PaneId>, cx: &mut Context<Self>) {
        let dead: Vec<PaneId> = self
            .shared
            .read(cx)
            .panes
            .keys()
            .filter(|pane_id| !live.contains(pane_id))
            .copied()
            .collect();
        for pane_id in dead {
            self.shared.update(cx, |shared, _| {
                // An exit already heard keeps its code.
                if let Some(entry) = shared.panes.get_mut(&pane_id)
                    && !matches!(entry.status, PaneStatus::Exited { .. })
                {
                    entry.status = PaneStatus::Exited { code: UNKNOWN_EXIT };
                }
                shared.agent_bar.forget(pane_id);
            });
            self.sync_pane_attention(pane_id, cx);
        }
    }

    pub(super) fn forget_ended_wait(&mut self, pane_id: PaneId, cx: &mut App) {
        if self.shared.read(cx).pane_waiting(pane_id).is_none() {
            self.shared
                .update(cx, |shared, _| shared.waiting_seen_ms.remove(&pane_id));
        }
    }

    pub(super) fn sidebar_waiting(&self, tab: &TabState, cx: &App) -> Option<SidebarWaiting> {
        let queue: Vec<(PaneId, Waiting)> = tab
            .root
            .pane_ids()
            .into_iter()
            .filter_map(|pane_id| {
                self.shared
                    .read(cx)
                    .pane_waiting(pane_id)
                    .map(|waiting| (pane_id, waiting))
            })
            .collect();
        let waiting = queue
            .iter()
            .map(|(_, waiting)| *waiting)
            .reduce(Waiting::merge)?;
        Some(SidebarWaiting {
            pane_id: next_waiting(queue, None)?,
            label: waiting.label(),
            age: waiting.age(unix_now_ms()).map(SharedString::from),
        })
    }

    pub(super) fn any_pane_waiting(&self, cx: &App) -> bool {
        let shared = self.shared.read(cx);
        let mut panes = shared.panes.keys();
        panes.any(|pane_id| shared.pane_waiting(*pane_id).is_some())
    }

    /// Goes to the next waiting pane, of one workspace or of all.
    pub(super) fn go_to_next_waiting(
        &mut self,
        project_id: Option<ProjectId>,
        trigger: JumpTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queue = self
            .tree(cx)
            .projects()
            .iter()
            .filter(|project| project_id.is_none_or(|id| project.id == id))
            .flat_map(|project| project.tabs.iter())
            .flat_map(|tab| tab.root.pane_ids())
            .filter_map(|pane_id| {
                self.pane_needs_you(pane_id, cx)
                    .map(|waiting| (pane_id, waiting))
            })
            .collect();
        // A pane Settings covers is not on screen, so it is not skipped.
        let on_screen = matches!(self.win.control_plane.surface_mode, SurfaceMode::Terminal)
            && !self.win.control_plane.settings_shown;
        let current = on_screen.then(|| self.tree(cx).active_pane()).flatten();
        if let Some(pane_id) = next_waiting(queue, current) {
            self.jump_to_waiting(pane_id, trigger, window, cx);
        }
    }

    /// Goes to a waiting pane and brings its sidebar row into view.
    pub(super) fn jump_to_waiting(
        &mut self,
        pane_id: PaneId,
        trigger: JumpTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.win.sidebar_reveal = self.win.sidebar_open.then_some(pane_id);
        // The keyboard goes to another pane, so the find bar cannot stay open.
        if self.win.find_bar.open && self.tree(cx).active_pane() != Some(pane_id) {
            self.end_find(cx);
        }
        self.jump_to_pane(pane_id, trigger, window, cx);
    }

    /// Scrolls to the row of the last jump, again on each frame while its section still opens.
    pub(super) fn reveal_sidebar_row(
        &mut self,
        theme: &TermothTheme,
        projects: &[SidebarProjectItem],
        window: &mut Window,
    ) {
        let Some(pane_id) = self.win.sidebar_reveal else {
            return;
        };
        let laid_out = reveal_pane_row(theme, projects, pane_id, &self.win.sidebar_scroll);
        let now = Instant::now();
        if !laid_out || self.win.section_motion.values().any(|m| m.is_running(now)) {
            window.request_animation_frame();
        } else {
            self.win.sidebar_reveal = None;
        }
    }
}

impl SharedState {
    /// [`Self::pane_waiting`], or a wait known only from what the agent reports.
    pub(super) fn pane_needs_you(&self, pane_id: PaneId) -> Option<Waiting> {
        self.pane_waiting(pane_id).or_else(|| {
            let reported = self.agent_kind(pane_id).is_some()
                && self.agent_bar.panes.reported(pane_id) == Some(Reported::Waiting);
            reported.then_some(Waiting {
                reason: WaitReason::Attention,
                since_ms: None,
            })
        })
    }

    /// Whether and why `pane_id` waits for the person, for any surface that shows it.
    #[must_use]
    pub(super) fn pane_waiting(&self, pane_id: PaneId) -> Option<Waiting> {
        let status = self.panes.get(&pane_id)?.status;
        self.waiting_with_status(pane_id, status)
    }

    pub(super) fn waiting_with_status(
        &self,
        pane_id: PaneId,
        status: PaneStatus,
    ) -> Option<Waiting> {
        pane_waiting(
            pane_id,
            status,
            &self.control_plane.pending_asks,
            |id| self.control_plane.is_optimistic_approval(id),
            self.waiting_seen_ms.get(&pane_id).copied(),
        )
    }

    /// Records when a pane was seen to start waiting; call only on a live event, for a pane that
    /// was not waiting before it.
    pub(super) fn note_waiting_started(&mut self, pane_id: PaneId) {
        self.waiting_seen_ms.insert(pane_id, unix_now_ms());
    }
}
