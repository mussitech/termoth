//! The page of one terminal: which draft of the message box belongs to which terminal, what the
//! page counts, and which terminal's timeline is listed for it.

use std::collections::BTreeMap;

use gpui::{App, Context};
use termoth_protocol::{
    MthopPeerLocation, MthopPeerStatus, PaneId, PendingAskSource, PendingAskSummary,
};

use super::WorkspaceView;
use crate::chrome::agents::{AgentPageCounts, AgentsPage};
use crate::control_plane_state::{SurfaceMode, agent_question_parties};
use crate::mthop_notice::{Asked, Why};

/// Drafts set aside while the box writes to another terminal. Each goes back only to its own.
#[derive(Default)]
pub(super) struct AgentDrafts(BTreeMap<PaneId, String>);

impl AgentDrafts {
    /// Takes the box to `target`: the text written for another terminal is set aside, and what
    /// was set aside for `target` comes back. Text with no terminal is left where it is.
    pub(super) fn move_to(
        &mut self,
        draft: &mut String,
        pin: &mut Option<PaneId>,
        target: Option<PaneId>,
    ) {
        if (pin.is_some() && *pin == target) || (pin.is_none() && !draft.is_empty()) {
            return;
        }
        if let Some(owner) = pin.take()
            && !draft.is_empty()
        {
            self.0.insert(owner, std::mem::take(draft));
        }
        if let Some((target, text)) = target.and_then(|pane| self.0.remove_entry(&pane)) {
            *draft = text;
            *pin = Some(target);
        }
    }

    /// A closed terminal's draft goes with it.
    pub(super) fn forget(&mut self, pane: PaneId) {
        self.0.remove(&pane);
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

impl WorkspaceView {
    /// The terminal whose page is on screen.
    pub(super) fn agent_page_pane(&self, cx: &App) -> Option<PaneId> {
        match self.win.agents_page {
            AgentsPage::Agent(pane)
                if self.win.control_plane.surface_mode == SurfaceMode::AgentView
                    && self.tree(cx).contains_pane(pane) =>
            {
                Some(pane)
            }
            _ => None,
        }
    }

    /// Takes the message box to `target`, which it does not write to until focused again.
    pub(super) fn move_agent_draft(&mut self, target: Option<PaneId>) {
        let win = &mut self.win;
        if win.agent_composer_target != target {
            win.agent_composer_focused = false;
            win.agent_composer_notice = None;
        }
        win.agent_drafts.move_to(
            &mut win.agent_composer_draft,
            &mut win.agent_composer_target,
            target,
        );
    }

    /// Keeps the window in step with the page before it is drawn: a closed terminal has no page,
    /// its page writes to it alone, and its timeline is the one listed.
    pub(super) fn sync_agent_page(&mut self, cx: &mut Context<Self>) {
        if self.win.control_plane.surface_mode == SurfaceMode::Terminal {
            // Leaving Agents discards what was being written.
            self.win.agent_drafts.clear();
        } else if let AgentsPage::Agent(pane) = self.win.agents_page
            && !self.tree(cx).contains_pane(pane)
        {
            self.win.agent_drafts.forget(pane);
            if self.win.agent_composer_target == Some(pane) {
                self.clear_agent_composer();
            }
            self.show_agents_page(AgentsPage::Overview, cx);
        }
        let page = self.agent_page_pane(cx);
        if page.is_some() && self.win.agent_composer_target != page {
            self.move_agent_draft(page);
        }
        if page.is_some() || self.win.agent_page_listed {
            let wanted = page.or(self.win.control_plane.timeline_filter_pane);
            let key = self.win.key;
            let list = self.shared.update(cx, |shared, _| {
                shared.control_plane.scope_window_timeline(key, wanted)
            });
            if list {
                self.shared.read(cx).list_held_timeline();
            }
            self.win.agent_page_listed = page.is_some();
        }
    }

    /// What waits for the person here and elsewhere, for the page of `pane`.
    pub(super) fn agent_page_counts(&self, pane: PaneId, cx: &App) -> AgentPageCounts {
        let shared = self.shared.read(cx);
        let plane = &shared.control_plane;
        let asks_here = plane
            .pending_asks
            .iter()
            .filter(|ask| ask.source != PendingAskSource::MthopMessage && ask.pane_id == Some(pane))
            .count();
        let here = MthopPeerLocation::InPane(pane);
        let sessions: Vec<_> = plane
            .mthop_peers
            .iter()
            .zip(&plane.mthop_places)
            .filter(|(_, place)| place.location == here)
            .map(|(peer, _)| peer)
            .collect();
        let asked_here: Vec<PendingAskSummary> = plane
            .pending_asks
            .iter()
            .filter(|ask| {
                agent_question_parties(ask, &plane.mthop_peers).is_some_and(|(_, asked)| {
                    let mut named = plane.mthop_peers.iter().filter(|peer| peer.name == asked);
                    // Two names that read the same could be either.
                    named.next().is_some()
                        && named.next().is_none()
                        && sessions.iter().any(|peer| peer.name == asked)
                })
            })
            .cloned()
            .collect();
        // shortcut: says of a session what `asked_state` in `mthop_notice.rs` says; share it
        // when that file is free to change.
        let stuck_here = shared.mthop_questions.needing(&asked_here, |ask| {
            let status = agent_question_parties(ask, &plane.mthop_peers)
                .and_then(|(_, asked)| sessions.iter().find(|peer| peer.name == asked))
                .map(|peer| peer.status);
            match status {
                None => Asked::Unknown,
                Some(MthopPeerStatus::Offline) => Asked::Cannot(Why::Closed),
                Some(MthopPeerStatus::Limited) => Asked::Cannot(Why::LimitReached),
                Some(_) if sessions.len() == 1 && shared.pane_waiting(pane).is_some() => {
                    Asked::Cannot(Why::WaitingForYou)
                }
                Some(_) => Asked::CanAnswer,
            }
        });
        AgentPageCounts {
            asks_here,
            stuck_here,
        }
    }
}

#[cfg(test)]
mod tests {
    use termoth_protocol::PaneId;

    use super::AgentDrafts;

    #[test]
    fn a_draft_is_only_ever_for_the_terminal_it_was_written_for() {
        let (first, second) = (PaneId(1), PaneId(2));
        let mut drafts = AgentDrafts::default();
        let (mut draft, mut pin) = ("for the first".to_owned(), Some(first));
        drafts.move_to(&mut draft, &mut pin, Some(second));
        assert_eq!((draft.as_str(), pin), ("", None));
        draft.push_str("for the second");
        pin = Some(second);
        drafts.move_to(&mut draft, &mut pin, Some(first));
        assert_eq!((draft.as_str(), pin), ("for the first", Some(first)));
        // The second closes: what was written for it is gone, not handed on.
        drafts.forget(second);
        drafts.move_to(&mut draft, &mut pin, Some(second));
        assert_eq!((draft.as_str(), pin), ("", None));
    }
}
