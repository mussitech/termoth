//! Where a window is on the screen: put back at start, and kept for the layout file.
//!
//! Saved frames are in the coordinates the platform opens windows with: on macOS they count from
//! the window's own screen, so a frame goes with its screen.

use std::time::Duration;

use gpui::{
    App, Bounds, Context, DisplayId, Pixels, Subscription, Task, Window, WindowBounds,
    WindowOptions, WindowVisibility, point, px, size,
};

use super::WorkspaceView;
use crate::app_model::AppModel;
use crate::state_persist::PersistedWindow;
use crate::window_frame::{self, Frame, FrameState, RememberedSpot, Screen, Spot};

/// GPUI has no maximised window of macOS's own: it compares sizes.
const MAXIMIZED_IS_GUESSED: bool = cfg!(target_os = "macos");

/// How long a window must stay put before its place is taken, so that a drag or the system's
/// animation is not written step by step.
const SETTLE: Duration = Duration::from_millis(500);

/// One window's place, as it goes into the file.
pub(super) struct WindowPlace {
    spot: RememberedSpot,
    settle: Option<Task<()>>,
    _bounds_sub: Subscription,
    _displays_sub: Subscription,
}

impl WindowPlace {
    /// `saved` is what the file says of this window, now open.
    pub(super) fn watch(
        saved: Option<&PersistedWindow>,
        window: &mut Window,
        cx: &mut Context<WorkspaceView>,
    ) -> Self {
        let bounds_sub = cx.observe_window_bounds(window, WorkspaceView::place_moved);
        // Screens can change under a window that stays: without this, the person's next move
        // would be taken for the system's.
        let (view, handle) = (cx.weak_entity(), window.window_handle());
        let displays_sub = cx.observe_displays(move |_, cx| {
            let view = view.clone();
            cx.defer(move |cx| {
                // A window that has closed has no place to keep.
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| view.place_moved(window, cx))
                });
            });
        });
        // A state without a frame is a damaged entry: nothing of it is kept.
        let saved = saved.and_then(|saved| {
            saved.frame.map(|frame| Spot {
                frame,
                display: saved.display.clone(),
                state: saved.state,
            })
        });
        let spot = RememberedSpot::new(saved, spot_of(window, cx), MAXIMIZED_IS_GUESSED);
        Self {
            spot,
            // The platform may report nothing after opening: the starting point is taken anyway.
            settle: Some(settling(window, cx)),
            _bounds_sub: bounds_sub,
            _displays_sub: displays_sub,
        }
    }
}

/// Takes the place once the window has stayed put.
fn settling(window: &mut Window, cx: &mut Context<WorkspaceView>) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        cx.background_executor().timer(SETTLE).await;
        // A window that has closed has no place to keep.
        let _ = this.update_in(cx, |this, window, cx| this.take_place(true, window, cx));
    })
}

impl WorkspaceView {
    fn place_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.place.settle = Some(settling(window, cx));
    }

    /// Takes where the window is now, without waiting for it to stay put.
    pub(super) fn observe_place(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.take_place(false, window, cx);
    }

    fn take_place(&mut self, settled: bool, window: &Window, cx: &mut Context<Self>) {
        // A minimised window on Windows or X11 no longer says it is maximised, and nobody can
        // move it.
        if MAXIMIZED_IS_GUESSED || window.visibility() != WindowVisibility::Hidden {
            let (now, screens) = (spot_of(window, cx), screens_now(cx));
            let spot = &mut self.win.place.spot;
            if settled {
                spot.observe(now, &screens);
            } else {
                spot.observe_unsettled(now, &screens);
            }
        }
        self.keep_place(cx);
    }

    /// Gives the model this window's place, and saves when it differs from the one it had.
    pub(super) fn keep_place(&self, cx: &mut Context<Self>) {
        let kept = self.win.place.spot.saved();
        // The model names it.
        let record = PersistedWindow {
            frame: Some(kept.frame),
            state: kept.state,
            display: kept.display.clone(),
            sidebar_open: Some(self.win.sidebar_open),
            ..PersistedWindow::default()
        };
        let key = self.win.key;
        let changed = self
            .app
            .model
            .update(cx, |model, _| model.set_place(key, record));
        if changed {
            self.autosave_layout(cx);
        }
    }
}

/// Opens the next restored window where the file says it was, on a screen there is now. Without
/// a saved place, `options` stay as they are.
pub fn restore_window_place(options: &mut WindowOptions, cx: &mut App) {
    let model = AppModel::shared(cx);
    let app = model.read(cx);
    let Some(saved) = app.next_restored().cloned() else {
        return;
    };
    // Placed all together, the front one first, so that none is put on another.
    let mut all = app.opened().windows.clone();
    all.sort_by_key(|window| window.order);
    let Some(default_size) = options.window_bounds.map(|bounds| {
        let frame = frame_of(bounds.get_bounds());
        (frame.width, frame.height)
    }) else {
        return;
    };
    if saved.frame.is_none() && all.len() == 1 {
        return;
    }
    let (ids, screens): (Vec<DisplayId>, Vec<Screen>) = displays_now(cx).into_iter().unzip();
    let placements = window_frame::place(&all, &screens, default_size);
    let mine = all.iter().position(|window| window.id == saved.id);
    let Some(placed) = mine.and_then(|at| placements.get(at)) else {
        return;
    };
    let Frame {
        x,
        y,
        width,
        height,
    } = placed.frame;
    let bounds = Bounds::new(
        point(px(x as f32), px(y as f32)),
        size(px(width as f32), px(height as f32)),
    );
    options.window_bounds = Some(match placed.state {
        FrameState::Windowed => WindowBounds::Windowed(bounds),
        FrameState::Maximized => WindowBounds::Maximized(bounds),
        FrameState::Fullscreen => WindowBounds::Fullscreen(bounds),
    });
    options.display_id = ids.get(placed.screen).copied();
}

/// The screens there are, the primary one first.
fn displays_now(cx: &App) -> Vec<(DisplayId, Screen)> {
    let primary = cx.primary_display().map(|display| display.id());
    let mut displays = cx.displays();
    displays.sort_by_key(|display| Some(display.id()) != primary);
    displays
        .into_iter()
        .map(|display| {
            let screen = Screen {
                uuid: display.uuid().ok().map(|uuid| uuid.to_string()),
                bounds: frame_of(display.bounds()),
                visible: frame_of(display.visible_bounds()),
            };
            (display.id(), screen)
        })
        .collect()
}

fn screens_now(cx: &App) -> Vec<Screen> {
    displays_now(cx)
        .into_iter()
        .map(|(_, screen)| screen)
        .collect()
}

/// Whole pixels, so that a fraction never changes the file by itself.
fn frame_of(bounds: Bounds<Pixels>) -> Frame {
    let whole = |value: Pixels| f32::from(value).round() as i32;
    Frame {
        x: whole(bounds.origin.x),
        y: whole(bounds.origin.y),
        width: whole(bounds.size.width),
        height: whole(bounds.size.height),
    }
}

fn spot_of(window: &Window, cx: &App) -> Spot {
    Spot {
        frame: frame_of(window.window_bounds().get_bounds()),
        display: window
            .display(cx)
            .and_then(|display| display.uuid().ok())
            .map(|uuid| uuid.to_string()),
        state: state_of(window),
    }
}

fn state_of(window: &Window) -> FrameState {
    // X11 reports full screen here only, not in the bounds.
    if window.is_fullscreen() {
        return FrameState::Fullscreen;
    }
    match window.window_bounds() {
        WindowBounds::Fullscreen(_) => FrameState::Fullscreen,
        WindowBounds::Maximized(_) => FrameState::Maximized,
        // macOS never reports a maximised window in its bounds.
        WindowBounds::Windowed(_) if window.is_maximized() => FrameState::Maximized,
        WindowBounds::Windowed(_) => FrameState::Windowed,
    }
}
