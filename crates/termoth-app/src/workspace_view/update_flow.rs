//! When the window looks for a newer Termoth, and what the notice does.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, Context, Task, WeakEntity, Window};
use termoth_ui::TermothTheme;

use super::WorkspaceView;
use crate::chrome::daemon_restart::{DaemonRestartActions, PressGuard, render_confirmation};
use crate::chrome::scroll_hint::scroll_by_key;
use crate::chrome::update_pill::restart_confirmation;
use crate::updates::{
    BUNDLE_EVERY, BundleBuild, CHECK_EVERY, FIRST_CHECK, Notice, Updates, fetch_latest,
    installed_build, running_bundle,
};

/// Keyboard focus starts on Cancel.
struct RestartDialog {
    restart_focused: bool,
    presses: PressGuard,
}

pub(super) struct UpdateFlow {
    pub(super) updates: Updates,
    dialog: Option<RestartDialog>,
    /// The bundle the app was started from, and the build that was in it then.
    installed: Option<(PathBuf, BundleBuild)>,
    _schedule: Task<()>,
    _bundle_watch: Task<()>,
}

impl UpdateFlow {
    pub(super) fn start(cx: &mut Context<WorkspaceView>) -> Self {
        let schedule = cx.spawn(async move |this: WeakEntity<WorkspaceView>, cx| {
            let mut wait = FIRST_CHECK;
            loop {
                cx.background_executor().timer(wait).await;
                if this
                    .update(cx, |view, cx| view.check_for_updates(false, cx))
                    .is_err()
                {
                    break;
                }
                wait = CHECK_EVERY;
            }
        });
        let bundle_watch = cx.spawn(async move |this: WeakEntity<WorkspaceView>, cx| {
            let started_from = cx
                .background_executor()
                .spawn(async {
                    let bundle = running_bundle()?;
                    let build = installed_build(&bundle)?;
                    Some((bundle, build))
                })
                .await;
            if started_from.is_none()
                || this
                    .update(cx, |view, _| view.update.installed = started_from)
                    .is_err()
            {
                return;
            }
            loop {
                cx.background_executor().timer(BUNDLE_EVERY).await;
                if this
                    .update(cx, |view, cx| view.check_installed_build(cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            updates: Updates::default(),
            dialog: None,
            installed: None,
            _schedule: schedule,
            _bundle_watch: bundle_watch,
        }
    }

    pub(super) fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn close_dialog(&mut self) {
        self.dialog = None;
    }
}

impl WorkspaceView {
    /// On by default; the person's choice is saved with the layout.
    pub(super) fn update_checks_enabled(&self) -> bool {
        self.check_updates.choice.unwrap_or(true)
    }

    /// `asked` is the person pressing `Check now`, which works with the switch off too.
    pub(super) fn check_for_updates(&mut self, asked: bool, cx: &mut Context<Self>) {
        let enabled = self.update_checks_enabled();
        if !self.update.updates.begin(enabled, asked) {
            return;
        }
        cx.notify();
        let request = cx.background_executor().spawn(async { fetch_latest() });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = request.await;
            // A closed window has nothing to tell.
            let _ = this.update(cx, |view, cx| {
                let enabled = view.update_checks_enabled();
                view.update
                    .updates
                    .finish(result, env!("CARGO_PKG_VERSION"), enabled);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn toggle_update_checks(&mut self, cx: &mut Context<Self>) {
        let on = !self.update_checks_enabled();
        self.check_updates.choose(on, self.layout_pending());
        if on {
            self.check_for_updates(false, cx);
        } else {
            self.update.updates.switched_off();
        }
        self.schedule_ui_state_save();
    }

    /// Looks at the bundle the app was started from, off the UI thread.
    pub(super) fn check_installed_build(&mut self, cx: &mut Context<Self>) {
        let Some((bundle, started_as)) = self.update.installed.clone() else {
            return;
        };
        let look = cx
            .background_executor()
            .spawn(async move { installed_build(&bundle) });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let Some(now_there) = look.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                let newer = now_there > started_as;
                if view.update.updates.installed_newer != newer {
                    view.update.updates.installed_newer = newer;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The pill was clicked.
    pub(super) fn open_update_notice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.update.updates.notice() {
            Some(Notice::Restart) => {
                self.close_transient_overlays(cx);
                self.confirmation_scroll = gpui::ScrollHandle::new();
                self.update.dialog = Some(RestartDialog {
                    restart_focused: false,
                    presses: PressGuard::new(Instant::now()),
                });
                self.sync_focus(window, cx);
            }
            Some(Notice::Update(release)) => cx.open_url(&release.page_url()),
            None => {}
        }
    }

    fn cancel_app_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update.dialog = None;
        self.sync_focus(window, cx);
    }

    /// Runs only from the confirmation. Quits the usual way, which writes the layout, then opens
    /// the same bundle again.
    fn confirm_app_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update.dialog.take().is_none() {
            return;
        }
        self.sync_focus(window, cx);
        let Some((bundle, _)) = self.update.installed.as_ref() else {
            return;
        };
        // Gone or half copied since the last look: quitting would leave nothing to open.
        if installed_build(bundle).is_none() {
            self.update.updates.installed_newer = false;
            return;
        }
        let bundle = bundle.clone();
        self.schedule_ui_state_save();
        cx.set_restart_path(bundle);
        cx.restart();
    }

    /// The open confirmation captures every key. `false` with none open.
    pub(super) fn handle_app_restart_key(
        &mut self,
        key: &str,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.update.dialog.as_mut() else {
            return false;
        };
        match key {
            "escape" => self.cancel_app_restart(window, cx),
            "enter" | "space" if !held => {
                let restart = dialog.restart_focused;
                // Its auto-repeat must not reach what is behind the dialog.
                if key == "enter" {
                    self.enter_repeat_guard.arm(Instant::now());
                }
                if restart {
                    self.confirm_app_restart(window, cx);
                } else {
                    self.cancel_app_restart(window, cx);
                }
            }
            "tab" | "left" | "right" => dialog.restart_focused = !dialog.restart_focused,
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                scroll_by_key(&self.confirmation_scroll, key);
            }
            _ => {}
        }
        true
    }

    pub(super) fn render_app_restart(
        &self,
        theme: &TermothTheme,
        view: WeakEntity<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.update.dialog.as_ref()?;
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
            restart_confirmation(self.daemon_embedded),
            dialog.restart_focused,
            &dialog.presses,
            &self.confirmation_scroll,
            &actions,
            None,
        ))
    }
}
