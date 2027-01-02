//! The view's side of [`crate::agent_panes`].

use std::collections::HashMap;
use std::time::Instant;

use gpui::{App, AppContext as _, Context, Entity, SharedString, Window};
use termoth_protocol::{
    AgentReport, MthopPeerLocation, MthopPeerStatus, PaneId, PaneStatus, PaneWait,
};
use termoth_ui::layout::{ProjectState, TabState};
use termoth_ui::{SessionBadgeKind, smart_session_title};

use super::WorkspaceView;
use super::shared_state::SharedState;
use crate::agent_panes::{AgentPanes, AgentState, Reported, agent_state};
use crate::chrome::agent_header::{AgentHeader, ClockTick, ElapsedClock};
use crate::control_plane_state::is_ask_resolvable;
use crate::workspace_view::DaemonConnectionState;

#[derive(Debug, Default)]
pub(super) struct AgentBar {
    pub(super) panes: AgentPanes,
    /// One clock for each running turn, by when it began.
    clocks: HashMap<PaneId, (u64, Entity<ElapsedClock>)>,
    /// Shared by the clocks, made with the first.
    tick: Option<Entity<ClockTick>>,
}

impl AgentBar {
    pub(super) fn forget(&mut self, pane_id: PaneId) {
        self.panes.forget(pane_id);
        self.clocks.remove(&pane_id);
    }
}

impl WorkspaceView {
    /// Learns from the latest process sample which terminals run an agent.
    pub(super) fn observe_agents(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.shared.update(cx, |shared, cx| {
            for &pane_id in shared.panes.keys() {
                let usage = self.monitor_state.pane_usage(pane_id);
                shared.agent_bar.panes.observe(
                    pane_id,
                    usage.and_then(|usage| usage.foreground_process.as_deref()),
                    usage.and_then(|usage| usage.agent_started_at_ms),
                    now,
                );
            }
            shared.sync_agent_clocks(cx);
        });
    }

    /// The agent of a terminal that still runs, which is what has a bar.
    pub(super) fn agent_kind(&self, pane_id: PaneId, cx: &App) -> Option<SessionBadgeKind> {
        self.shared.read(cx).agent_kind(pane_id)
    }

    /// The bar of a terminal that runs an agent.
    pub(super) fn agent_header(
        &self,
        pane_id: PaneId,
        tab: &TabState,
        project: &ProjectState,
        cx: &App,
    ) -> Option<AgentHeader> {
        let shared = self.shared.read(cx);
        let kind = self.agent_kind(pane_id, cx)?;
        let state = agent_state(
            self.pane_ask_waiting(pane_id, cx),
            shared.agent_bar.panes.reported(pane_id),
        )
        // The last state heard says nothing once the daemon is gone.
        .filter(|_| matches!(shared.daemon_state, DaemonConnectionState::Connected));
        // A split pane has a title of its own; a lone one is what its tab names.
        let title = || {
            if tab.pane_count() > 1 || self.tree(cx).pane_custom_title(pane_id).is_some() {
                self.pane_display_title(pane_id, cx)
            } else {
                self.tab_display_title(tab, project, cx)
            }
        };
        let name = self.peer_name(pane_id, cx).unwrap_or_else(title);
        Some(AgentHeader {
            name: SharedString::from(name),
            kind,
            state,
            clock: shared
                .agent_bar
                .clocks
                .get(&pane_id)
                .filter(|_| state == Some(AgentState::Working))
                .map(|(_, clock)| clock.clone()),
        })
    }

    /// The `mthop` name of the session in this terminal, cleaned and cut like a title.
    fn peer_name(&self, pane_id: PaneId, cx: &App) -> Option<String> {
        let shared = self.shared.read(cx);
        let peer = shared
            .control_plane
            .mthop_peers
            .iter()
            .zip(&shared.control_plane.mthop_places)
            .filter(|(peer, place)| {
                peer.status != MthopPeerStatus::Offline
                    && place.location == MthopPeerLocation::InPane(pane_id)
            })
            .max_by_key(|(peer, _)| peer.last_used_at_ms)?
            .0;
        let name = smart_session_title(Some(&shared.sanitize(&peer.name)), None, None, "");
        (!name.is_empty()).then_some(name)
    }

    /// Opens Pending Asks on the approval this terminal waits for.
    pub(super) fn open_pane_ask(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ask_id) = self
            .shared
            .read(cx)
            .control_plane
            .pending_asks
            .iter()
            .find(|ask| ask.pane_id == Some(pane_id) && is_ask_resolvable(ask))
            .map(|ask| ask.ask_id.clone())
        else {
            return;
        };
        self.open_asks_hub(window, cx);
        if self.win.control_plane.asks_hub.selected_ask_id.as_deref() != Some(ask_id.as_str()) {
            self.win
                .control_plane
                .select_ask(&self.shared.read(cx).control_plane, &ask_id);
            self.scroll_asks_hub_to_selected(cx);
        }
        cx.notify();
    }
}

impl SharedState {
    /// Takes what the daemon says the agents are doing.
    pub(super) fn apply_agent_reports(
        &mut self,
        reports: &[AgentReport],
        waits: &[PaneWait],
        cx: &mut App,
    ) {
        self.agent_bar.panes.set_reports(reports);
        self.agent_bar.panes.set_waits(waits);
        self.sync_agent_clocks(cx);
    }

    /// Keeps a clock for each terminal shown here whose agent is working, and no other.
    pub(super) fn sync_agent_clocks(&mut self, cx: &mut App) {
        let AgentBar {
            panes,
            clocks,
            tick,
        } = &mut self.agent_bar;
        clocks.retain(|&pane_id, _| {
            self.panes.contains_key(&pane_id)
                && matches!(panes.reported(pane_id), Some(Reported::Working { .. }))
        });
        for &pane_id in self.panes.keys() {
            if let Some(Reported::Working { since_ms }) = panes.reported(pane_id)
                && clocks
                    .get(&pane_id)
                    .is_none_or(|(began, _)| *began != since_ms)
            {
                let tick = tick
                    .get_or_insert_with(|| cx.new(|_| ClockTick::default()))
                    .clone();
                let clock = cx.new(|cx| ElapsedClock::new(since_ms, tick, cx));
                clocks.insert(pane_id, (since_ms, clock));
            }
        }
    }
}

impl SharedState {
    /// The agent of a terminal that still runs, which is what has a bar.
    pub(super) fn agent_kind(&self, pane_id: PaneId) -> Option<SessionBadgeKind> {
        let status = self.panes.get(&pane_id)?.status;
        self.agent_bar
            .panes
            .kind(pane_id)
            .filter(|_| !matches!(status, PaneStatus::Exited { .. }))
    }
}
