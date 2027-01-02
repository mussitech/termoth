//! Another start of the app asking this one to come to the front.

use gpui::App;

use super::WorkspaceView;
use super::app_quit::bring_forward;

/// Puts the window in front. `false` when there is none to show or it is quitting, so that the
/// other start waits for this process to end and takes its place.
pub fn activate_app(cx: &mut App) -> bool {
    // A new window, when another start is to ask for one, is opened here.
    let window = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<WorkspaceView>());
    window.is_some_and(|window| {
        window
            .update(cx, |view, window, cx| {
                if !view.leaving {
                    bring_forward(window, cx);
                }
                !view.leaving
            })
            .unwrap_or(false)
    })
}
