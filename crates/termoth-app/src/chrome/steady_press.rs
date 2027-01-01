//! A press on a button that decides an ask counts only where it could be pressed for a moment,
//! so that whatever moved it under the pointer cannot answer for the person. One rule for every
//! cause: a card or the deny field, the sections around them, a scroll, a reorder, an overlay.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    Bounds, DispatchPhase, Global, Hitbox, HitboxBehavior, IntoElement, MouseButton,
    MouseDownEvent, Pixels, Styled, Window, canvas, point, px,
};

use crate::workspace_view::ASKS_HUB_REORDER_ACTION_GUARD;

/// Every press in the window so far, whatever it landed on.
#[derive(Default)]
struct Presses(u64);

impl Global for Presses {}

/// A press: its number among all those of the window, and its place in its click sequence.
#[derive(Debug, Clone, Copy)]
struct Press {
    serial: u64,
    clicks: usize,
}

impl Press {
    /// Whether this is the next click of the sequence of `earlier`, with no press in between.
    fn follows(self, earlier: Self) -> bool {
        self.serial == earlier.serial + 1 && self.clicks == earlier.clicks + 1
    }
}

/// What a button remembers from one frame to the next.
#[derive(Debug, Clone, Copy)]
struct Button {
    /// The part of the button that no list clips away.
    visible: Bounds<Pixels>,
    since: Instant,
    /// The latest press refused here, of a sequence that only this button has seen.
    refused: Option<Press>,
}

impl Button {
    /// `last` is the button in the frame before and whether it could be pressed there, `None`
    /// when that frame did not draw it.
    fn drawn(last: Option<(Self, bool)>, visible: Bounds<Pixels>, now: Instant) -> Self {
        Self {
            visible,
            since: match last {
                Some((last, true)) if last.visible == visible => last.since,
                _ => now,
            },
            refused: last.and_then(|(last, _)| last.refused),
        }
    }

    /// A later click counts only after refused ones on this same button: the first press of its
    /// sequence may otherwise have closed what covered the button, or have decided already.
    fn press(&mut self, press: Press, pressable: bool, now: Instant) -> bool {
        let own = press.clicks <= 1 || self.refused.is_some_and(|last| press.follows(last));
        let accepted = own
            && pressable
            && now.saturating_duration_since(self.since) >= ASKS_HUB_REORDER_ACTION_GUARD;
        self.refused = (own && !accepted).then_some(press);
        accepted
    }
}

/// Whether the drawn frame lets a press reach all that shows of `hitbox`: no list has clipped it
/// away, and no overlay covers its middle or a corner.
fn could_be_pressed(hitbox: &Hitbox, window: &Window) -> bool {
    let visible = hitbox.bounds.intersect(&hitbox.content_mask.bounds);
    let inset = px(1.0);
    let (left, top) = (visible.left() + inset, visible.top() + inset);
    let (right, bottom) = (visible.right() - inset, visible.bottom() - inset);
    visible.size.width > px(0.0)
        && visible.size.height > px(0.0)
        && [
            visible.center(),
            point(left, top),
            point(right, top),
            point(left, bottom),
            point(right, bottom),
        ]
        .into_iter()
        .all(|at| hitbox.is_hovered_at(at, window))
}

/// Numbers the presses for [`steady_press`]. Goes first in the window's root, so that it sees
/// every press, also one on an overlay or one that a button drops.
pub(crate) fn count_presses() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, (), window, _| {
            window.on_mouse_event(|_: &MouseDownEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    cx.default_global::<Presses>().0 += 1;
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// Goes inside a button that has an id and a 1px border, and drops the presses that do not count
/// before the button or anything under it sees them. The id must name the ask and the action.
pub(crate) fn steady_press() -> impl IntoElement {
    canvas(
        |bounds, window, _| {
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            let visible = bounds.intersect(&window.content_mask().bounds);
            let button = window.with_global_id("steady-press".into(), |id, window| {
                window.with_element_state(id, |last: Option<(Rc<Cell<Button>>, Hitbox)>, window| {
                    // Hit tests still answer for the frame before, so a cover that has just
                    // gone is seen here and starts the time again.
                    let before = last
                        .as_ref()
                        .map(|(button, hitbox)| (button.get(), could_be_pressed(hitbox, window)));
                    let drawn = Button::drawn(before, visible, Instant::now());
                    let button =
                        last.map_or_else(|| Rc::new(Cell::new(drawn)), |(button, _)| button);
                    button.set(drawn);
                    (Rc::clone(&button), (button, hitbox.clone()))
                })
            });
            (button, hitbox)
        },
        |_, (button, hitbox), window, _| {
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture
                    || event.button != MouseButton::Left
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                let press = Press {
                    serial: cx.try_global::<Presses>().map_or(0, |presses| presses.0),
                    clicks: event.click_count,
                };
                let mut state = button.get();
                let accepted =
                    state.press(press, could_be_pressed(&hitbox, window), Instant::now());
                button.set(state);
                if !accepted {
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
    use gpui::size;

    use super::*;

    #[test]
    fn a_press_counts_only_where_the_button_could_be_pressed_for_a_while() {
        let drawn = Instant::now();
        let later = drawn + ASKS_HUB_REORDER_ACTION_GUARD;
        let latest = later + ASKS_HUB_REORDER_ACTION_GUARD;
        let at = |y, height| Bounds::new(point(px(0.0), px(y)), size(px(84.0), px(height)));
        let whole = at(0.0, 24.0);
        let press = |serial, clicks| Press { serial, clicks };

        let new = Button::drawn(None, whole, drawn);
        let stayed = Button::drawn(Some((new, true)), whole, later);
        assert!(!{ new }.press(press(1, 1), true, drawn));
        assert!({ stayed }.press(press(1, 1), true, later));
        assert!(!{ stayed }.press(press(1, 1), false, later));

        // Moved, then clipped away in part: each starts the time again.
        for visible in [at(32.0, 24.0), at(0.0, 10.0)] {
            let changed = Button::drawn(Some((stayed, true)), visible, later);
            assert!(!{ changed }.press(press(1, 1), true, later));
        }

        // Covered, or clipped away whole, in the frame before: the same.
        let back = Button::drawn(Some((stayed, false)), whole, later);
        assert!(!{ back }.press(press(1, 1), true, later));
        assert!({ back }.press(press(1, 1), true, latest));

        // Refused here, then retried as the next clicks of the same sequence.
        let mut retried = new;
        assert!(!retried.press(press(5, 1), true, drawn));
        assert!(!retried.press(press(6, 2), true, drawn));
        assert!(retried.press(press(7, 3), true, later));
        // That one decided, so the click after it does not.
        assert!(!retried.press(press(8, 4), true, later));

        // The first click of the sequence landed elsewhere, before or after a refusal here.
        assert!(!{ stayed }.press(press(2, 2), true, later));
        let mut elsewhere = new;
        assert!(!elsewhere.press(press(1, 1), true, drawn));
        assert!(!elsewhere.press(press(3, 2), true, later));
        assert!(!elsewhere.press(press(4, 3), true, later));
    }
}
