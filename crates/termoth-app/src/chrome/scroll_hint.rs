//! Says that a scrolling area has more to read than it shows.

use gpui::{AnyElement, IntoElement, Pixels, ScrollHandle, Styled, canvas, point, px};

/// One step of the arrows.
const LINE_PX: f32 = 24.0;

/// Which part of a scrolling area is off screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollHint {
    Below,
    /// Only above: the end is on screen.
    Above,
}

/// `None` when all of it shows.
#[must_use]
pub fn scroll_hint(scroll: &ScrollHandle) -> Option<ScrollHint> {
    // Layout rounding leaves fractions of a pixel.
    let slack = px(0.5);
    let max = scroll.max_offset().y;
    if max <= slack {
        None
    } else if -scroll.offset().y < max - slack {
        Some(ScrollHint::Below)
    } else {
        Some(ScrollHint::Above)
    }
}

/// The area is measured after its hint was built, so this draws another frame when `shown` turns
/// out wrong. Put it after the area, in the same parent.
pub fn watch_scroll_hint(scroll: &ScrollHandle, shown: Option<ScrollHint>) -> AnyElement {
    let scroll = scroll.clone();
    canvas(
        move |_, window, _| {
            if scroll_hint(&scroll) != shown {
                window.request_animation_frame();
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .into_any_element()
}

/// Scrolls the area as `key` asks. Other keys do nothing.
pub fn scroll_by_key(scroll: &ScrollHandle, key: &str) {
    let max = scroll.max_offset().y;
    let line = px(LINE_PX);
    let page: Pixels = (scroll.bounds().size.height - line).max(line);
    let offset = scroll.offset();
    let y = match key {
        "up" => offset.y + line,
        "down" => offset.y - line,
        "pageup" => offset.y + page,
        "pagedown" => offset.y - page,
        "home" => px(0.0),
        "end" => -max,
        _ => return,
    };
    scroll.set_offset(point(offset.x, y.min(px(0.0)).max(-max)));
}
