//! Quitting as a person does it: one question at most, the layout saved, then every terminal and
//! the daemon ended. A crash, a kill, the app restarting itself and the system shutting the
//! session down end nothing.

use gpui::{App, Context, Window};

use super::WorkspaceView;
use super::workspace_close::CloseTarget;
use crate::ask_before_closing::AskBeforeClosing;

/// Quits for a person: the shortcut, the menu and the close buttons.
// shortcut: the macOS Dock's Quit and a scripted quit terminate the app without coming here, so
// they ask nothing and end nothing; take them over once gpui reports `applicationShouldTerminate`.
pub fn request_quit(cx: &mut App) {
    // Deferred: a caller may be inside an update of the window.
    cx.defer(|cx| {
        let window = cx
            .windows()
            .into_iter()
            .find_map(|window| window.downcast::<WorkspaceView>());
        let asked = window.is_some_and(|window| {
            window
                .update(cx, |view, window, cx| {
                    window.activate_window();
                    view.quit_from_window(window, cx);
                })
                .is_ok()
        });
        if !asked {
            cx.quit();
        }
    });
}

impl WorkspaceView {
    /// Makes the window's close button a quit request.
    pub(super) fn quit_on_window_close(window: &Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            // A view that is gone has nothing to ask about.
            view.update(cx, |this, cx| this.quit_from_window(window, cx))
                .is_err()
        });
    }

    fn quit_from_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.leaving || self.is_quit_pending() {
            return;
        }
        self.workspace_close = None;
        self.workspace_close_check = None;
        if !self.daemon.accepts_pane_ops() {
            self.leave(false, cx);
        } else if self.ask_before_closing() == AskBeforeClosing::Never {
            self.leave(true, cx);
        } else {
            self.check_close(CloseTarget::Quit, window, cx);
        }
        cx.notify();
    }

    /// Saves the layout and quits. With `end_terminals`, they and the daemon end first, unless
    /// another app uses it.
    pub(super) fn leave(&mut self, end_terminals: bool, cx: &mut Context<Self>) {
        self.leaving = true;
        self.workspace_close = None;
        self.workspace_close_check = None;
        self.autosave_layout();
        self.save_before_quit();
        if !end_terminals {
            cx.quit();
            return;
        }
        // The terminals end from here on, and the saved layout must keep their tabs.
        self.ui_state_saver = None;
        // Bounded: a daemon that does not answer holds the quit for a moment only.
        let ended = self.daemon.end_everything();
        cx.spawn(async move |_, cx| {
            let _ = ended.await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}
