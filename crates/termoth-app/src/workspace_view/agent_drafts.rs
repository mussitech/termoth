//! The page of one terminal: which draft of the message box belongs to which terminal, what the
//! page counts, and which terminal's timeline is listed for it.

use std::collections::BTreeMap;

use gpui::{App, Context, point, px};
use termoth_protocol::{PaneId, PendingAskSource, PendingAskSummary};

use super::WorkspaceView;
use crate::chrome::agents::{AgentPageCounts, AgentsPage};
use crate::control_plane_state::SurfaceMode;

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

    /// Drops all that is held by a terminal's id alone: the drafts, the terminal's page and the
    /// row the arrows are on. Another daemon may give the same id to another terminal.
    pub(super) fn drop_terminals(
        &mut self,
        draft: &mut String,
        pin: &mut Option<PaneId>,
        page: &mut AgentsPage,
        cursor: &mut Option<PaneId>,
    ) {
        self.clear();
        draft.clear();
        *pin = None;
        *cursor = None;
        if matches!(page, AgentsPage::Agent(_)) {
            *page = AgentsPage::Overview;
        }
    }

    /// A restarted terminal keeps its draft, its page and the cursor under its new id.
    pub(super) fn replace(
        &mut self,
        pin: &mut Option<PaneId>,
        page: &mut AgentsPage,
        cursor: &mut Option<PaneId>,
        (old, new): (PaneId, PaneId),
    ) {
        if let Some(text) = self.0.remove(&old) {
            self.0.insert(new, text);
        }
        for held in [pin, cursor] {
            if *held == Some(old) {
                *held = Some(new);
            }
        }
        if *page == AgentsPage::Agent(old) {
            *page = AgentsPage::Agent(new);
        }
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

    /// The tree is dropped: its terminals' ids are no longer to be trusted.
    pub(super) fn forget_agent_terminals(&mut self) {
        let win = &mut self.win;
        if matches!(win.agents_page, AgentsPage::Agent(_)) {
            win.agents_page_from = None;
            win.agent_stream_scroll_handle
                .set_offset(point(px(0.0), px(0.0)));
        }
        win.agent_composer_focused = false;
        win.agent_composer_notice = None;
        win.agent_drafts.drop_terminals(
            &mut win.agent_composer_draft,
            &mut win.agent_composer_target,
            &mut win.agents_page,
            &mut win.agent_row_cursor,
        );
    }

    /// Hands what was held for `old` to the terminal that replaces it.
    pub(super) fn replace_agent_terminal(&mut self, old: PaneId, new: PaneId) {
        let win = &mut self.win;
        win.agent_drafts.replace(
            &mut win.agent_composer_target,
            &mut win.agents_page,
            &mut win.agent_row_cursor,
            (old, new),
        );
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
        let asked_here: Vec<PendingAskSummary> = plane
            .pending_asks
            .iter()
            .filter(|ask| self.asked_pane(ask, cx) == Some(pane))
            .cloned()
            .collect();
        let stuck_here = shared
            .mthop_questions
            .needing(&asked_here, |ask| self.asked_state(ask, cx));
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
    use crate::chrome::agents::{AgentsPage, validate_composer_send_target};

    #[test]
    fn another_daemons_terminal_with_the_same_id_gets_nothing() {
        let (same, other) = (PaneId(1), PaneId(2));
        let mut drafts = AgentDrafts::default();
        let (mut draft, mut pin) = ("for the old one".to_owned(), Some(same));
        drafts.move_to(&mut draft, &mut pin, Some(other));
        drafts.move_to(&mut draft, &mut pin, Some(same));
        let (mut page, mut cursor) = (AgentsPage::Agent(same), Some(same));
        drafts.drop_terminals(&mut draft, &mut pin, &mut page, &mut cursor);
        assert_eq!((page, cursor), (AgentsPage::Overview, None));
        assert!(!validate_composer_send_target(pin, Some(same), same, true));
        drafts.move_to(&mut draft, &mut pin, Some(same));
        assert_eq!((draft.as_str(), pin), ("", None));
    }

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
