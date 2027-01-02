//! When the app looks for a newer Termoth, and the restart into one: once for the process,
//! whatever the number of windows.

use std::path::{Path, PathBuf};

use gpui::{Context, Task, WeakEntity};

use super::AppModel;
use crate::state_persist::update_choice_path;
use crate::updates::{
    BUNDLE_EVERY, BUNDLE_SETTLE, BundleBuild, BundleLook, CHECK_EVERY, CheckSwitch, FIRST_CHECK,
    RELAUNCHER_WAIT, Updates, fetch_latest, look_at_bundle, running_bundle, settled,
    start_relauncher,
};

#[derive(Debug)]
pub(super) struct UpdateState {
    updates: Updates,
    switch: CheckSwitch,
    /// The bundle the app was started from, and the build that was in it then.
    installed: Option<(PathBuf, BundleBuild)>,
    /// The newer build the notice is about.
    ready: Option<BundleLook>,
    /// Two reads of the bundle are under way.
    looking: bool,
    /// The restart helper runs: the app is on its way out.
    restarting: bool,
    _schedule: Option<Task<()>>,
    _bundle_watch: Option<Task<()>>,
}

impl UpdateState {
    pub(super) fn new(ui_state_path: Option<&Path>) -> Self {
        Self {
            updates: Updates::default(),
            switch: CheckSwitch::new(ui_state_path.map(update_choice_path)),
            installed: None,
            ready: None,
            looking: false,
            restarting: false,
            _schedule: None,
            _bundle_watch: None,
        }
    }
}

impl AppModel {
    /// Starts the scheduled checks. Called once, for the process's model.
    pub(super) fn start_update_checks(&mut self, cx: &mut Context<Self>) {
        self.update._schedule = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let mut wait = FIRST_CHECK;
            loop {
                cx.background_executor().timer(wait).await;
                if this
                    .update(cx, |model, cx| model.check_for_updates(false, cx))
                    .is_err()
                {
                    break;
                }
                wait = CHECK_EVERY;
            }
        }));
        self.update._bundle_watch = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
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
                    .update(cx, |model, _| model.update.installed = started_from)
                    .is_err()
            {
                return;
            }
            loop {
                cx.background_executor().timer(BUNDLE_EVERY).await;
                if this
                    .update(cx, |model, cx| model.check_installed_build(cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    pub(crate) fn updates(&self) -> &Updates {
        &self.update.updates
    }

    pub(crate) fn update_switch(&self) -> &CheckSwitch {
        &self.update.switch
    }

    /// Takes the saved choice, which another process may have changed.
    fn refresh_update_choice(&mut self, cx: &mut Context<Self>) {
        let was = self.update.switch.enabled();
        self.update.switch.refresh();
        if was != self.update.switch.enabled() {
            if was {
                self.update.updates.switched_off();
            }
            cx.notify();
        }
    }

    /// `asked` is the person pressing `Check now`, which works with the switch off too.
    pub(crate) fn check_for_updates(&mut self, asked: bool, cx: &mut Context<Self>) {
        self.refresh_update_choice(cx);
        let enabled = self.update.switch.enabled();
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
            // A model that is gone has nobody to tell.
            let _ = this.update(cx, |model, cx| {
                model.refresh_update_choice(cx);
                let enabled = model.update.switch.enabled();
                model
                    .update
                    .updates
                    .finish(ticket, result, env!("CARGO_PKG_VERSION"), enabled);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_update_checks(&mut self, cx: &mut Context<Self>) {
        let on = !self.update.switch.enabled();
        self.update.switch.set(on);
        if self.update.switch.enabled() {
            self.check_for_updates(false, cx);
        } else {
            self.update.updates.switched_off();
        }
        cx.notify();
    }

    /// Tries a failed save of the switch again. `true` when nothing waits any more.
    pub(crate) fn retry_update_choice(&mut self, cx: &mut Context<Self>) -> bool {
        let was = self.update.switch.enabled();
        if !self.update.switch.retry() {
            return false;
        }
        if was != self.update.switch.enabled() {
            if was {
                self.update.updates.switched_off();
            } else {
                self.check_for_updates(false, cx);
            }
        }
        cx.notify();
        true
    }

    /// A window got focus.
    pub(crate) fn look_for_update_changes(&mut self, cx: &mut Context<Self>) {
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
            let _ = this.update(cx, |model, cx| {
                model.update.looking = false;
                let Some(now_there) = now_there else {
                    return;
                };
                let newer = now_there.build > started_as;
                model.update.ready = newer.then_some(now_there);
                if model.update.updates.installed_newer != newer {
                    model.update.updates.installed_newer = newer;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Starts the helper that opens the installed build once this process has ended, one helper
    /// however many windows confirm. `true` when the caller is to quit.
    ///
    /// # Errors
    ///
    /// Why there is no restart, for the window that asked.
    pub(crate) fn restart_into_update(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        if self.update.restarting {
            return Ok(true);
        }
        let Some((bundle, started_as)) = self.update.installed.clone() else {
            return Ok(false);
        };
        // It may have changed since the notice: quitting could leave nothing newer to open.
        let refusal = match look_at_bundle(&bundle) {
            None if !bundle.exists() => Some("Not restarted: Termoth was moved or removed"),
            None => Some("Not restarted: the new Termoth is unusable"),
            Some(now) if now.build <= started_as => {
                Some("Not restarted: no newer Termoth installed")
            }
            Some(now) if self.update.ready != Some(now) => {
                Some("Not restarted: the installed app changed")
            }
            Some(_) => start_relauncher(&bundle)
                .err()
                .map(|_| "Not restarted: the helper did not start"),
        };
        let Some(refusal) = refusal else {
            self.update.restarting = true;
            // Still running by then, the helper has gone: a new confirmation starts another.
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                cx.background_executor().timer(RELAUNCHER_WAIT).await;
                // A model that is gone restarts nothing.
                let _ = this.update(cx, |model, _| model.update.restarting = false);
            })
            .detach();
            return Ok(true);
        };
        self.update.updates.installed_newer = false;
        self.update.ready = None;
        cx.notify();
        self.check_installed_build(cx);
        Err(refusal)
    }
}
