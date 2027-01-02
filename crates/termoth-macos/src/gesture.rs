//! When a press on the title bar becomes a window drag, and who moves the window.
//!
//! The system is asked first. The window server can refuse without saying so, so a window that
//! has not followed the pointer shortly after is moved by hand. Never both: any move this did not
//! make ends the gesture.

use std::time::Duration;

/// How far the pointer travels, in points, before a press is a drag and no longer a click.
const DRAG_THRESHOLD: f64 = 3.0;

/// How long the system's drag has to show that it moves the window.
const NATIVE_GRACE: Duration = Duration::from_millis(60);

/// How far two positions of a window differ, in points, before they count as two.
const SAME_PLACE: f64 = 0.5;

/// A position in the system's screen coordinates: points, `y` upwards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    fn is_at(self, other: Self) -> bool {
        (self.x - other.x).abs() <= SAME_PLACE && (self.y - other.y).abs() <= SAME_PLACE
    }
}

/// What the system shows at one moment of a press.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    pub pointer: Point,
    /// Where the window is.
    pub origin: Point,
    /// The highest the window's origin may go, under the menu bar of the pointer's screen.
    pub max_y: f64,
    /// The left button is down and the window has not lost the focus.
    pub held: bool,
    pub focused: bool,
    /// Time since the press.
    pub now: Duration,
}

/// What to do after a sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Step {
    Wait,
    /// Ask the system to drag the window.
    AskSystem,
    /// Put the window there, and say where it ended up with [`Gesture::placed`].
    Place(Point),
    /// The gesture is over. A place is where the window goes last.
    End(Option<Point>),
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Pressed,
    Asked { at: Duration, pointer: Point },
    Manual { placed: Point },
}

/// One press on the title bar, until the button is let go.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Gesture {
    press: Point,
    start: Point,
    phase: Phase,
    dragged: bool,
}

impl Gesture {
    pub(crate) fn new(press: Point, origin: Point) -> Self {
        Self {
            press,
            start: origin,
            phase: Phase::Pressed,
            dragged: false,
        }
    }

    /// Whether the press is a drag by now, and so no click, given where the pointer is.
    pub(crate) fn is_drag(&self, pointer: Point) -> bool {
        self.dragged || (pointer.x - self.press.x).hypot(pointer.y - self.press.y) > DRAG_THRESHOLD
    }

    pub(crate) fn next(&mut self, sample: Sample) -> Step {
        self.dragged = self.is_drag(sample.pointer);
        if !sample.focused {
            return Step::End(None);
        }
        let target = Point {
            x: self.start.x + sample.pointer.x - self.press.x,
            y: (self.start.y + sample.pointer.y - self.press.y).min(sample.max_y),
        };
        match self.phase {
            Phase::Pressed if !sample.held => Step::End(None),
            Phase::Pressed if self.dragged => {
                self.phase = Phase::Asked {
                    at: sample.now,
                    pointer: sample.pointer,
                };
                Step::AskSystem
            }
            Phase::Pressed => Step::Wait,
            Phase::Asked { at, pointer } => {
                // A pointer that has not moved since would not have moved the window either.
                let refused = sample.origin.is_at(self.start) && !sample.pointer.is_at(pointer);
                if !sample.held {
                    // A flick shorter than the grace still lands where it was let go.
                    Step::End(refused.then_some(target))
                } else if !sample.origin.is_at(self.start) {
                    Step::End(None)
                } else if refused && sample.now.saturating_sub(at) >= NATIVE_GRACE {
                    self.phase = Phase::Manual {
                        placed: sample.origin,
                    };
                    Step::Place(target)
                } else {
                    Step::Wait
                }
            }
            Phase::Manual { placed } => {
                if !sample.origin.is_at(placed) {
                    Step::End(None)
                } else if !sample.held {
                    Step::End(Some(target))
                } else if target.is_at(placed) {
                    Step::Wait
                } else {
                    Step::Place(target)
                }
            }
        }
    }

    /// Where the window ended up after a [`Step::Place`], which the system may have adjusted.
    pub(crate) fn placed(&mut self, origin: Point) {
        if let Phase::Manual { placed } = &mut self.phase {
            *placed = origin;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: Point = Point { x: 100.0, y: 200.0 };

    fn at(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn sample(pointer: Point, origin: Point, millis: u64) -> Sample {
        Sample {
            pointer,
            origin,
            max_y: 250.0,
            held: true,
            focused: true,
            now: Duration::from_millis(millis),
        }
    }

    /// A gesture that has just asked the system to drag.
    fn asked() -> Gesture {
        let mut gesture = Gesture::new(at(0.0, 0.0), ORIGIN);
        assert_eq!(gesture.next(sample(at(3.0, 0.0), ORIGIN, 8)), Step::Wait);
        assert!(!gesture.is_drag(at(3.0, 0.0)));
        assert_eq!(
            gesture.next(sample(at(4.0, 0.0), ORIGIN, 16)),
            Step::AskSystem
        );
        gesture
    }

    #[test]
    fn a_window_the_system_moves_is_left_to_it() {
        let moved = at(110.0, 200.0);
        assert_eq!(
            asked().next(sample(at(10.0, 0.0), moved, 24)),
            Step::End(None)
        );
    }

    #[test]
    fn a_window_that_did_not_follow_is_moved_until_the_release_or_another_move() {
        let mut gesture = asked();
        assert_eq!(gesture.next(sample(at(10.0, 0.0), ORIGIN, 24)), Step::Wait);
        // Under the menu bar, not past it.
        let target = at(120.0, 250.0);
        assert_eq!(
            gesture.next(sample(at(20.0, 90.0), ORIGIN, 80)),
            Step::Place(target)
        );
        gesture.placed(target);
        let mut taken = gesture;
        assert_eq!(
            taken.next(sample(at(30.0, 90.0), at(300.0, 40.0), 88)),
            Step::End(None)
        );
        let released = Sample {
            held: false,
            ..sample(at(30.0, 10.0), target, 88)
        };
        assert_eq!(gesture.next(released), Step::End(Some(at(130.0, 210.0))));
    }

    #[test]
    fn a_pointer_at_rest_proves_no_refusal() {
        let mut gesture = asked();
        assert_eq!(gesture.next(sample(at(4.0, 0.0), ORIGIN, 500)), Step::Wait);
    }

    #[test]
    fn a_lost_focus_ends_the_drag_where_it_is() {
        let lost = Sample {
            focused: false,
            ..sample(at(50.0, 0.0), ORIGIN, 200)
        };
        assert_eq!(asked().next(lost), Step::End(None));
    }
}
