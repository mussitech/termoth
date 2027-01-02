//! Quitting as a person does it: one question at most, the layout saved, then every terminal and
//! the daemon ended. A crash, a kill, the app restarting itself and the system shutting the
//! session down end nothing.

use gpui::{App, Context, Window};

use super::WorkspaceView;
use super::app_activate::workspace_window;
use super::workspace_close::CloseTarget;
use crate::state_persist::UiStateSaver;

/// Quits for a person: the shortcut, the menu, the close buttons and, on macOS, the Dock's Quit
/// and a scripted quit.
pub fn request_quit(cx: &mut App) {
    // Deferred: a caller may be inside an update of the window.
    cx.defer(|cx| {
        // One quit question at a time: the window that has it gets the request.
        let pending = cx
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<WorkspaceView>())
            .find(|window| window.read(cx).is_ok_and(WorkspaceView::is_quit_pending));
        let window = pending.or_else(|| workspace_window(cx));
        let asked = window.is_some_and(|window| {
            window
                .update(cx, |view, window, cx| {
                    view.quit_from_window(window, cx);
                })
                .is_ok()
        });
        if !asked {
            cx.quit();
        }
    });
}

/// Puts the window in front for a question: hidden, minimised or behind another app.
pub(super) fn bring_forward(window: &Window, cx: &App) {
    #[cfg(target_os = "macos")]
    if let Some(main_thread) = objc2::MainThreadMarker::new() {
        objc2_app_kit::NSApplication::sharedApplication(main_thread).unhide(None);
    }
    cx.activate(true);
    window.activate_window();
}

impl WorkspaceView {
    /// Makes the close button of the only window a quit request, and of one of several the
    /// closing of that window.
    pub(super) fn quit_on_window_close(window: &Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            // A view that is gone has nothing to ask about.
            view.update(cx, |this, cx| this.close_from_window(window, cx))
                .is_err()
        });
    }

    fn close_from_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.model.read(cx).windows().len() <= 1 {
            self.quit_from_window(window, cx);
        } else if self.is_asking_to_close_window() || self.is_quit_pending() {
            bring_forward(window, cx);
        } else {
            self.request_close(CloseTarget::Window, window, cx);
        }
    }

    pub(super) fn quit_from_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shared.read(cx).leaving || self.is_quit_pending() {
            // Asked again while the question waits, maybe out of sight.
            if !self.shared.read(cx).leaving && self.win.workspace_close.is_some() {
                bring_forward(window, cx);
            }
            return;
        }
        self.dismiss_inline_rename_if_active(window, cx);
        self.win.workspace_close = None;
        self.win.workspace_close_check = None;
        // The last move may still be settling.
        self.observe_place(window, cx);
        if !self.shared.read(cx).daemon.accepts_pane_ops() {
            self.leave(false, cx);
        } else {
            self.check_close(CloseTarget::Quit, window, cx);
        }
        cx.notify();
    }

    /// Takes where every other window is, before any of them goes.
    fn observe_other_places(&mut self, cx: &mut Context<Self>) {
        let windows = self.app.model.read(cx).windows();
        let others: Vec<_> = windows
            .iter()
            .filter(|&(key, _)| key != self.win.key)
            .map(|(_, address)| (address.handle, address.view.clone()))
            .collect();
        for (handle, view) in others {
            let observed = handle.update(cx, |_, window, cx| {
                view.update(cx, |view, cx| view.observe_place(window, cx))
            });
            if let Err(err) = observed.and_then(|view| view) {
                tracing::warn!(error = %err, "could not read where a window is");
            }
        }
    }

    /// Saves the layout of every window and quits. With `end_terminals`, they and the daemon end
    /// first, unless another app uses it.
    pub(super) fn leave(&mut self, end_terminals: bool, cx: &mut Context<Self>) {
        self.win.workspace_close = None;
        self.win.workspace_close_check = None;
        // A second confirmation, in this window or another, ends nothing again.
        if self.shared.read(cx).leaving {
            return;
        }
        self.observe_other_places(cx);
        self.autosave_layout(cx);
        self.save_waiting(cx);
        // From here on terminals end and windows go, and none of that may reach the file. The
        // saver stays, for the write's last try when the app quits.
        self.shared.update(cx, |shared, _| shared.leaving = true);
        let written = self.ui_state_saver.as_deref().map(UiStateSaver::hurry);
        if !end_terminals {
            cx.quit();
            return;
        }
        let shared = self.shared.clone();
        cx.spawn(async move |_, cx| {
            // The layout is on disk before a terminal ends. Both waits are bounded: a stuck
            // disk or a silent daemon holds the quit for a moment only.
            if let Some(written) = written {
                let waited = cx
                    .background_executor()
                    .spawn(async move { written.wait() });
                waited.await;
            }
            let ended = cx.update(|cx| shared.read(cx).daemon.end_everything());
            let _ = ended.await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    }
}
