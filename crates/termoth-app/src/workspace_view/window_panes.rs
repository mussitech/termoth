//! Terminals across windows: which window one goes to, and what a window does when one arrives
//! or leaves.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui::{App, Context, Window};
use termoth_protocol::PaneId;
use termoth_ui::layout::WorkspaceTree;

use super::{Selection, WorkspaceView};
use crate::app_model::{ModelEvent, WindowKey};

/// The workspace a window showed, by what outlives its ids.
pub(super) struct Shown {
    name: String,
    root: PathBuf,
    /// A terminal was shown without the keyboard.
    bare: bool,
}

impl WorkspaceView {
    pub(super) fn is_held_elsewhere(&self, pane: PaneId, cx: &App) -> bool {
        let holder = self.app.model.read(cx).windows().holder(pane);
        holder.is_some_and(|key| key != self.win.key)
    }

    /// The window a terminal of `folder` that no window asked for goes to.
    pub(super) fn home_of(&self, folder: &Path, cx: &App) -> WindowKey {
        let home = self.app.model.read(cx).windows().home_of(folder);
        home.unwrap_or(self.win.key)
    }

    /// Has the window that holds `pane` show it, when that is another one. `true` then.
    pub(super) fn show_where_held(&self, pane: PaneId, cx: &mut Context<Self>) -> bool {
        let holder = self.app.model.read(cx).windows().holder(pane);
        let Some(window) = holder.filter(|key| *key != self.win.key) else {
            return false;
        };
        self.tell_other_windows(ModelEvent::Show { window, pane }, cx);
        true
    }

    /// Takes a terminal out of any other window, for the one that asked for it.
    pub(super) fn take_from_other_windows(&self, pane: PaneId, cx: &mut Context<Self>) {
        let holder = self.app.model.read(cx).windows().holder(pane);
        let Some(other) = holder.filter(|key| *key != self.win.key) else {
            return;
        };
        let was_active = self.tree_of(other, cx).active_pane() == Some(pane);
        let _ = self.edit_tree_of(other, cx, |tree| tree.close_pane(pane));
        // What is typed there next was meant for the one that left, not for its neighbour.
        let placed = ModelEvent::Placed {
            window: other,
            keyless: self.tree_of(other, cx).active_pane().filter(|_| was_active),
        };
        self.tell_other_windows(placed, cx);
    }

    /// Takes up the terminals another window put in this one's tree. This window is not raised.
    pub(super) fn show_placed(
        &mut self,
        keyless: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tree = self.tree(cx);
        let tabs = tree.projects().iter().flat_map(|project| &project.tabs);
        let panes = &self.shared.read(cx).panes;
        let held: BTreeMap<PaneId, _> = tabs
            .flat_map(|tab| tab.root.pane_ids())
            .filter_map(|pane| Some((pane, panes.get(&pane)?.canvas.clone())))
            .collect();
        for (pane, canvas) in held {
            self.bind_canvas(pane, &canvas, window, cx);
            self.refresh_tab_metadata_for_pane(pane, cx);
        }
        if keyless.is_some() {
            self.win.keyless_pane = keyless;
        }
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// Lets go of the terminals that went to another window. Only once the move is over: the
    /// release of a held mouse button is still on its way here.
    pub(super) fn release_moved_canvases(&mut self, window: &Window, cx: &App) {
        let here = window.window_handle().window_id();
        let tree = self.tree(cx);
        let panes = &self.shared.read(cx).panes;
        self.win.canvases.retain(|pane, _| {
            tree.contains_pane(*pane)
                || panes
                    .get(pane)
                    .is_some_and(|entry| entry.canvas.read(cx).bound_window() == Some(here))
        });
    }

    /// Takes up again what this window showed before [`Self::drop_tree`]. The terminal to
    /// show without the keyboard, when it had none there.
    pub(super) fn reselect_dropped(&mut self, cx: &mut Context<Self>) -> Option<PaneId> {
        let shown = self.win.reselect.take()?;
        let reselected = self.reselect_workspace(&shown.name, &shown.root, cx);
        (reselected && shown.bare)
            .then(|| self.tree(cx).active_pane())
            .flatten()
    }

    /// Empties a window whose terminals are of a daemon that is gone: their images and bindings
    /// go through this window.
    pub(super) fn drop_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        self.win.live_drag = None;
        let tree = self.tree(cx);
        let bare = Selection::held(&tree).is_some_and(|selected| selected.bare);
        self.win.reselect = tree.active_project().map(|project| Shown {
            name: project.name.clone(),
            root: project.root_path.clone(),
            bare,
        });
        let tabs = tree.projects().iter().flat_map(|project| &project.tabs);
        for pane in tabs.flat_map(|tab| tab.root.pane_ids()) {
            self.discard_pane(pane, window, cx);
        }
        self.win.canvases.clear();
        self.edit_tree(cx, |tree| *tree = WorkspaceTree::new());
        // The draft keeps its text: its terminal's id may be another terminal's now.
        self.release_agent_composer_target();
        self.win.keyless_pane = None;
        self.win.resumed_behind = None;
        self.win.section_motion.clear();
        self.win.hovered_sidebar_project = None;
        self.win.hovered_sidebar_tab = None;
        self.sync_focus(window, cx);
    }
}
