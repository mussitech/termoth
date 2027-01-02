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
/// Who changed it has one rule. A change is the person's when it differs from the last settled
/// report and the same screens, of the same size, are still there. The rest is not theirs:
/// - the first settled report after opening, wherever it put the window, is the starting point;
/// - a change reported along with a screen that came, left or changed is the system's;
/// - a visible area (Dock, menu bar, taskbar) says nothing either way.
///
/// A person's change saves the state reported with it, except that full screen only covers what
/// was chosen under it, and a maximised guessed from a size that did not change is not taken.
// shortcut: plain values cannot tell who moved a window, so a move the system reports after the
// new screens settled counts as the person's; ask the platform for it when GPUI reports drags.
#[derive(Debug, Clone)]
pub struct RememberedSpot {
    saved: Spot,
    /// Whether the person's window is maximised when it is not full screen.
    maximized: bool,
    from_file: bool,
    /// The last settled report and the screens it was made on.
    seen: Option<(Spot, Vec<Screen>)>,
    maximized_by_size: bool,
}

impl RememberedSpot {
    /// `saved` is what the file says, `opened` what the platform reports for the window just
    /// opened. `maximized_by_size` is whether it calls any window of the visible area's size
    /// maximised.
    #[must_use]
    pub fn new(saved: Option<Spot>, opened: Spot, maximized_by_size: bool) -> Self {
        let from_file = saved.is_some();
        let saved = saved.unwrap_or(opened);
        Self {
            maximized: saved.state == FrameState::Maximized,
            from_file,
            saved,
            seen: None,
            maximized_by_size,
        }
    }

    #[must_use]
    pub fn saved(&self) -> &Spot {
        &self.saved
    }

    /// Takes a report of a window that has stayed put, and the screens there are.
    pub fn observe(&mut self, now: Spot, screens: &[Screen]) -> &Spot {
        match &self.seen {
            None if !self.from_file => {
                self.saved = now.clone();
                // Nobody has chosen yet, so a guess is no reason to call it maximised.
                self.take_state(now.state, self.maximized_by_size);
            }
            Some((was, on)) if *was != now && same_screens(on, screens) => {
                let guess = self.maximized_by_size && same_size(was, &now);
                self.take_state(now.state, guess);
                // A maximised or full screen window keeps the frame it returns to.
                if self.saved.state == FrameState::Windowed {
                    self.saved.frame = now.frame;
                }
                self.saved.display.clone_from(&now.display);
            }
            _ => {}
        }
        self.seen = Some((now, screens.to_vec()));
        &self.saved
    }

    fn take_state(&mut self, reported: FrameState, guess: bool) {
        if reported != FrameState::Fullscreen && !(guess && reported == FrameState::Maximized) {
            self.maximized = reported == FrameState::Maximized;
        }
        self.saved.state = match reported {
            FrameState::Fullscreen => FrameState::Fullscreen,
            _ if self.maximized => FrameState::Maximized,
            _ => FrameState::Windowed,
        };
    }

    /// Takes a report that may be in the middle of an animation, as at a quit: a move counts,
    /// a size on its way somewhere does not.
    pub fn observe_unsettled(&mut self, now: Spot, screens: &[Screen]) -> &Spot {
        let Some((was, _)) = &self.seen else {
            return &self.saved;
        };
        if same_size(was, &now) {
            let mut settled = self.clone();
            settled.observe(now, screens);
            (self.saved, self.maximized) = (settled.saved, settled.maximized);
        } else if now.state == FrameState::Fullscreen {
            self.saved.state = now.state;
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
    fn the_saved_screen_is_forgotten_only_once_the_person_moves_the_window() {
        let screens = [screen("a", [0, 25, 1440, 875])];
        let spot = |display, x| at(display, [x, 0, 800, 600], FrameState::Windowed);
        let mut kept = RememberedSpot::new(Some(spot("gone", 4000)), spot("a", 100), false);
        assert_eq!(kept.observe(spot("a", 100), &screens), &spot("gone", 4000));
        assert_eq!(kept.observe(spot("a", 120), &screens), &spot("a", 120));
        // Back where it opened is still where the person put it.
        assert_eq!(kept.observe(spot("a", 100), &screens), &spot("a", 100));
    }

    fn at(display: &str, frame: [i32; 4], state: FrameState) -> Spot {
        Spot {
            frame: frame.into(),
            display: Some(display.to_owned()),
            state,
        }
    }

    #[test]
    fn only_the_person_changes_what_is_saved() {
        let screens = [screen("a", [0, 25, 1440, 875])];
        let mut docked = screens.clone();
        docked[0].visible = [0, 25, 1440, 800].into();
        let large = at("gone", [0, 0, 2000, 1400], FrameState::Windowed);
        // Shrunk to fit, which reads as maximised, and then placed 2 px off by the system.
        let shrunk = |x| at("a", [x, 25, 1440, 875], FrameState::Maximized);
        let mut kept = RememberedSpot::new(Some(large.clone()), shrunk(0), true);
        assert_eq!(kept.observe(shrunk(2), &screens), &large);
        assert_eq!(kept.observe(shrunk(2), &docked), &large);
        // The visible area changed before; the move is still the person's, the state is not.
        let moved = at("a", [9, 25, 1440, 875], FrameState::Windowed);
        assert_eq!(kept.observe(moved.clone(), &docked), &moved);

        // A screen that leaves moves the window: nothing changes.
        let other = [screen("b", [0, 0, 1920, 1080])];
        let thrown = at("b", [50, 50, 800, 600], FrameState::Windowed);
        assert_eq!(kept.observe(thrown, &other), &moved);

        // Quitting mid-animation keeps the normal frame, and full screen is not lost.
        let growing = at("b", [0, 0, 1700, 990], FrameState::Windowed);
        assert_eq!(kept.observe_unsettled(growing, &other), &moved);
        let filling = at("b", [0, 0, 1920, 1080], FrameState::Fullscreen);
        let full = Spot {
            state: FrameState::Fullscreen,
            ..moved
        };
        assert_eq!(kept.observe_unsettled(filling, &other), &full);
    }

    #[test]
    fn a_maximised_window_taken_to_another_screen_is_saved_as_it_then_is() {
        let screens = [
            screen("a", [0, 25, 1440, 875]),
            screen("b", [1440, 0, 1920, 1080]),
        ];
        let full = at("a", [0, 25, 1440, 875], FrameState::Maximized);
        let opening = Some(at("a", [80, 60, 900, 600], FrameState::Maximized));
        let mut kept = RememberedSpot::new(opening, full.clone(), true);
        kept.observe(full, &screens);
        // Dragged to the other screen: same size, which no longer fills the visible area.
        let dragged = at("b", [1600, 40, 1440, 875], FrameState::Windowed);
        assert_eq!(kept.observe(dragged.clone(), &screens), &dragged);
        let resized = at("b", [1600, 40, 900, 600], FrameState::Windowed);
        assert_eq!(kept.observe(resized.clone(), &screens), &resized);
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
