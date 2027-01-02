//! A drag of a window by a title bar the app draws itself.

use std::time::Instant;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSEvent, NSEventType, NSScreen, NSWindow};
use objc2_foundation::NSPoint;

use crate::gesture::{Gesture, Point, Sample, Step};
use crate::sys::server_origin;

/// The bit of the left button in `pressedMouseButtons`.
const LEFT_BUTTON: usize = 1;

/// One press of the left button on the title bar. It reads the pointer and the button from the
/// system, so it needs no further events, which the system's own drag keeps to itself.
#[derive(Debug)]
pub struct WindowDrag {
    window: Retained<NSWindow>,
    press: Retained<NSEvent>,
    gesture: Gesture,
    /// Where the window server had the window when the system was asked to drag it.
    asked_at: Option<Point>,
    since: Instant,
    was_key: bool,
}

impl WindowDrag {
    /// Takes the press being handled. `None` off the main thread or when none is.
    #[must_use]
    pub fn arm() -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let press = NSApplication::sharedApplication(mtm).currentEvent()?;
        if press.r#type() != NSEventType::LeftMouseDown {
            return None;
        }
        let window = press.window(mtm)?;
        let start = origin(&window);
        // Where the press was, not where the pointer has got to since.
        let local = press.locationInWindow();
        let pressed = Point {
            x: start.x + local.x,
            y: start.y + local.y,
        };
        let gesture = Gesture::new(pressed, start);
        Some(Self {
            was_key: window.isKeyWindow(),
            window,
            press,
            gesture,
            asked_at: None,
            since: Instant::now(),
        })
    }

    /// Whether this press was a drag, so that a control under it must not take it for a click.
    #[must_use]
    pub fn dragged(&self) -> bool {
        self.gesture.dragged()
    }

    /// Follows the pointer, and is to be called many times a second. `false` once it is over.
    pub fn follow(&mut self) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let pointer = NSEvent::mouseLocation();
        let is_key = self.window.isKeyWindow();
        self.was_key |= is_key;
        let sample = Sample {
            pointer: point(pointer),
            origin: origin(&self.window),
            // Unreadable counts as moved: better no drag than two.
            server_moved: self.gesture.is_judging()
                && server_origin(self.window.windowNumber())
                    .zip(self.asked_at)
                    .is_none_or(|(now, before)| now != before),
            max_y: highest_origin(mtm, pointer, self.window.frame().size.height),
            held: NSEvent::pressedMouseButtons() & LEFT_BUTTON != 0,
            focused: self.window.isVisible() && (is_key || !self.was_key),
            now: self.since.elapsed(),
        };
        match self.gesture.next(sample) {
            Step::Wait => true,
            Step::AskSystem => {
                self.asked_at = server_origin(self.window.windowNumber());
                self.window.performWindowDragWithEvent(&self.press);
                true
            }
            Step::Place(to) => {
                self.place(to);
                self.gesture.placed(origin(&self.window));
                true
            }
            Step::End(last) => {
                if let Some(to) = last {
                    self.place(to);
                }
                false
            }
        }
    }

    fn place(&self, to: Point) {
        self.window.setFrameOrigin(NSPoint::new(to.x, to.y));
    }
}

fn point(at: NSPoint) -> Point {
    Point { x: at.x, y: at.y }
}

fn origin(window: &NSWindow) -> Point {
    point(window.frame().origin)
}

/// The highest a window of `height` may sit on the screen under the pointer without going under
/// its menu bar, as the system's own drag holds it.
fn highest_origin(mtm: MainThreadMarker, pointer: NSPoint, height: f64) -> f64 {
    NSScreen::screens(mtm)
        .iter()
        .find(|screen| {
            let frame = screen.frame();
            pointer.x >= frame.origin.x
                && pointer.x < frame.origin.x + frame.size.width
                && pointer.y >= frame.origin.y
                // The pointer can rest on the top edge itself.
                && pointer.y <= frame.origin.y + frame.size.height
        })
        .map_or(f64::INFINITY, |screen| {
            let visible = screen.visibleFrame();
            visible.origin.y + visible.size.height - height
        })
}
