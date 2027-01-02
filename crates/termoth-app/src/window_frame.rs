//! Where a saved window goes on the screens there are now. Plain numbers, no window calls.
//!
//! A frame and the visible area of its screen are in the same coordinates, whatever the
//! platform measures them from. A maximised or full screen window keeps as its frame the one it
//! is restored to.

use serde::{Deserialize, Serialize};

use crate::state_persist::PersistedWindow;

/// Smallest size of a window, unless its screen is smaller.
pub const MIN_WINDOW_WIDTH: u16 = 640;
pub const MIN_WINDOW_HEIGHT: u16 = 420;

/// How far each displaced window sits from the one placed before it.
const CASCADE_STEP: i32 = 28;

/// A window or screen area, saved as `[x, y, width, height]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "[i32; 4]", into = "[i32; 4]")]
pub struct Frame {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl From<[i32; 4]> for Frame {
    fn from([x, y, width, height]: [i32; 4]) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

impl From<Frame> for [i32; 4] {
    fn from(frame: Frame) -> Self {
        [frame.x, frame.y, frame.width, frame.height]
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameState {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
}

/// A screen as the platform reports it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    pub uuid: Option<String>,
    /// The whole of it.
    pub bounds: Frame,
    /// What is left of it for windows.
    pub visible: Frame,
}

/// Where to open one window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// Index into the screens given.
    pub screen: usize,
    pub frame: Frame,
    pub state: FrameState,
}

/// Places each of `windows`, in their order. The first of `screens` is the primary one; without
/// any screen nothing is placed.
///
/// A saved frame goes back to its screen, inside the visible area and no smaller than the
/// minimum. One whose screen is missing goes to the primary screen at its size, cascaded. A
/// window with no saved frame is cascaded at `default_size`, on its screen if that one is there.
#[must_use]
pub fn place(
    windows: &[PersistedWindow],
    screens: &[Screen],
    default_size: (i32, i32),
) -> Vec<Placement> {
    let Some(primary) = screens.first() else {
        return Vec::new();
    };
    let mut displaced = 0;
    windows
        .iter()
        .map(|window| {
            let saved_screen = window.display.as_ref().and_then(|uuid| {
                screens
                    .iter()
                    .position(|screen| screen.uuid.as_ref() == Some(uuid))
            });
            let missing = window.display.is_some() && saved_screen.is_none();
            let screen = saved_screen.unwrap_or(0);
            let visible = screens.get(screen).unwrap_or(primary).visible;
            let frame = match window.frame {
                Some(frame) if !missing => inside(frame, visible),
                saved => {
                    let size = saved.map_or(default_size, |frame| (frame.width, frame.height));
                    let frame = cascaded(size, visible, displaced);
                    displaced += 1;
                    frame
                }
            };
            Placement {
                screen,
                frame,
                state: window.state,
            }
        })
        .collect()
}

/// A size between the minimum and `visible`, which wins, and the room it leaves on each axis.
fn fitted((width, height): (i32, i32), visible: Frame) -> (Frame, i32, i32) {
    let width = width.max(MIN_WINDOW_WIDTH.into()).min(visible.width.max(1));
    let height = height
        .max(MIN_WINDOW_HEIGHT.into())
        .min(visible.height.max(1));
    let frame = Frame {
        x: visible.x,
        y: visible.y,
        width,
        height,
    };
    (
        frame,
        visible.width.saturating_sub(width).max(0),
        visible.height.saturating_sub(height).max(0),
    )
}

/// `frame` moved, and shrunk if it must be, so that all of it is in `visible`.
fn inside(frame: Frame, visible: Frame) -> Frame {
    let (fit, room_x, room_y) = fitted((frame.width, frame.height), visible);
    Frame {
        x: frame.x.clamp(fit.x, fit.x.saturating_add(room_x)),
        y: frame.y.clamp(fit.y, fit.y.saturating_add(room_y)),
        ..fit
    }
}

/// Centred for the first `slot`, then stepping down and right, starting over at the far edge.
fn cascaded(size: (i32, i32), visible: Frame, slot: i32) -> Frame {
    let (fit, room_x, room_y) = fitted(size, visible);
    let along = |room: i32| {
        (room / 2).saturating_add(CASCADE_STEP.saturating_mul(slot)) % room.saturating_add(1)
    };
    Frame {
        x: fit.x.saturating_add(along(room_x)),
        y: fit.y.saturating_add(along(room_y)),
        ..fit
    }
}

/// A window's frame, screen and state, as the platform reports them or as the file keeps them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    pub frame: Frame,
    pub display: Option<String>,
    pub state: FrameState,
}

/// What to save about where a window is: what the file said, until the person changes it.
///
/// `maximized_is_guessed` is the one difference between platforms. Windows and Linux say
/// "maximised" for themselves, also with the frame untouched. macOS only has the size to go by:
/// its word changes with the Dock or the screen, and a window shrunk to fit says it too.
///
/// - The first settled report after opening, wherever it put the window, is the starting point.
/// - A change reported along with a screen that came, left or changed size is the system's.
/// - Otherwise a new frame or screen is the person's; a new state alone only where it is real.
/// - A guessed "maximised" is taken only along with a new size.
/// - Full screen only covers what is under it: leaving it with that frame changes nothing.
// shortcut: plain values cannot tell who moved a window, so a move the system reports after the
// new screens settled counts as the person's; ask the platform for it when GPUI reports drags.
#[derive(Debug, Clone)]
pub struct RememberedSpot {
    maximized_is_guessed: bool,
    from_file: bool,
    saved: Spot,
    /// What is saved of the window outside full screen.
    under: Spot,
    /// The screen it is saved as full screen on.
    full_screen: Option<Option<String>>,
    seen: Option<Seen>,
}

#[derive(Debug, Clone)]
struct Seen {
    last: Spot,
    /// The last report from outside full screen, if the screens have not changed since.
    outside: Spot,
    screens: Vec<Screen>,
}

impl RememberedSpot {
    /// `saved` is what the file says, `opened` what the platform reports for the window just
    /// opened.
    #[must_use]
    pub fn new(saved: Option<Spot>, opened: Spot, maximized_is_guessed: bool) -> Self {
        let from_file = saved.is_some();
        let mut spot = Self {
            maximized_is_guessed,
            from_file,
            saved: opened.clone(),
            under: opened.clone(),
            full_screen: None,
            seen: None,
        };
        match saved {
            Some(saved) => {
                // The file has one state: what was under full screen is not in it.
                if saved.state == FrameState::Fullscreen {
                    spot.full_screen = Some(saved.display.clone());
                }
                spot.under = Spot {
                    state: match saved.state {
                        FrameState::Fullscreen => FrameState::Windowed,
                        state => state,
                    },
                    ..saved
                };
            }
            None => spot.start(opened),
        }
        spot.publish();
        spot
    }

    /// With no file, the window as it opened. Nobody chose it, so a guess does not maximise it.
    fn start(&mut self, opened: Spot) {
        self.full_screen = (opened.state == FrameState::Fullscreen).then(|| opened.display.clone());
        let chosen = match opened.state {
            FrameState::Maximized if !self.maximized_is_guessed => FrameState::Maximized,
            _ => FrameState::Windowed,
        };
        self.under = Spot {
            state: chosen,
            ..opened
        };
    }

    #[must_use]
    pub fn saved(&self) -> &Spot {
        &self.saved
    }

    fn publish(&mut self) {
        self.saved = match &self.full_screen {
            Some(display) => Spot {
                display: display.clone(),
                state: FrameState::Fullscreen,
                ..self.under.clone()
            },
            None => self.under.clone(),
        };
    }

    /// Takes a report of a window that has stayed put, and the screens there are.
    pub fn observe(&mut self, now: Spot, screens: &[Screen]) -> &Spot {
        let full = now.state == FrameState::Fullscreen;
        let mut outside = now.clone();
        match self.seen.take() {
            None if !self.from_file => self.start(now.clone()),
            Some(seen) if same_screens(&seen.screens, screens) => {
                if full {
                    outside = seen.outside;
                    if seen.last != now {
                        self.full_screen = Some(now.display.clone());
                    }
                } else {
                    if seen.last.state == FrameState::Fullscreen {
                        self.full_screen = None;
                    }
                    if self.changed_by_person(&seen.outside, &now) {
                        self.take(&seen.outside, &now);
                    }
                }
            }
            _ => {}
        }
        self.seen = Some(Seen {
            last: now,
            outside,
            screens: screens.to_vec(),
        });
        self.publish();
        &self.saved
    }

    /// Whether what differs between two reports from outside full screen is the person's doing.
    fn changed_by_person(&self, was: &Spot, now: &Spot) -> bool {
        (was.frame, &was.display) != (now.frame, &now.display)
            || (!self.maximized_is_guessed && was.state != now.state)
    }

    /// Saves the person's change, reported from outside full screen.
    fn take(&mut self, was: &Spot, now: &Spot) {
        let unproven =
            self.maximized_is_guessed && now.state == FrameState::Maximized && same_size(was, now);
        if !unproven {
            self.under.state = now.state;
        }
        // A maximised window keeps the frame it returns to.
        if self.under.state == FrameState::Windowed {
            self.under.frame = now.frame;
        }
        self.under.display.clone_from(&now.display);
        self.full_screen = None;
    }

    /// Takes a report that may be in the middle of an animation, as at a quit: a move or full
    /// screen counts, a size on its way somewhere does not.
    pub fn observe_unsettled(&mut self, now: Spot, screens: &[Screen]) -> &Spot {
        let counts = self.seen.as_ref().is_some_and(|seen| {
            now.state == FrameState::Fullscreen || same_size(&seen.outside, &now)
        });
        if counts {
            self.observe(now, screens);
        }
        &self.saved
    }
}

fn same_size(a: &Spot, b: &Spot) -> bool {
    (a.frame.width, a.frame.height) == (b.frame.width, b.frame.height)
}

/// Their order says only which is the primary one.
fn same_screens(a: &[Screen], b: &[Screen]) -> bool {
    let has = |screen: &Screen| {
        a.iter()
            .any(|was| (&was.uuid, was.bounds) == (&screen.uuid, screen.bounds))
    };
    a.len() == b.len() && b.iter().all(has)
}

#[cfg(test)]
mod tests {
    use super::*;

    mod rule;

    const DEFAULT: (i32, i32) = (1200, 800);

    fn screen(uuid: &str, visible: [i32; 4]) -> Screen {
        Screen {
            uuid: Some(uuid.to_owned()),
            bounds: visible.into(),
            visible: visible.into(),
        }
    }

    fn window(display: &str, frame: [i32; 4]) -> PersistedWindow {
        PersistedWindow {
            display: Some(display.to_owned()),
            frame: Some(frame.into()),
            ..PersistedWindow::default()
        }
    }

    #[test]
    fn a_window_is_never_restored_outside_the_screens() {
        let screens = [
            screen("a", [0, 25, 1440, 875]),
            screen("b", [1440, 0, 1920, 1080]),
        ];
        let placed = |window| {
            place(&[window], &screens, DEFAULT)
                .first()
                .map(|at| (at.screen, <[i32; 4]>::from(at.frame)))
        };
        // Back on its own screen as it was.
        let there = window("b", [1500, 60, 1220, 780]);
        assert_eq!(placed(there), Some((1, [1500, 60, 1220, 780])));
        // The screen is smaller now, or was rearranged.
        let large = window("a", [900, 700, 2000, 1500]);
        assert_eq!(placed(large), Some((0, [0, 25, 1440, 875])));
        let moved = window("b", [-3000, 5000, 1000, 600]);
        assert_eq!(placed(moved), Some((1, [1440, 480, 1000, 600])));
        // Nonsense from a damaged file.
        let huge = window("a", [i32::MAX, i32::MIN, i32::MAX, -1]);
        assert_eq!(placed(huge), Some((0, [0, 25, 1440, 420])));

        // Screen gone: the primary one, same size, one behind the other.
        let gone = [
            window("c", [4000, 0, 1000, 600]),
            window("c", [4000, 0, 1000, 600]),
        ];
        let frames: Vec<[i32; 4]> = place(&gone, &screens, DEFAULT)
            .iter()
            .map(|at| at.frame.into())
            .collect();
        assert_eq!(frames, [[220, 162, 1000, 600], [248, 190, 1000, 600]]);
        assert!(place(&gone, &[], DEFAULT).is_empty());

        let mut full = window("b", [1500, 60, 1220, 780]);
        full.state = FrameState::Fullscreen;
        let placed = place(&[full], &screens, DEFAULT);
        assert_eq!(
            placed.first().map(|at| (at.state, at.frame)),
            Some((FrameState::Fullscreen, [1500, 60, 1220, 780].into()))
        );
    }
}
