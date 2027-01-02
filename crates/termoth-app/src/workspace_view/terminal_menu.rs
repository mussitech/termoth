//! The menu of a right click in a terminal whose program does not take the mouse.

use std::rc::Rc;

use gpui::{Context, Pixels, Point, WeakEntity, Window};
use termoth_protocol::PaneId;

use super::WorkspaceView;
use crate::chrome::context_menu::{ContextMenuKind, TerminalMenuActions};

impl WorkspaceView {
    /// The clicked pane becomes the one in use, so that every entry acts on it.
    pub(super) fn open_terminal_menu(
        &mut self,
        pane_id: PaneId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.edit_tree(cx, |tree| tree.select_pane(pane_id));
        let Some(tab_id) = self.tree(cx).active_tab().map(|tab| tab.id) else {
            return;
        };
        let has_selection = self
            .shared
            .read(cx)
            .panes
            .get(&pane_id)
            .is_some_and(|entry| entry.canvas.read(cx).has_selection());
        let kind = ContextMenuKind::Terminal {
            tab_id,
            pane_id,
            has_selection,
        };
        self.open_context_menu(kind, position, window, cx);
        cx.notify();
    }

    pub(super) fn terminal_menu_actions(view: &WeakEntity<Self>) -> TerminalMenuActions {
        let run = |action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let view = view.clone();
            Rc::new(move |window: &mut Window, cx: &mut gpui::App| {
                let _ = view.update(cx, |this, cx| {
                    this.dismiss_context_menu(window, cx);
                    action(this, window, cx);
                    cx.notify();
                });
            }) as crate::chrome::UiAction
        };
        TerminalMenuActions {
            on_copy: run(|this, _, cx| {
                this.action_copy_active_selection(cx);
            }),
            on_paste: run(|this, _, cx| {
                this.action_paste_to_active_canvas(cx);
            }),
            on_select_all: run(|this, _, cx| this.action_select_all(cx)),
            on_clear: run(|this, _, cx| this.action_clear(cx)),
            on_search: run(|this, window, cx| this.toggle_find_bar(window, cx)),
        }
    }
}
