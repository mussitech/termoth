//! What is saved about a window, case by case, with the values each platform reports.

use super::screen;
use crate::window_frame::{Frame, FrameState, RememberedSpot, Screen, Spot};

use FrameState::{Fullscreen, Maximized, Windowed};

const GUESSED: bool = true;
const REAL: bool = false;
const NORMAL: [i32; 4] = [100, 60, 900, 600];
const MOVED: [i32; 4] = [140, 90, 900, 600];
const SMALL: [i32; 4] = [80, 80, 700, 500];
/// All of the visible area of screen "a", and of it moved by a few pixels.
const FILLS: [i32; 4] = [0, 25, 1440, 875];
const NUDGED: [i32; 4] = [9, 25, 1440, 875];
const LARGE: [i32; 4] = [0, 0, 2000, 1400];

fn at(display: &str, frame: [i32; 4], state: FrameState) -> Spot {
    Spot {
        frame: frame.into(),
        display: Some(display.to_owned()),
        state,
    }
}

/// What macOS reports outside full screen: maximised is having the visible area's size.
fn mac(display: &str, frame: [i32; 4], screens: &[Screen]) -> Spot {
    let [_, _, width, height] = frame;
    let fills = screens.iter().any(|screen| {
        screen.uuid.as_deref() == Some(display)
            && (screen.visible.width, screen.visible.height) == (width, height)
    });
    at(display, frame, if fills { Maximized } else { Windowed })
}

enum How {
    Settled,
    Quit,
}

/// A report, the screens then, and what is saved after it.
type Step<'a> = (How, Spot, &'a [Screen], Spot);

fn seen<'a>(report: &Spot, screens: &'a [Screen], saved: &Spot) -> Step<'a> {
    (How::Settled, report.clone(), screens, saved.clone())
}

fn quit<'a>(report: &Spot, screens: &'a [Screen], saved: &Spot) -> Step<'a> {
    (How::Quit, report.clone(), screens, saved.clone())
}

fn check(case: &str, guessed: bool, file: Option<&Spot>, steps: &[Step<'_>]) {
    let opened = steps[0].1.clone();
    let mut kept = RememberedSpot::new(file.cloned(), opened, guessed);
    for (step, (how, report, screens, saved)) in steps.iter().enumerate() {
        let now = match how {
            How::Settled => kept.observe(report.clone(), screens),
            How::Quit => kept.observe_unsettled(report.clone(), screens),
        };
        assert_eq!(now, saved, "{case}, step {step}");
    }
}

#[test]
fn only_the_person_changes_what_is_saved() {
    let one = |visible| {
        let mut screen = screen("a", [0, 0, 1440, 900]);
        screen.visible = Frame::from(visible);
        vec![screen]
    };
    let a = one(FILLS);
    let docked = one([0, 25, 1440, 800]);
    let b = vec![screen("b", [0, 0, 1920, 1080])];
    let two = vec![a[0].clone(), screen("b", [1440, 0, 1920, 1080])];
    let twins = vec![a[0].clone(), screen("b", [1440, 25, 1440, 875])];

    let normal = at("a", NORMAL, Windowed);
    let maximised = at("a", NORMAL, Maximized);
    let large = at("gone", LARGE, Windowed);
    let full = at("a", NORMAL, Fullscreen);
    let shrunk = mac("a", FILLS, &a);

    let on = |frame, screens: &[Screen]| mac("a", frame, screens);
    let windowed = |frame| at("a", frame, Windowed);

    check(
        "maximise, then restore",
        GUESSED,
        Some(&normal),
        &[
            seen(&on(NORMAL, &a), &a, &normal),
            seen(&on(FILLS, &a), &a, &maximised),
            seen(&on(SMALL, &a), &a, &windowed(SMALL)),
        ],
    );
    for (case, screens, b_frame) in [
        ("dragged to a larger screen", &two, [1600, 40, 1440, 875]),
        ("dragged to a twin screen", &twins, [1440, 25, 1440, 875]),
    ] {
        let dragged = mac("b", b_frame, screens);
        // Where it still fills the screen it stays maximised, with its frame to return to.
        let after = match dragged.state {
            Maximized => at("b", NORMAL, Maximized),
            _ => dragged.clone(),
        };
        let resized = mac("b", [1600, 40, 900, 600], screens);
        check(
            case,
            GUESSED,
            Some(&maximised),
            &[
                seen(&on(FILLS, screens), screens, &maximised),
                seen(&dragged, screens, &after),
                seen(&resized, screens, &resized),
            ],
        );
    }
    check(
        "only the Dock changes, then a move",
        GUESSED,
        Some(&maximised),
        &[
            seen(&on(FILLS, &a), &a, &maximised),
            seen(&on(FILLS, &docked), &docked, &maximised),
            seen(&on(NUDGED, &docked), &docked, &windowed(NUDGED)),
        ],
    );
    for (case, changed) in [
        ("screen unplugged", &b),
        ("screen scaled", &vec![screen("a", [0, 0, 1280, 800])]),
    ] {
        let thrown = mac(
            changed[0].uuid.as_deref().unwrap_or_default(),
            SMALL,
            changed,
        );
        let next = Spot {
            frame: MOVED.into(),
            ..thrown.clone()
        };
        check(
            case,
            GUESSED,
            Some(&maximised),
            &[
                seen(&on(FILLS, &a), &a, &maximised),
                seen(&thrown, changed, &maximised),
                seen(&next, changed, &next),
            ],
        );
    }
    check(
        "shrunk to fit, untouched, then moved",
        GUESSED,
        Some(&large),
        &[
            seen(&shrunk, &a, &large),
            seen(&on(FILLS, &docked), &docked, &large),
            seen(&on(NUDGED, &a), &a, &windowed(NUDGED)),
        ],
    );
    let gone = at("gone", [4000, 0, 800, 600], Windowed);
    check(
        "the saved screen is forgotten only once moved",
        GUESSED,
        Some(&gone),
        &[
            seen(&on(NORMAL, &a), &a, &gone),
            seen(&on(NORMAL, &a), &a, &gone),
            seen(&on(MOVED, &a), &a, &windowed(MOVED)),
            seen(&on(NORMAL, &a), &a, &normal),
        ],
    );

    for (case, file, under) in [
        ("full screen over normal", &normal, NORMAL),
        ("full screen over maximised", &maximised, FILLS),
        ("full screen over shrunk", &large, FILLS),
    ] {
        let filled = at("a", under, Fullscreen);
        let covered = Spot {
            display: Some("a".to_owned()),
            state: Fullscreen,
            ..file.clone()
        };
        check(
            case,
            GUESSED,
            Some(file),
            &[
                seen(&on(under, &a), &a, file),
                seen(&filled, &a, &covered),
                seen(&filled, &docked, &covered),
                seen(&on(under, &docked), &docked, file),
            ],
        );
    }
    check(
        "opened in full screen from the file, then left",
        GUESSED,
        Some(&full),
        &[seen(&full, &a, &full), seen(&on(NORMAL, &a), &a, &normal)],
    );

    check(
        "the window system ignores maximise",
        REAL,
        Some(&maximised),
        &[
            seen(&windowed(SMALL), &a, &maximised),
            seen(&windowed(MOVED), &a, &windowed(MOVED)),
        ],
    );
    check(
        "first position 2 px off",
        REAL,
        Some(&normal),
        &[
            seen(&windowed([102, 60, 900, 600]), &a, &normal),
            seen(&windowed([102, 60, 900, 600]), &a, &normal),
        ],
    );
    check(
        "maximise and restore with the same frame",
        REAL,
        Some(&normal),
        &[
            seen(&normal, &a, &normal),
            seen(&maximised, &a, &maximised),
            seen(&normal, &a, &normal),
        ],
    );
    // X11 reports the whole screen as the frame of a full screen window.
    let x11_full = at("a", [0, 0, 1440, 900], Fullscreen);
    check(
        "shrunk, full screen and back on X11",
        REAL,
        Some(&large),
        &[
            seen(&windowed(FILLS), &a, &large),
            seen(
                &x11_full,
                &a,
                &Spot {
                    display: Some("a".to_owned()),
                    state: Fullscreen,
                    ..large.clone()
                },
            ),
            seen(&windowed(FILLS), &a, &large),
        ],
    );
    let default = windowed(FILLS);
    check(
        "no file, opened at the visible size",
        GUESSED,
        None,
        &[
            seen(&shrunk, &a, &default),
            seen(&on(FILLS, &docked), &docked, &default),
        ],
    );

    let other = mac("b", SMALL, &b);
    check(
        "quit while a size is on its way, then in full screen",
        GUESSED,
        Some(&normal),
        &[
            seen(&on(NORMAL, &a), &a, &normal),
            seen(&other, &b, &normal),
            quit(&mac("b", [0, 0, 1700, 990], &b), &b, &normal),
            quit(
                &at("b", SMALL, Fullscreen),
                &b,
                &at("b", NORMAL, Fullscreen),
            ),
        ],
    );
    check(
        "quit right after a move",
        GUESSED,
        Some(&normal),
        &[
            seen(&on(NORMAL, &a), &a, &normal),
            quit(&on(MOVED, &a), &a, &windowed(MOVED)),
        ],
    );
}
