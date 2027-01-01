//! The view's side of [`crate::attention`].

use gpui::{Context, SharedString, Window};
use termoth_protocol::PaneId;
use termoth_ui::layout::{ProjectId, TabState};

use super::{JumpTrigger, WorkspaceView, unix_now_ms};
use crate::attention::{Waiting, next_waiting, pane_waiting};
use crate::chrome::sidebar::SidebarWaiting;
use crate::control_plane_state::SurfaceMode;

impl WorkspaceView {
    /// Whether and why `pane_id` waits for the person, for any surface that shows it.
    #[must_use]
    pub fn pane_waiting(&self, pane_id: PaneId) -> Option<Waiting> {
        let entry = self.panes.get(&pane_id)?;
        pane_waiting(
            pane_id,
            entry.status,
            &self.control_plane.pending_asks,
            |id| self.control_plane.is_optimistic_approval(id),
            self.waiting_seen_ms.get(&pane_id).copied(),
        )
    }

    /// Records when a pane was seen to start waiting; call only on a live event.
    pub(super) fn note_waiting_started(&mut self, pane_id: PaneId) {
        self.waiting_seen_ms
            .entry(pane_id)
            .or_insert_with(unix_now_ms);
    }

    pub(super) fn forget_ended_wait(&mut self, pane_id: PaneId) {
        if self.pane_waiting(pane_id).is_none() {
            self.waiting_seen_ms.remove(&pane_id);
        }
    }

    pub(super) fn sidebar_waiting(&self, tab: &TabState) -> Option<SidebarWaiting> {
        let waiting = tab
            .root
            .pane_ids()
            .into_iter()
            .filter_map(|pane_id| self.pane_waiting(pane_id))
            .reduce(Waiting::merge)?;
        Some(SidebarWaiting {
            label: waiting.label(),
            age: waiting.age(unix_now_ms()).map(SharedString::from),
        })
    }

    pub(super) fn any_pane_waiting(&self) -> bool {
        self.panes
            .keys()
            .any(|pane_id| self.pane_waiting(*pane_id).is_some())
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
            .workspace
            .projects()
            .iter()
            .filter(|project| project_id.is_none_or(|id| project.id == id))
            .flat_map(|project| project.tabs.iter())
            .flat_map(|tab| tab.root.pane_ids())
            .filter_map(|pane_id| self.pane_waiting(pane_id).map(|waiting| (pane_id, waiting)))
            .collect();
        let current = matches!(self.control_plane.surface_mode, SurfaceMode::Terminal)
            .then(|| self.workspace.active_pane())
            .flatten();
        if let Some(pane_id) = next_waiting(queue, current) {
            self.jump_to_pane(pane_id, trigger, window, cx);
        }
    }
}
