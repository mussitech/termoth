//! When a press on the title bar becomes a window drag, and who moves the window.
//!
//! The system is asked first. The window server can refuse without saying so, so a window that
//! has not followed the pointer shortly after is moved by hand. Never both: any move this did not
//! make ends the gesture.

use std::time::Duration;

/// How far the pointer travels, in points, before a press is a drag and no longer a click.
pub const DRAG_THRESHOLD: f64 = 3.0;

/// How long the pointer may move with a window the system's drag does not move.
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
    /// Where the window is, as the app knows it.
    pub origin: Point,
    /// The window server has the window elsewhere than when the system was asked to drag it, or
    /// cannot say. Read only while [`Gesture::is_judging`].
    pub server_moved: bool,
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
    /// `stalled` is when the pointer was first seen to move without the window.
    Asked {
        pointer: Point,
        stalled: Option<Duration>,
    },
    Manual {
        placed: Point,
    },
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

    /// Whether the pointer was seen past the threshold with the button held, and so the press
    /// is no click.
    pub(crate) fn dragged(&self) -> bool {
        self.dragged
    }

    /// Whether it is still open who moves the window.
    pub(crate) fn is_judging(&self) -> bool {
        matches!(self.phase, Phase::Asked { .. })
    }

    pub(crate) fn next(&mut self, sample: Sample) -> Step {
        let travel = (sample.pointer.x - self.press.x).hypot(sample.pointer.y - self.press.y);
        self.dragged |= sample.held && travel > DRAG_THRESHOLD;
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
                    pointer: sample.pointer,
                    stalled: None,
                };
                Step::AskSystem
            }
            Phase::Pressed => Step::Wait,
            Phase::Asked { pointer, stalled } => {
                if sample.server_moved || !sample.origin.is_at(self.start) {
                    Step::End(None)
                } else if sample.pointer.is_at(pointer) || target.is_at(self.start) {
                    // A pointer that has not moved, or one that only pushes into the menu bar,
                    // would not have moved the window either.
                    if sample.held {
                        self.phase = Phase::Asked {
                            pointer,
                            stalled: None,
                        };
                        Step::Wait
                    } else {
                        Step::End(None)
                    }
                } else if !sample.held {
                    // A flick shorter than the grace still lands where it was let go.
                    Step::End(Some(target))
                } else {
                    let since = stalled.unwrap_or(sample.now);
                    if sample.now.saturating_sub(since) >= NATIVE_GRACE {
                        self.phase = Phase::Manual {
                            placed: sample.origin,
                        };
                        Step::Place(target)
                    } else {
                        self.phase = Phase::Asked {
                            pointer,
                            stalled: Some(since),
                        };
                        Step::Wait
                    }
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
            server_moved: false,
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
        assert!(!gesture.dragged());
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
        // The app has not heard of the move yet, the window server has.
        let unheard = Sample {
            server_moved: true,
            ..sample(at(10.0, 0.0), ORIGIN, 500)
        };
        assert_eq!(asked().next(unheard), Step::End(None));
        // Pushed up against the menu bar, a window the system holds cannot move.
        let mut gesture = asked();
        for millis in [100, 200] {
            let pushed = Sample {
                max_y: ORIGIN.y,
                ..sample(at(0.0, 40.0), ORIGIN, millis)
            };
            assert_eq!(gesture.next(pushed), Step::Wait);
        }
    }

    #[test]
    fn a_window_that_did_not_follow_is_moved_until_the_release_or_another_move() {
        let mut gesture = asked();
        // A pause after the threshold uses up none of the grace.
        assert_eq!(gesture.next(sample(at(4.0, 0.0), ORIGIN, 500)), Step::Wait);
        assert_eq!(gesture.next(sample(at(10.0, 0.0), ORIGIN, 508)), Step::Wait);
        // Under the menu bar, not past it.
        let target = at(120.0, 250.0);
        assert_eq!(
            gesture.next(sample(at(20.0, 90.0), ORIGIN, 570)),
            Step::Place(target)
        );
        gesture.placed(target);
        let mut taken = gesture;
        assert_eq!(
            taken.next(sample(at(30.0, 90.0), at(300.0, 40.0), 578)),
            Step::End(None)
        );
        let released = Sample {
            held: false,
            ..sample(at(30.0, 10.0), target, 578)
        };
        assert_eq!(gesture.next(released), Step::End(Some(at(130.0, 210.0))));
    }
}
