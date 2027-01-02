//! A window's own tree. The model holds it, as the other windows and the saver have to read it;
//! the window reads and changes it here.

use std::rc::Rc;

use gpui::App;
use termoth_protocol::PaneId;
use termoth_ui::layout::WorkspaceTree;

use super::WorkspaceView;

impl WorkspaceView {
    /// The tree as it is now: no copy is made, and a later change is not seen through it.
    pub(super) fn tree(&self, cx: &App) -> Rc<WorkspaceTree> {
        self.app.model.read(cx).windows().tree(self.win.key)
    }

    /// Whether any window of the app holds `pane`.
    pub(super) fn is_placed(&self, pane: PaneId, cx: &App) -> bool {
        self.app.model.read(cx).windows().holder(pane).is_some()
    }

    pub(super) fn edit_tree<R>(
        &self,
        cx: &mut App,
        change: impl FnOnce(&mut WorkspaceTree) -> R,
    ) -> R {
        let key = self.win.key;
        self.app
            .model
            .update(cx, |model, _| model.edit_tree(key, change))
    }
}
