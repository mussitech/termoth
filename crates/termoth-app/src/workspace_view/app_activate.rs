//! Another start of the app asking this one to come to the front.

use gpui::{App, WindowHandle};

use super::WorkspaceView;
use super::app_quit::bring_forward;

/// The app's window.
#[must_use]
pub fn workspace_window(cx: &App) -> Option<WindowHandle<WorkspaceView>> {
    cx.windows()
        .into_iter()
        .find_map(|window| window.downcast::<WorkspaceView>())
}

/// Answers another start: `true` when this app stays, its window put in front if `raise`.
/// `false` when there is none to show or a quit goes on, so that the other start waits for this
/// process to end and takes its place.
pub fn activate_app(raise: bool, cx: &mut App) -> bool {
    // A new window, when another start is to ask for one, is opened here.
    workspace_window(cx).is_some_and(|window| {
        window
            .update(cx, |view, window, cx| {
                let stays = !view.leaving && !view.is_quit_under_way();
                if stays && raise {
                    bring_forward(window, cx);
                }
                stays
            })
            .unwrap_or(false)
    })
}
