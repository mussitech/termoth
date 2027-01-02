//! When the window looks for a newer Termoth, and what the notice does.

use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, App, Context, WeakEntity, Window};
use termoth_ui::TermothTheme;

use super::WorkspaceView;
use crate::chrome::daemon_restart::{DaemonRestartActions, PressGuard, render_confirmation};
use crate::chrome::footer::DaemonConnectionState;
use crate::chrome::update_pill::restart_confirmation;
use crate::updates::Notice;

/// Keyboard focus starts on Cancel.
pub(super) struct RestartDialog {
    pub(super) restart_focused: bool,
    presses: PressGuard,
}

/// A window's part of an update: its restart question. The checks are the app's.
#[derive(Default)]
pub(super) struct UpdateFlow {
    pub(super) dialog: Option<RestartDialog>,
}

impl UpdateFlow {
    pub(super) fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn close_dialog(&mut self) {
        self.dialog = None;
    }
}

impl WorkspaceView {
    pub(super) fn update_checks_enabled(&self, cx: &App) -> bool {
        self.app.model.read(cx).update_switch().enabled()
    }

    pub(super) fn check_for_updates(&mut self, asked: bool, cx: &mut Context<Self>) {
        self.app
            .model
            .update(cx, |model, cx| model.check_for_updates(asked, cx));
    }

    pub(super) fn toggle_update_checks(&mut self, cx: &mut Context<Self>) {
        self.app
            .model
            .update(cx, |model, cx| model.toggle_update_checks(cx));
    }

    /// The window got focus.
    pub(super) fn look_for_update_changes(&mut self, cx: &mut Context<Self>) {
        self.app
            .model
            .update(cx, |model, cx| model.look_for_update_changes(cx));
    }

    /// The pill was clicked.
    pub(super) fn open_update_notice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.app.model.read(cx).updates().notice() {
            Some(Notice::Restart) => {
                self.close_transient_overlays(cx);
                self.win.confirmation_scroll = gpui::ScrollHandle::new();
                self.win.update.dialog = Some(RestartDialog {
                    restart_focused: false,
                    presses: PressGuard::new(Instant::now()),
                });
                self.sync_focus(window, cx);
            }
            Some(Notice::Update(release)) => cx.open_url(&release.page_url()),
            None => {}
        }
    }

    pub(super) fn cancel_app_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.update.dialog = None;
        self.sync_focus(window, cx);
    }

    /// Runs only from the confirmation. Quits the usual way, which writes the layout, and a
    /// helper opens the same bundle again.
    pub(super) fn confirm_app_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.win.update.dialog.take().is_none() {
            return;
        }
        self.sync_focus(window, cx);
        let restart = self
            .app
            .model
            .update(cx, |model, cx| model.restart_into_update(cx));
        match restart {
            // As a quit that ends no terminal: every window is saved, and none that goes takes
            // its waiting shells with it.
            Ok(true) => self.leave(false, cx),
            Ok(false) => {}
            Err(refusal) => self.win.notices.update = Some(refusal.to_string()),
        }
    }

    pub(super) fn render_app_restart(
        &self,
        theme: &TermothTheme,
        view: WeakEntity<Self>,
        cx: &App,
    ) -> Option<AnyElement> {
        let shared = self.shared.read(cx);
        let dialog = self.win.update.dialog.as_ref()?;
        let text = restart_confirmation(
            shared.daemon.hosts_daemon(),
            matches!(shared.daemon_state, DaemonConnectionState::Connected),
        );
        let actions = DaemonRestartActions {
            on_confirm: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.confirm_app_restart(window, cx);
                        cx.notify();
                    });
                })
            },
            on_cancel: Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.cancel_app_restart(window, cx);
                    cx.notify();
                });
            }),
        };
        Some(render_confirmation(
            theme,
            text,
            dialog.restart_focused,
            &dialog.presses,
            &self.win.confirmation_scroll,
            &actions,
            None,
        ))
    }
}
