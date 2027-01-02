//! What the process does once for all windows about the shared control plane.

use gpui::App;

use super::WorkspaceView;
use super::shared_state::SharedState;
use crate::app_model::WindowKey;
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
}
