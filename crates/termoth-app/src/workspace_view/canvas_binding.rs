//! The terminals are the app's; what ties one to a window is the window's: a [`CanvasBinding`]
//! for each terminal it shows, through which it hears the canvas.

use gpui::{App, Context, Entity, EntityId, Subscription, Window};
use termoth_protocol::{MouseInput, PaneId};
use termoth_ui::canvas::{TerminalCanvas, TerminalCanvasEvent};

use super::{ATTACH_WITHOUT_RESIZE, WorkspaceView};
use crate::app_model::ModelEvent;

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
        let here = window.window_handle().window_id();
        let bound = self.win.canvases.get(&pane_id);
        if bound.is_some_and(|binding| binding.canvas == canvas.entity_id())
            && canvas.read(cx).bound_window() == Some(here)
        {
            return;
        }
        let moved = canvas
            .read(cx)
            .bound_window()
            .is_some_and(|was| was != here);
        canvas.update(cx, |canvas, cx| canvas.bind_window(window, cx));
        if moved {
            // Told after what the canvas just sent, the release among it, which the window it
            // left has still to hear.
            self.tell_other_windows(ModelEvent::PaneMoved, cx);
        }
        // A canvas that left a window has no images until the daemon sends them again.
        if canvas.read(cx).viewport().needs_kitty_resync() {
            let daemon = &self.shared.read(cx).daemon;
            daemon.attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
        }
        let events = cx.subscribe_in(canvas, window, move |view, canvas, event, window, cx| {
            if canvas.read(cx).bound_window() == Some(window.window_handle().window_id()) {
                view.handle_canvas_event(pane_id, canvas, event, window, cx);
            } else if matches!(
                event,
                TerminalCanvasEvent::Mouse(MouseInput::Release { .. })
            ) {
                // Made by the move itself, before the new window listens.
                view.handle_canvas_event(pane_id, canvas, event, window, cx);
            } else {
                view.win.canvases.remove(&pane_id);
            }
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
