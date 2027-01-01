//! When the window looks for a newer Termoth, and what the notice does.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, Context, Task, WeakEntity, Window};
use termoth_ui::TermothTheme;

use super::WorkspaceView;
use crate::chrome::daemon_restart::{DaemonRestartActions, PressGuard, render_confirmation};
use crate::chrome::footer::DaemonConnectionState;
use crate::chrome::scroll_hint::scroll_by_key;
use crate::chrome::update_pill::restart_confirmation;
use crate::state_persist::{default_ui_state_path, update_choice_path};
use crate::updates::{
    BUNDLE_EVERY, BUNDLE_SETTLE, BundleBuild, BundleLook, CHECK_EVERY, CheckSwitch, FIRST_CHECK,
    Notice, Updates, fetch_latest, look_at_bundle, running_bundle, settled, start_relauncher,
};

/// Keyboard focus starts on Cancel.
pub(super) struct RestartDialog {
    restart_focused: bool,
    presses: PressGuard,
}

pub(super) struct UpdateFlow {
    pub(super) updates: Updates,
    pub(super) switch: CheckSwitch,
    pub(super) dialog: Option<RestartDialog>,
    /// The bundle the app was started from, and the build that was in it then.
    installed: Option<(PathBuf, BundleBuild)>,
    /// The newer build the notice is about.
    ready: Option<BundleLook>,
    /// Two reads of the bundle are under way.
    looking: bool,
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
                    let build = look_at_bundle(&bundle)?.build;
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
            switch: CheckSwitch::new(
                default_ui_state_path()
                    .ok()
                    .map(|path| update_choice_path(&path)),
            ),
            dialog: None,
            installed: None,
            ready: None,
            looking: false,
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
    pub(super) fn update_checks_enabled(&self) -> bool {
        self.update.switch.enabled()
    }

    /// Takes the saved choice, which another window or process may have changed.
    fn refresh_update_choice(&mut self, cx: &mut Context<Self>) {
        let was = self.update_checks_enabled();
        self.update.switch.refresh();
        if was != self.update_checks_enabled() {
            if was {
                self.update.updates.switched_off();
            }
            cx.notify();
        }
    }

    /// `asked` is the person pressing `Check now`, which works with the switch off too.
    pub(super) fn check_for_updates(&mut self, asked: bool, cx: &mut Context<Self>) {
        self.refresh_update_choice(cx);
        let enabled = self.update_checks_enabled();
        let Some(request) = self.update.updates.begin(enabled, asked) else {
            return;
        };
        cx.notify();
        let (ticket, cancel) = (request.ticket, request.cancel);
        let answer = cx
            .background_executor()
            .spawn(async move { fetch_latest(&cancel) });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let result = answer.await;
            // A closed window has nothing to tell.
            let _ = this.update(cx, |view, cx| {
                view.refresh_update_choice(cx);
                let enabled = view.update_checks_enabled();
                view.update
                    .updates
                    .finish(ticket, result, env!("CARGO_PKG_VERSION"), enabled);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn toggle_update_checks(&mut self, cx: &mut Context<Self>) {
        let on = !self.update_checks_enabled();
        self.update.switch.set(on);
        if self.update_checks_enabled() {
            self.check_for_updates(false, cx);
        } else {
            self.update.updates.switched_off();
        }
    }

    /// The window got focus.
    pub(super) fn look_for_update_changes(&mut self, cx: &mut Context<Self>) {
        self.refresh_update_choice(cx);
        self.check_installed_build(cx);
    }

    /// Looks twice at the bundle the app was started from, off the UI thread.
    fn check_installed_build(&mut self, cx: &mut Context<Self>) {
        let Some((bundle, started_as)) = self.update.installed.clone() else {
            return;
        };
        if std::mem::replace(&mut self.update.looking, true) {
            return;
        }
        let timer = cx.background_executor().clone();
        let look = cx.background_executor().spawn(async move {
            let first = look_at_bundle(&bundle);
            timer.timer(BUNDLE_SETTLE).await;
            settled(first, look_at_bundle(&bundle))
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let now_there = look.await;
            let _ = this.update(cx, |view, cx| {
                view.update.looking = false;
                let Some(now_there) = now_there else {
                    return;
                };
                let newer = now_there.build > started_as;
                view.update.ready = newer.then_some(now_there);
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

    /// Runs only from the confirmation. Quits the usual way, which writes the layout, and a
    /// helper opens the same bundle again.
    fn confirm_app_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update.dialog.take().is_none() {
            return;
        }
        self.sync_focus(window, cx);
        let Some((bundle, started_as)) = self.update.installed.clone() else {
            return;
        };
        // It may have changed since the notice: quitting could leave nothing newer to open.
        let refusal = match look_at_bundle(&bundle) {
            None if !bundle.exists() => {
                Some("Could not restart to update: Termoth is no longer where it was started from")
            }
            None => Some(
                "Could not restart to update: the installed Termoth is incomplete or not yours",
            ),
            Some(now) if now.build <= started_as => {
                Some("Not restarted: the installed Termoth is not newer than this one")
            }
            Some(now) if self.update.ready != Some(now) => {
                Some("Not restarted: the installed Termoth changed since it was checked")
            }
            Some(_) => start_relauncher(&bundle)
                .err()
                .map(|_| "Could not restart to update: the restart helper did not start"),
        };
        let Some(refusal) = refusal else {
            cx.quit();
            return;
        };
        self.update.updates.installed_newer = false;
        self.update.ready = None;
        self.notices.update = Some(refusal.to_string());
        self.check_installed_build(cx);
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
        let text = restart_confirmation(
            self.daemon.hosts_daemon(),
            matches!(self.daemon_state, DaemonConnectionState::Connected),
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
            &self.confirmation_scroll,
            &actions,
            None,
        ))
    }
}
