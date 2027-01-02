//! The card that takes the selection after a decision is shown before it can be decided.

use std::time::Instant;

use super::{ASKS_HUB_REORDER_ACTION_GUARD, WorkspaceView};

impl WorkspaceView {
    /// Whether the selection moved to a card the Hub has not drawn yet.
    pub(super) fn followed_ask_unseen(&self) -> bool {
        self.shared.control_plane.asks_hub.open && self.shared.control_plane.asks_hub.followed
    }

    /// As the Hub is drawn: scrolls to the card that took the selection, and starts the guard.
    pub(super) fn show_followed_ask(&mut self) {
        if std::mem::take(&mut self.shared.control_plane.asks_hub.followed) {
            self.scroll_asks_hub_to_selected();
            self.win.asks_hub_action_guard_until =
                Some(Instant::now() + ASKS_HUB_REORDER_ACTION_GUARD);
        }
    }
}
