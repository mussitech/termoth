//! A press on a button that decides an ask counts only where that button has been for a moment,
//! so that whatever moved it under the pointer cannot answer for the person. One rule for every
//! cause: a card or the deny field, the sections or the banner around them, a scroll, a reorder.

use std::time::Instant;

use gpui::{
    Bounds, DispatchPhase, HitboxBehavior, IntoElement, MouseButton, MouseDownEvent, Pixels,
    Styled, canvas, px,
};

use crate::workspace_view::ASKS_HUB_REORDER_ACTION_GUARD;

/// Where a button is drawn, and since when.
#[derive(Debug, Clone, Copy)]
struct Place {
    bounds: Bounds<Pixels>,
    since: Instant,
}

impl Place {
    /// `last` is the place in the frame before, `None` when that frame did not draw the button.
    fn drawn(last: Option<Self>, bounds: Bounds<Pixels>, now: Instant) -> Self {
        match last {
            Some(last) if last.bounds == bounds => last,
            _ => Self { bounds, since: now },
        }
    }

    /// A later press of a double click never counts: the first one may have closed what covered
    /// the button, which had been in its place all along.
    fn accepts(self, click_count: usize, now: Instant) -> bool {
        click_count <= 1
            && now.saturating_duration_since(self.since) >= ASKS_HUB_REORDER_ACTION_GUARD
    }
}

/// Goes inside a button that has an id and a 1px border, and drops the presses that do not count
/// before the button or anything under it sees them. The id must name the ask and the action.
pub(crate) fn steady_press() -> impl IntoElement {
    canvas(
        |bounds, window, _| {
            let place = window.with_global_id("steady-press".into(), |id, window| {
                window.with_element_state(id, |last, _| {
                    let place = Place::drawn(last, bounds, Instant::now());
                    (place, place)
                })
            });
            (place, window.insert_hitbox(bounds, HitboxBehavior::Normal))
        },
        |_, (place, hitbox), window, _| {
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == MouseButton::Left
                    && hitbox.is_hovered(window)
                    && !place.accepts(event.click_count, Instant::now())
                {
                    cx.stop_propagation();
                }
            });
        },
    )
    // Over the border too.
    .absolute()
    .top(px(-1.0))
    .left(px(-1.0))
    .right(px(-1.0))
    .bottom(px(-1.0))
}

#[cfg(test)]
mod tests {
    use gpui::{point, size};

    use super::*;

    #[test]
    fn a_press_counts_only_where_the_button_has_stayed() {
        let drawn = Instant::now();
        let later = drawn + ASKS_HUB_REORDER_ACTION_GUARD;
        let at = |y| Bounds::new(point(px(0.0), px(y)), size(px(84.0), px(24.0)));

        let new = Place::drawn(None, at(0.0), drawn);
        assert!(!new.accepts(1, drawn));
        let stayed = Place::drawn(Some(new), at(0.0), later);
        assert!(stayed.accepts(1, later));
        assert!(!stayed.accepts(2, later));
        let moved = Place::drawn(Some(stayed), at(32.0), later);
        assert!(!moved.accepts(1, later));
    }
}
