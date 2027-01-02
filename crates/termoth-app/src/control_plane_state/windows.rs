//! What each window shows of the shared control plane, for what the process does once for all of
//! them: how often it is read, which timeline is held and how much hook history.

use termoth_protocol::PaneId;

use super::ControlPlaneState;
use crate::app_model::WindowKey;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct WindowShows {
    /// A surface that wants the faster refresh is open in it.
    active: bool,
    /// Its Hook Inspector, which shows the whole history, is open.
    inspector: bool,
    /// Its timeline filter.
    pub(super) timeline: Option<PaneId>,
    /// It is not on screen.
    hidden: bool,
}

impl ControlPlaneState {
    fn window(&mut self, key: WindowKey) -> &mut WindowShows {
        self.windows.entry(key).or_default()
    }

    /// Returns whether another timeline is to be listed, as after each change below that does.
    #[must_use]
    pub fn window_opened(&mut self, key: WindowKey) -> bool {
        self.window(key);
        self.retarget_timeline()
    }

    /// Forgets a window that closed. `false` when none is left, and nothing is to follow.
    #[must_use]
    pub fn window_closed(&mut self, key: WindowKey) -> bool {
        self.windows.remove(&key);
        // The result of what it answered is then shown by the others.
        self.answered.retain(|&(_, window)| window != key);
        !self.windows.is_empty()
    }

    /// Returns whether any window wants the faster refresh.
    #[must_use]
    pub fn set_window_active(&mut self, key: WindowKey, active: bool) -> bool {
        self.window(key).active = active;
        self.any_window_active()
    }

    #[must_use]
    pub fn any_window_active(&self) -> bool {
        self.windows.values().any(|window| window.active)
    }

    /// One window's poll tick. Only the first window's counts for the process: it gets whether
    /// every window is off screen.
    pub fn poll_tick(&mut self, key: WindowKey, hidden: bool) -> Option<bool> {
        self.window(key).hidden = hidden;
        (self.windows.keys().next() == Some(&key))
            .then(|| self.windows.values().all(|window| window.hidden))
    }

    pub fn inspector_opened(&mut self, key: WindowKey) {
        self.window(key).inspector = true;
        self.open_hook_history();
    }

    /// Returns whether the history went back to its latest events.
    pub fn inspector_closed(&mut self, key: WindowKey) -> bool {
        self.window(key).inspector = false;
        self.release_unshown_history()
    }

    /// Trims the hook history once no window shows it.
    pub fn release_unshown_history(&mut self) -> bool {
        let unshown = !self.windows.values().any(|window| window.inspector);
        if unshown {
            self.release_hook_history();
        }
        unshown
    }

    /// The terminal the held timeline is of; `None` for the whole one.
    #[must_use]
    pub const fn timeline_pane(&self) -> Option<PaneId> {
        self.timeline_pane
    }

    pub(super) fn set_window_timeline(&mut self, key: WindowKey, pane: Option<PaneId>) {
        self.window(key).timeline = pane;
        self.retarget_timeline();
    }

    /// Whether the rows held are the list now wanted, so that their number and absence are
    /// known.
    #[must_use]
    pub fn timeline_settled(&self) -> bool {
        self.timeline_listed == Some(self.timeline_pane)
    }

    /// Lists the timeline of one terminal's page, or of the window's filter again. The rows held
    /// stay until the new list is in: the page draws only its terminal's. Returns whether to list.
    #[must_use]
    pub fn scope_window_timeline(&mut self, key: WindowKey, pane: Option<PaneId>) -> bool {
        self.window(key).timeline = pane;
        let wanted = self.wanted_timeline();
        std::mem::replace(&mut self.timeline_pane, wanted) != wanted
    }

    fn wanted_timeline(&self) -> Option<PaneId> {
        let mut filters = self.windows.values().map(|window| window.timeline);
        let first = filters.next().flatten();
        first.filter(|pane| filters.all(|filter| filter == Some(*pane)))
    }

    /// One terminal's timeline is held only while every window filters to it; otherwise the
    /// whole one is, and each window filters its rows.
    // shortcut: a filtered window then sees that terminal's share of the latest 200 events;
    // list one timeline per filter when that is too few.
    pub fn retarget_timeline(&mut self) -> bool {
        let wanted = self.wanted_timeline();
        if wanted == self.timeline_pane {
            return false;
        }
        if self.windows.len() > 1 {
            // The rows stay on screen until the new list is in.
            self.timeline_pane = wanted;
        } else {
            self.set_timeline_pane(wanted);
        }
        true
    }
}
