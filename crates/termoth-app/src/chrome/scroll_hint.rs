//! Says that a scrolling area has more to read than it shows.

use gpui::{
    AnyElement, Bounds, Corners, Hsla, IntoElement, Pixels, ScrollHandle, Styled, canvas, fill,
    linear_color_stop, linear_gradient, point, px, size,
};

/// One step of the arrows.
const LINE_PX: f32 = 24.0;
/// How far [`scroll_fade`] reaches into the area from a cut edge.
pub const FADE_DEPTH_PX: f32 = 28.0;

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

/// Fades the cut edges of the scrolling area it covers into `surface`, taking no room of its own.
///
/// Put it after the area, in a `relative` parent of the same size: it reads the scroll position
/// while painting, so it is right from the first frame. `bottom_radius` is that of the corners the
/// area ends in.
pub fn scroll_fade(scroll: &ScrollHandle, surface: Hsla, bottom_radius: Pixels) -> AnyElement {
    let scroll = scroll.clone();
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let slack = px(0.5);
            let max = scroll.max_offset().y;
            let scrolled = -scroll.offset().y;
            let depth = px(FADE_DEPTH_PX);
            let strip = size(bounds.size.width, depth);
            let clear = surface.alpha(0.0);
            // 180 degrees runs from the top down.
            let mut paint = |top: Pixels, from: Hsla, to: Hsla, radii: Corners<Pixels>| {
                let area = Bounds::new(point(bounds.origin.x, top), strip);
                let shade = linear_gradient(
                    180.0,
                    linear_color_stop(from, 0.0),
                    linear_color_stop(to, 1.0),
                );
                window.paint_quad(fill(area, shade).corner_radii(radii));
            };
            if scrolled > slack {
                paint(bounds.origin.y, surface, clear, Corners::default());
            }
            if max - scrolled > slack {
                let radii = Corners {
                    bottom_left: bottom_radius,
                    bottom_right: bottom_radius,
                    ..Corners::default()
                };
                paint(
                    bounds.origin.y + bounds.size.height - depth,
                    clear,
                    surface,
                    radii,
                );
            }
        },
    )
    .absolute()
    .top(px(0.0))
    .left(px(0.0))
    .size_full()
    .into_any_element()
}

/// [`scroll_fade`] for an area that scrolls sideways.
pub fn scroll_fade_x(scroll: &ScrollHandle, surface: Hsla) -> AnyElement {
    let scroll = scroll.clone();
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let slack = px(0.5);
            let max = scroll.max_offset().x;
            let scrolled = -scroll.offset().x;
            let depth = px(FADE_DEPTH_PX);
            let strip = size(depth, bounds.size.height);
            let clear = surface.alpha(0.0);
            // 90 degrees runs from the left.
            let mut paint = |left: Pixels, from: Hsla, to: Hsla| {
                let area = Bounds::new(point(left, bounds.origin.y), strip);
                let shade = linear_gradient(
                    90.0,
                    linear_color_stop(from, 0.0),
                    linear_color_stop(to, 1.0),
                );
                window.paint_quad(fill(area, shade));
            };
            if scrolled > slack {
                paint(bounds.origin.x, surface, clear);
            }
            if max - scrolled > slack {
                paint(bounds.origin.x + bounds.size.width - depth, clear, surface);
            }
        },
    )
    .absolute()
    .top(px(0.0))
    .left(px(0.0))
    .size_full()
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
