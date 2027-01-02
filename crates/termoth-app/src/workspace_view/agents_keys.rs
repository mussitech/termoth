//! The pages of Agents: what opens them, by pointer and by keyboard.

use gpui::{App, Keystroke, point, px};
use termoth_protocol::PaneId;

use super::WorkspaceView;
use crate::chrome::agents::{AgentsPage, hides_peer_filter};

impl WorkspaceView {
    /// Opens a page of Agents at its top.
    pub(super) fn show_agents_page(&mut self, page: AgentsPage, cx: &App) {
        if page == self.win.agents_page {
            return;
        }
        self.win.agents_page_from = Some(self.win.agents_page);
        self.win.agents_page = page;
        self.win
            .agent_stream_scroll_handle
            .set_offset(point(px(0.0), px(0.0)));
        if page != AgentsPage::Peers {
            self.win.agent_peer_filter_focused = false;
            self.win.agent_peer_cursor = None;
        }
        if page == AgentsPage::Overview {
            // Cards come onto the screen under a pointer that was aiming at something else.
            self.arm_approval_surface_mount_guard(cx);
        } else {
            self.win.agent_view_expanded_ask_id = None;
        }
    }

    /// A menu that became a rail with no session to list draws no filter, so it keeps no keys.
    pub(super) fn let_go_of_hidden_filter(&mut self, region: f32, cx: &App) {
        let peers = self.shared.read(cx).control_plane.mthop_peers.len();
        if hides_peer_filter(region, peers) {
            self.win.agent_peer_filter_focused = false;
        }
    }

    /// Shows what one terminal did.
    pub(super) fn show_terminal_activity(&mut self, pane_id: PaneId, cx: &mut App) {
        self.set_timeline_filter(Some(pane_id), cx);
        self.show_agents_page(AgentsPage::Activity, cx);
    }

    /// `Tab` and `Shift+Tab` go through the pages while nothing takes the typing. `false` leaves
    /// the key to the window.
    pub(super) fn handle_agents_page_key(&mut self, keystroke: &Keystroke, cx: &App) -> bool {
        let mods = keystroke.modifiers;
        if keystroke.key != "tab"
            || mods.control
            || mods.alt
            || mods.platform
            || self.win.agent_composer_focused
            || self.win.agent_peer_filter_focused
        {
            return false;
        }
        self.show_agents_page(self.win.agents_page.step(mods.shift), cx);
        true
    }
}
