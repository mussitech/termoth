//! The terminals are the app's; what ties one to a window is the window's: a [`CanvasBinding`]
//! for each terminal it shows, through which it hears the canvas.

use gpui::{App, Context, Entity, EntityId, Subscription, Window};
use termoth_protocol::PaneId;
use termoth_ui::canvas::TerminalCanvas;

use super::WorkspaceView;

#[derive(Debug)]
pub(super) struct CanvasBinding {
    canvas: EntityId,
    _events: Subscription,
}

impl WorkspaceView {
    /// Makes this window the one `canvas` reports to and is drawn in.
    pub(super) fn bind_canvas(
        &mut self,
        pane_id: PaneId,
        canvas: &Entity<TerminalCanvas>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bound = self.win.canvases.get(&pane_id);
        if bound.is_some_and(|binding| binding.canvas == canvas.entity_id()) {
            return;
        }
        canvas.update(cx, |canvas, cx| canvas.bind_window(window, cx));
        let events = cx.subscribe_in(canvas, window, move |view, canvas, event, window, cx| {
            view.handle_canvas_event(pane_id, canvas, event, window, cx);
        });
        let binding = CanvasBinding {
            canvas: canvas.entity_id(),
            _events: events,
        };
        self.win.canvases.insert(pane_id, binding);
    }

    /// The canvases this window is bound to.
    pub(super) fn bound_canvases(
        &self,
        cx: &App,
    ) -> impl Iterator<Item = (PaneId, Entity<TerminalCanvas>)> {
        let panes = &self.shared.read(cx).panes;
        self.win.canvases.keys().filter_map(|pane_id| {
            let entry = panes.get(pane_id)?;
            Some((*pane_id, entry.canvas.clone()))
        })
    }

    /// Drops a terminal that is gone: the app's entry of it and this window's binding.
    pub(super) fn discard_pane(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.win.canvases.remove(&pane_id);
        let removed = self.shared.update(cx, |shared, _| {
            shared.last_reported_sizes.remove(&pane_id);
            shared.panes.remove(&pane_id)
        });
        if let Some(removed) = removed {
            removed
                .canvas
                .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
        }
    }
}
