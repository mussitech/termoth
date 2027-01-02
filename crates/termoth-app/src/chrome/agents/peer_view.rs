//! Where the peer list and its selected row are on screen.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, Bounds, DispatchPhase, IntoElement, MouseExitEvent, MouseMoveEvent, Pixels,
    ScrollHandle, Styled, Window, canvas, point, px,
};

/// Where the peer list is on screen, as last drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerListArea {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The pointer left the window and has not moved in it since: the window keeps its last
    /// position.
    pointer_left: Rc<Cell<bool>>,
}

impl PeerListArea {
    /// Whether the pointer is over the list.
    #[must_use]
    pub fn holds_pointer(&self, window: &Window) -> bool {
        !self.pointer_left.get()
            && window.is_window_hovered()
            && self.bounds.get().contains(&window.mouse_position())
    }

    /// Notes where its parent lands, and whether the pointer is in the window.
    pub(super) fn probe(&self) -> AnyElement {
        let area = self.bounds.clone();
        let (exited, moved) = (self.pointer_left.clone(), self.pointer_left.clone());
        canvas(
            move |bounds, window, _| area.set(bounds.intersect(&window.content_mask().bounds)),
            move |_, (), window, _| {
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        exited.set(true);
                    }
                });
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        moved.set(false);
                    }
                });
            },
        )
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .into_any_element()
    }
}

/// Where the arrow-key selection is on screen, as last drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerCursorView {
    reveal: Rc<Cell<bool>>,
    out_of_view: Rc<Cell<bool>>,
    scrolled_at: Rc<Cell<Option<Instant>>>,
}

impl PeerCursorView {
    /// Scrolls the selected row into view the next time it is drawn.
    pub fn reveal(&self) {
        self.reveal.set(true);
        self.out_of_view.set(false);
    }

    #[must_use]
    pub fn is_out_of_view(&self) -> bool {
        self.out_of_view.get()
    }

    /// `true` from [`Self::reveal`] until the row is drawn: where it is, is not yet known.
    pub(crate) fn reveal_is_pending(&self) -> bool {
        self.reveal.get()
    }

    /// When a reveal last moved the list, once.
    pub(crate) fn take_scrolled_at(&self) -> Option<Instant> {
        self.scrolled_at.take()
    }

    /// Fills the selected row and notes where it lands in `scroll`.
    pub(crate) fn probe(&self, scroll: &ScrollHandle) -> AnyElement {
        let (view, scroll) = (self.clone(), scroll.clone());
        canvas(
            move |row, window, _| {
                let list = scroll.bounds();
                let delta = reveal_delta(
                    (f32::from(row.top()), f32::from(row.bottom())),
                    (f32::from(list.top()), f32::from(list.bottom())),
                );
                if view.reveal.replace(false) && delta != 0.0 {
                    let offset = scroll.offset();
                    scroll.set_offset(point(offset.x, offset.y + px(delta)));
                    view.out_of_view.set(false);
                    view.scrolled_at.set(Some(Instant::now()));
                    window.request_animation_frame();
                } else {
                    view.out_of_view.set(delta != 0.0);
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }
}

/// How far the content must move for a row to show whole in the list: zero when it does. A row
/// taller than the list shows its top.
fn reveal_delta((top, bottom): (f32, f32), (list_top, list_bottom): (f32, f32)) -> f32 {
    // Layout rounding leaves fractions of a pixel.
    let slack = 0.5;
    if top < list_top - slack || bottom - top > list_bottom - list_top {
        let delta = list_top - top;
        if delta.abs() > slack { delta } else { 0.0 }
    } else if bottom > list_bottom + slack {
        list_bottom - bottom
    } else {
        0.0
    }
}
