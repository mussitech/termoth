//! Dragging the window by the title bar.
//!
//! On macOS a press only arms: a move turns it into a drag, so that what is under the pointer can
//! still be clicked. Elsewhere the press on the bar hands the window to the system at once.

use gpui::{App, ClickEvent, Window};

#[cfg(target_os = "macos")]
mod armed {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{App, Global, Task, Window};
    use termoth_macos::WindowDrag;

    const FOLLOW_EVERY: Duration = Duration::from_millis(8);

    #[derive(Default)]
    struct Armed {
        drag: Option<Rc<RefCell<WindowDrag>>>,
        /// Dropped, and so stopped, by the next press.
        _follow: Option<Task<()>>,
    }

    impl Global for Armed {}

    pub(super) fn press(window: &Window, cx: &mut App) {
        let drag = (!window.is_fullscreen())
            .then(WindowDrag::arm)
            .flatten()
            .map(|drag| Rc::new(RefCell::new(drag)));
        let follow = drag.clone().map(|drag| {
            let timer = cx.background_executor().clone();
            // Outside any update of the app: moving the window calls back into GPUI.
            cx.spawn(async move |_| {
                loop {
                    timer.timer(FOLLOW_EVERY).await;
                    if !drag.try_borrow_mut().is_ok_and(|mut drag| drag.follow()) {
                        break;
                    }
                }
            })
        });
        cx.set_global(Armed {
            drag,
            _follow: follow,
        });
    }

    pub(super) fn was_drag(cx: &App) -> bool {
        cx.try_global::<Armed>()
            .and_then(|armed| armed.drag.as_ref())
            .is_some_and(|drag| drag.try_borrow().is_ok_and(|drag| drag.dragged()))
    }
}

/// A press on an empty part of the bar.
pub fn press_bar(window: &mut Window, cx: &mut App) {
    #[cfg(target_os = "macos")]
    armed::press(window, cx);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = cx;
        window.start_window_move();
    }
}

/// A press on a control that a click opens and a move drags the window by.
pub fn press_control(window: &Window, cx: &mut App) {
    #[cfg(target_os = "macos")]
    armed::press(window, cx);
    #[cfg(not(target_os = "macos"))]
    let _ = (window, cx);
}

/// Whether the press behind this click dragged the window instead.
#[must_use]
pub fn took_click(event: &ClickEvent, cx: &App) -> bool {
    // The event's own positions cover a drag that ended before it was followed once: the window
    // has not moved then.
    #[cfg(target_os = "macos")]
    return match event {
        ClickEvent::Mouse(mouse) => {
            (mouse.up.position - mouse.down.position).magnitude() > termoth_macos::DRAG_THRESHOLD
                || armed::was_drag(cx)
        }
        _ => false,
    };
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (event, cx);
        false
    }
}

/// The second press of a double click on the bar.
pub fn double_click(window: &Window) {
    // macOS does what the person's setting says; zoom is its default.
    #[cfg(target_os = "macos")]
    window.titlebar_double_click();
    #[cfg(not(target_os = "macos"))]
    window.zoom_window();
}
