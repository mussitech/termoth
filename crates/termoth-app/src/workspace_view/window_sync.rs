//! Keeps the windows right with each other about the shared control plane: what the process
//! does for all of them, and what one window's action changes in the others.

use gpui::{App, Context, Window};

use super::WorkspaceView;
use super::shared_state::SharedState;
use super::window_effects::leave_connection;
use crate::app_model::{ModelEvent, WindowKey};
use crate::control_plane_state::{DEFAULT_HOOK_EVENTS_LIMIT, DEFAULT_TIMELINE_LIMIT};

impl SharedState {
    pub(super) fn join_window(&mut self, key: WindowKey) {
        if self.control_plane.window_opened(key) {
            self.list_held_timeline();
        }
    }

    /// With the last window gone nothing is read or trimmed for it.
    pub(super) fn leave_window(&mut self, key: WindowKey) {
        if !self.control_plane.window_closed(key) {
            return;
        }
        self.daemon
            .set_control_plane_active(self.control_plane.any_window_active());
        if self.control_plane.holds_full_history() && self.control_plane.release_unshown_history() {
            self.daemon
                .list_hook_events(Some(DEFAULT_HOOK_EVENTS_LIMIT));
        }
        if self.control_plane.retarget_timeline() {
            self.list_held_timeline();
        }
    }

    pub(super) fn list_held_timeline(&self) {
        self.daemon
            .list_timeline(self.control_plane.timeline_pane(), DEFAULT_TIMELINE_LIMIT);
    }
}

impl WorkspaceView {
    /// The faster refresh stays on while any window wants it.
    pub(super) fn sync_control_plane_active(&self, cx: &mut App) {
        let key = self.win.key;
        let active = self.win.control_plane.is_control_plane_active();
        self.shared.update(cx, |shared, _| {
            let any = shared.control_plane.set_window_active(key, active);
            shared.daemon.set_control_plane_active(any);
        });
    }

    pub(super) fn refresh_control_plane(&self, cx: &App) {
        let shared = self.shared.read(cx);
        shared
            .daemon
            .refresh_control_plane(shared.control_plane.timeline_pane());
    }

    /// The other windows hear of it once this update is over, so none is entered inside it.
    pub(super) fn tell_other_windows(&self, event: ModelEvent, cx: &mut App) {
        self.app.model.update(cx, |_, cx| cx.emit(event));
    }

    pub(super) fn tell_asks_changed(&self, before: Vec<String>, cx: &mut App) {
        let from = self.win.key;
        self.tell_other_windows(ModelEvent::Asks { from, before }, cx);
    }

    /// Another window answered, dismissed or dropped an ask: the selection, the open card and
    /// the deny field here go with the list.
    pub(super) fn follow_asks(
        &mut self,
        from: WindowKey,
        before: &[String],
        cx: &mut Context<Self>,
    ) {
        if from == self.win.key {
            return;
        }
        let plane = &self.shared.read(cx).control_plane;
        self.win.control_plane.asks_changed(plane);
        self.win
            .question_dismiss
            .close_stale_dialog(&plane.pending_asks);
        self.prune_agent_view_expanded_ask(cx);
        self.arm_asks_hub_action_guard_if_shifted(Some(before), cx);
        let _ = self.sync_asks_hub_deny_reason_editing(cx);
        cx.notify();
    }

    /// Another window restarted the daemon: what was of that connection goes here too.
    pub(super) fn follow_connection_reset(
        &mut self,
        from: WindowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == self.win.key {
            return;
        }
        leave_connection(
            &mut self.win.control_plane,
            &mut self.win.asks_hub_deny,
            true,
        );
        self.watch_awaited_dialog(|view| view.apply_daemon_build(window, cx));
        self.win.asks_hub_action_guard_until = None;
        self.win.agent_view_expanded_ask_id = None;
        self.blur_agent_composer();
        self.win.expanded_timeline_events.clear();
        self.refresh_hook_inspector_rows(cx);
        cx.notify();
    }
}
