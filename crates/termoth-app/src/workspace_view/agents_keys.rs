//! The pages of Agents: what opens them, by pointer and by keyboard.

use std::time::Instant;

use gpui::{App, Context, KeyDownEvent, Window, point, px};
use termoth_protocol::PaneId;

use super::{JumpTrigger, WorkspaceView, is_chrome_primary_modifier};
use crate::chrome::agents::{AgentsPage, hides_peer_filter};

impl WorkspaceView {
    /// Opens a page of Agents at its top.
    pub(super) fn show_agents_page(&mut self, page: AgentsPage, cx: &App) {
        if page == self.win.agents_page {
            return;
        }
        let from = self.win.agents_page;
        self.win.agents_page_from = Some(from);
        self.win.agents_page = page;
        if matches!(from, AgentsPage::Agent(_)) || matches!(page, AgentsPage::Agent(_)) {
            // The box writes to the page's terminal, and back where it did on leaving it.
            self.move_agent_draft(None);
            self.move_agent_draft(self.resolve_agent_composer_target_pane(cx));
        }
        self.win
            .agent_stream_scroll_handle
            .set_offset(point(px(0.0), px(0.0)));
        if page != AgentsPage::Peers {
            self.win.agent_peer_filter_focused = false;
            self.win.agent_peer_cursor = None;
        }
        if page != AgentsPage::Overview || matches!(from, AgentsPage::Agent(_)) {
            self.win.agent_view_expanded_ask_id = None;
        }
        if matches!(page, AgentsPage::Overview | AgentsPage::Agent(_)) {
            // Cards come onto the screen under a pointer that was aiming at something else.
            self.arm_approval_surface_mount_guard(cx);
        }
    }

    /// A menu that became a rail with no session to list draws no filter, so it keeps no keys.
    pub(super) fn let_go_of_hidden_filter(&mut self, region: f32, cx: &App) {
        let peers = self.shared.read(cx).control_plane.mthop_peers.len();
        if hides_peer_filter(region, peers) {
            self.win.agent_peer_filter_focused = false;
        }
    }

    /// Opens the page of one terminal.
    pub(super) fn show_terminal_page(&mut self, pane_id: PaneId, cx: &App) {
        if self.tree(cx).contains_pane(pane_id) {
            self.show_agents_page(AgentsPage::Agent(pane_id), cx);
        }
    }

    /// The keys of the pages while nothing takes the typing: `Tab` and `Shift+Tab` go through
    /// them, the arrows and `Enter` open a terminal's page from Overview, and on that page
    /// `Escape` goes back. `false` leaves the key to the window.
    pub(super) fn handle_agents_page_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if self.win.agent_composer_focused || self.win.agent_peer_filter_focused {
            return false;
        }
        let to_terminal = key == "enter" && is_chrome_primary_modifier(&mods);
        if !to_terminal && (mods.control || mods.alt || mods.platform) {
            return false;
        }
        if key == "tab" {
            self.show_agents_page(self.win.agents_page.step(mods.shift), cx);
            return true;
        }
        if mods.shift && !to_terminal {
            return false;
        }
        match self.win.agents_page {
            AgentsPage::Overview => {
                let panes: Vec<PaneId> = self
                    .tree(cx)
                    .projects()
                    .iter()
                    .flat_map(|project| &project.tabs)
                    .flat_map(|tab| tab.root.pane_ids())
                    .collect();
                let cursor = self.win.agent_row_cursor;
                let at = cursor.and_then(|pane| panes.iter().position(|p| *p == pane));
                let last = panes.len().saturating_sub(1);
                let next = match (key, at) {
                    ("down", Some(at)) => (at + 1).min(last),
                    ("up", Some(at)) => at.saturating_sub(1),
                    ("down", None) => 0,
                    ("up", None) => last,
                    ("escape", Some(_)) => {
                        self.win.agent_row_cursor = None;
                        return true;
                    }
                    ("enter", Some(at)) => {
                        let Some(pane) = panes.get(at).copied() else {
                            return false;
                        };
                        if !event.is_held {
                            let now = Instant::now();
                            if to_terminal {
                                self.win.enter_repeat_guard.arm(now);
                                self.jump_to_pane(pane, JumpTrigger::Enter, window, cx);
                            } else {
                                let compositor = cx.compositor_name();
                                self.win
                                    .enter_repeat_guard
                                    .arm_once("enter", now, compositor);
                                self.show_terminal_page(pane, cx);
                            }
                        }
                        return true;
                    }
                    _ => return false,
                };
                let Some(pane) = panes.get(next) else {
                    return false;
                };
                self.win.agent_row_cursor = Some(*pane);
                self.win.agent_row_view.reveal();
                true
            }
            AgentsPage::Agent(pane) => match key {
                "escape" => {
                    if self.win.agent_view_expanded_ask_id.take().is_none() {
                        self.win.agent_row_cursor = Some(pane);
                        self.show_agents_page(AgentsPage::Overview, cx);
                        self.win.agent_row_view.reveal();
                    }
                    true
                }
                "enter" => {
                    if !event.is_held {
                        if to_terminal {
                            self.jump_to_pane(pane, JumpTrigger::Enter, window, cx);
                        } else {
                            self.focus_agent_composer(window, cx);
                        }
                    }
                    true
                }
                _ => false,
            },
            AgentsPage::Activity | AgentsPage::Peers => false,
        }
    }
}
