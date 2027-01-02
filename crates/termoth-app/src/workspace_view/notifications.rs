//! The view's side of [`crate::notify`], and of its row in Settings.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{App, Context, Entity, Task, Window};
use termoth_protocol::PaneId;

use super::shared_state::SharedState;
use super::{DaemonConnectionState, JumpTrigger, WorkspaceView};
use crate::app_model::{AppModel, WindowKey, Windows};
use crate::notify::{Clicked, Notice, Notifier, Wait, clicked, waits};
use crate::notify_windows::SharedWindows;
use crate::state_persist::default_ui_state_path;
use crate::system::{Permission, ask_notification_permission};

/// How long a click waits for the daemon to say what waits.
const CLICK_KEPT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(super) struct Notifications {
    /// The setting as last read. Off until the person turns it on.
    pub(super) on: bool,
    /// The choice made here is not saved yet.
    pub(super) unsaved: bool,
    /// The saved setting could not be read.
    pub(super) unreadable: bool,
    windows: SharedWindows,
    /// The window of this app that is in front.
    active: Option<WindowKey>,
    notifier: Notifier,
    listening: bool,
    /// A click that came before the daemon had said what waits, and when.
    clicked: Option<(String, Instant)>,
    pub(super) permission: Option<Permission>,
    _answer: Option<Task<()>>,
}

impl Notifications {
    /// Whether a click waits to be followed.
    pub(super) const fn awaits_click(&self) -> bool {
        self.clicked.is_some()
    }

    pub(super) fn new() -> Self {
        let dir = default_ui_state_path()
            .ok()
            .and_then(|path| path.parent().map(|dir| dir.join("notify")));
        Self::in_dir(dir)
    }

    fn in_dir(dir: Option<PathBuf>) -> Self {
        let mut windows = SharedWindows::new(dir);
        Self {
            on: windows.on(),
            unsaved: windows.unsaved(),
            unreadable: windows.unreadable(),
            windows,
            active: None,
            notifier: Notifier::default(),
            listening: false,
            clicked: None,
            permission: None,
            _answer: None,
        }
    }

    /// The window `key` came to the front or left it. The app is in front while one of its
    /// windows is, in whichever order two of them say so.
    pub(super) fn set_active(&mut self, key: WindowKey, active: bool) {
        if active {
            self.active = Some(key);
        } else if self.active == Some(key) {
            self.active = None;
        }
        self.windows.set_front(self.active.is_some());
    }

    pub(super) fn hold_front(&mut self) {
        self.windows.hold_front();
    }

    /// The terminals the person is not at while a window of the app is in front.
    fn away<A>(&self, open: &Windows<A>) -> HashSet<PaneId> {
        self.active
            .map(|key| open.away_from(key))
            .unwrap_or_default()
    }

    /// What the system is to be told of the waits of now.
    fn decide(
        &mut self,
        run: u64,
        connection: u64,
        waits: &[Wait],
        away: HashSet<PaneId>,
    ) -> Vec<Notice> {
        let mut turn = self.windows.turn().away(away);
        self.notifier
            .update(Instant::now(), run, connection, waits, &mut turn)
    }

    /// What takes back all that the app shows.
    fn withdraw_all(&mut self) -> Vec<Notice> {
        self.notifier.clear(&mut self.windows.turn())
    }

    /// Takes back all of it for an app that goes.
    fn leave(&mut self) -> Vec<Notice> {
        self.active = None;
        self.windows.set_front(false);
        self.on = false;
        self.withdraw_all()
    }

    /// The window `key` is gone. What is shown stays for the windows that go on, and is taken
    /// back with the `last` one.
    fn window_gone(&mut self, key: WindowKey, last: bool) -> Vec<Notice> {
        self.set_active(key, false);
        if last { self.leave() } else { Vec::new() }
    }
}

/// The window a click on the notification `tag` goes to: the one that holds its terminal now,
/// else the one last in front. The shared one goes to a window with a `waiting` terminal. Ids of
/// another daemon run say nothing about the terminals of this one.
fn click_home<A>(
    open: &Windows<A>,
    tag: &str,
    run: u64,
    waiting: impl Iterator<Item = PaneId>,
) -> Option<WindowKey> {
    let last = open.last_active();
    match clicked(tag) {
        Some(Clicked::Wait {
            run: of,
            pane: Some(pane),
            ..
        }) if of == run => open.holder(pane).or(last),
        Some(Clicked::More { run: of }) if of == run => {
            let holders: Vec<WindowKey> = waiting.filter_map(|pane| open.holder(pane)).collect();
            last.filter(|key| holders.contains(key))
                .or_else(|| holders.into_iter().min())
                .or(last)
        }
        _ => last,
    }
}

/// Runs `change` in the window the waiting click goes to, as things are now.
pub(super) fn in_clicked_window(
    shared: &Entity<SharedState>,
    model: &Entity<AppModel>,
    cx: &mut App,
    change: impl FnOnce(&mut WorkspaceView, &mut Window, &mut Context<WorkspaceView>),
) {
    let state = shared.read(cx);
    let Some((tag, _)) = state.notifications.clicked.as_ref() else {
        return;
    };
    let open = model.read(cx).windows();
    let panes = state.panes.keys().copied();
    let waiting = panes.filter(|&pane| state.pane_needs_you(pane).is_some());
    let home = click_home(open, tag, state.daemon_run(), waiting);
    let address = open.iter().find(|&(key, _)| Some(key) == home);
    let Some(address) = address.map(|(_, address)| address.clone()) else {
        return;
    };
    let updated = address.handle.update(cx, |_, window, cx| {
        address.view.update(cx, |view, cx| change(view, window, cx))
    });
    if !matches!(updated, Ok(Ok(()))) {
        tracing::debug!("the window of a clicked notification has closed");
    }
}

/// Tells the system of the waits that began, and takes back those that ended. Decided for the
/// app, whatever the number of windows.
pub(super) fn sync_notifications(
    shared: &Entity<SharedState>,
    model: &Entity<AppModel>,
    cx: &mut App,
) {
    let state = shared.read(cx);
    // Until this connection lists its asks, no wait is known to have ended.
    if !state.notifications.on
        || !matches!(state.daemon_state, DaemonConnectionState::Connected)
        || !state.control_plane.has_snapshot()
    {
        return;
    }
    let Some(connection) = state.control_plane.active_connection_generation() else {
        return;
    };
    let answering: Vec<(PaneId, Option<u64>)> = state
        .panes
        .keys()
        .copied()
        .filter(|&pane| state.agent_kind(pane).is_some() && state.pane_needs_you(pane).is_some())
        .map(|pane| (pane, state.agent_bar.panes.waiting_at(pane)))
        .collect();
    let open = model.read(cx).windows();
    let waits = waits(&state.control_plane.pending_asks, &answering, |pane| {
        let workspace = pane.and_then(|pane| open.workspace_of(pane));
        (
            pane.and_then(|pane| state.agent_kind(pane)),
            workspace.map_or_else(String::new, |name| state.sanitize(name)),
        )
    });
    let run = state.daemon_run();
    let away = state.notifications.away(open);
    let notices = shared.update(cx, |shared, _| {
        shared.notifications.decide(run, connection, &waits, away)
    });
    post(notices, cx);
}

impl SharedState {
    /// The daemon run that pane and approval ids belong to.
    fn daemon_run(&self) -> u64 {
        let daemon = self.layout_daemon;
        daemon
            .instance_id
            .or(daemon.pid.map(u64::from))
            .unwrap_or(0)
    }
}

fn dismiss(notices: Vec<Notice>, cx: &mut App) -> Vec<Task<()>> {
    notices
        .into_iter()
        .filter_map(|notice| match notice {
            Notice::Dismiss(tag) => Some(cx.dismiss_system_notification(&tag)),
            Notice::Show(_) => None,
        })
        .collect()
}

fn post(notices: Vec<Notice>, cx: &mut App) {
    for notice in notices {
        match notice {
            Notice::Show(notification) => cx.show_system_notification(notification),
            Notice::Dismiss(tag) => cx.dismiss_system_notification(&tag).detach(),
        }
    }
}

impl WorkspaceView {
    /// Called once the window is there.
    pub(super) fn attach_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.win.key;
        self.shared.update(cx, |shared, _| {
            shared
                .notifications
                .set_active(key, window.is_window_active());
        });
        if self.shared.read(cx).notifications.on {
            self.listen_for_notification_clicks(cx);
        }
    }

    /// Once for the app, and only once the setting is on, so that the system is not touched
    /// before. No window is bound to it: each click looks for its own.
    fn listen_for_notification_clicks(&mut self, cx: &mut Context<Self>) {
        if self.shared.update(cx, |shared, _| {
            std::mem::replace(&mut shared.notifications.listening, true)
        }) {
            return;
        }
        let (shared, model) = (self.shared.downgrade(), self.app.model.downgrade());
        cx.on_system_notification_response(move |response, cx| {
            let (Some(shared), Some(model)) = (shared.upgrade(), model.upgrade()) else {
                return;
            };
            shared.update(cx, |shared, _| {
                shared.notifications.clicked = Some((response.tag.to_string(), Instant::now()));
            });
            in_clicked_window(&shared, &model, cx, Self::open_notification);
        });
    }

    /// A click on a notification shows what it is about, and does nothing else.
    fn open_notification(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.activate(true);
        window.activate_window();
        // The system may have opened it with `Enter` or `Space`, still held.
        self.win.enter_repeat_guard.arm_opening(Instant::now());
        self.open_clicked_notification(window, cx);
    }

    /// Goes to what was clicked, once the daemon has said what waits. A target that is gone
    /// leaves the window as it is.
    pub(super) fn open_clicked_notification(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            self.shared.read(cx).daemon_state,
            DaemonConnectionState::Connected
        ) || !self.shared.read(cx).control_plane.has_snapshot()
        {
            return;
        }
        let Some(target) = self.shared.update(cx, |shared, _| {
            shared
                .notifications
                .clicked
                .take()
                .filter(|(_, at)| at.elapsed() < CLICK_KEPT)
                .and_then(|(tag, _)| clicked(&tag))
        }) else {
            return;
        };
        // Found only now, in a window other than the one the click raised.
        if self.app.model.read(cx).windows().len() > 1 {
            window.activate_window();
        }
        let (pane, list) = match target {
            Clicked::More { run } | Clicked::Wait { run, .. }
                if run != self.shared.read(cx).daemon_run() =>
            {
                return;
            }
            Clicked::Wait {
                pane: Some(pane), ..
            } if self.tree(cx).contains_pane(pane) => (Some(pane), false),
            Clicked::Wait {
                pane: None,
                approval: true,
                ..
            } => (None, true),
            Clicked::Wait { .. } => return,
            Clicked::More { .. } => (
                None,
                !self
                    .shared
                    .read(cx)
                    .panes
                    .keys()
                    .any(|&pane| self.pane_needs_you(pane, cx).is_some()),
            ),
        };
        self.dismiss_inline_rename_if_active(window, cx);
        self.close_transient_overlays(cx);
        match pane {
            Some(pane) => self.jump_to_waiting(pane, JumpTrigger::Enter, window, cx),
            None if list => self.open_asks_hub(window, cx),
            None => self.go_to_next_waiting(None, JumpTrigger::Enter, window, cx),
        }
        // Again, as the jump counts only `Enter`.
        self.win.enter_repeat_guard.arm_opening(Instant::now());
        cx.notify();
    }

    pub(super) fn sync_notifications(&mut self, cx: &mut Context<Self>) {
        sync_notifications(&self.shared, &self.app.model, cx);
    }

    /// Takes up a change of the setting made in another window.
    pub(super) fn refresh_notification_choice(&mut self, cx: &mut Context<Self>) {
        let (on, was_on, problem_changed) = self.shared.update(cx, |shared, _| {
            let notifications = &mut shared.notifications;
            let on = notifications.windows.on();
            let problem = (
                notifications.windows.unsaved(),
                notifications.windows.unreadable(),
            );
            let problem_changed = problem != (notifications.unsaved, notifications.unreadable);
            (notifications.unsaved, notifications.unreadable) = problem;
            (
                on,
                std::mem::replace(&mut notifications.on, on),
                problem_changed,
            )
        });
        // The state is one for all windows, and each draws it.
        if problem_changed {
            cx.refresh_windows();
        }
        if on == was_on {
            return;
        }
        if on {
            self.listen_for_notification_clicks(cx);
        } else {
            let notices = self.shared.update(cx, |shared, _| {
                shared.notifications.permission = None;
                shared.notifications.withdraw_all()
            });
            post(notices, cx);
        }
        cx.notify();
    }

    /// Takes back what the app shows, as it quits.
    pub(super) fn take_back_notifications(&mut self, cx: &mut App) -> Vec<Task<()>> {
        let notices = self
            .shared
            .update(cx, |shared, _| shared.notifications.leave());
        dismiss(notices, cx)
    }

    /// This window is gone, closed by the person or with the app.
    pub(super) fn drop_window_notifications(&mut self, cx: &mut App) {
        let key = self.win.key;
        let last = self.app.model.read(cx).windows().is_empty();
        let notices = self
            .shared
            .update(cx, |shared, _| shared.notifications.window_gone(key, last));
        for dismissed in dismiss(notices, cx) {
            dismissed.detach();
        }
    }

    pub(super) fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.refresh_notification_choice(cx);
        // Choosing again what could not be saved or read writes it.
        if on == self.shared.read(cx).notifications.on
            && !self.shared.read(cx).notifications.unsaved
            && !self.shared.read(cx).notifications.unreadable
        {
            return;
        }
        self.shared
            .update(cx, |shared, _| shared.notifications.windows.choose(on));
        self.refresh_notification_choice(cx);
        cx.notify();
        if on {
            self.ask_to_notify(cx);
            self.sync_notifications(cx);
        }
    }

    fn ask_to_notify(&mut self, cx: &mut Context<Self>) {
        let (answer, answered) = async_channel::bounded(1);
        cx.background_executor()
            .spawn(async move { ask_notification_permission(answer) })
            .detach();
        // For the app: the window that asked may close before the person answers.
        let shared = self.shared.downgrade();
        let app: &mut App = cx;
        let answer = app.spawn(async move |cx| {
            if let Ok(permission) = answered.recv().await {
                cx.update(|cx| {
                    let heard = shared.update(cx, |shared, _| {
                        shared.notifications.permission = Some(permission);
                    });
                    if heard.is_ok() {
                        cx.refresh_windows();
                    }
                });
            }
        });
        self.shared
            .update(cx, |shared, _| shared.notifications._answer = Some(answer));
    }

    /// The window is in front again, maybe from the system's settings. A refusal means the system
    /// already asked, so asking again shows no dialog.
    pub(super) fn recheck_notification_refusal(&mut self, cx: &mut Context<Self>) {
        if self.shared.read(cx).notifications.on
            && self.shared.read(cx).notifications.permission == Some(Permission::Refused)
        {
            self.ask_to_notify(cx);
        }
    }

    /// Settings shows the row: reads the choice again and what the system allows.
    pub(super) fn open_notification_row(&mut self, cx: &mut Context<Self>) {
        self.refresh_notification_choice(cx);
        // Not for a setting that only could not be read, as asking may show the system's dialog.
        if self.shared.read(cx).notifications.on && !self.shared.read(cx).notifications.unreadable {
            self.ask_to_notify(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::{env, fs, iter};

    use termoth_ui::layout::{LayoutError, ProjectId, TabId};

    use super::*;
    use crate::notify::waits;

    /// Two windows with a terminal each, the first one in front.
    fn two_windows() -> Result<(Windows<()>, WindowKey, WindowKey), LayoutError> {
        let mut open = Windows::default();
        let (first, second) = (open.open(()), open.open(()));
        for (key, id) in [(first, 1), (second, 2)] {
            open.edit_tree(key, |tree| {
                tree.add_project(ProjectId(id), "api", "/api", TabId(id), "sh", PaneId(id))
            })?;
        }
        open.activated(first);
        Ok((open, first, second))
    }

    #[test]
    fn two_windows_are_notified_as_one_app() -> Result<(), Box<dyn Error>> {
        let (open, first, second) = two_windows()?;
        let dir = env::temp_dir().join(format!("termoth-notify-app-{}", std::process::id()));
        let mut app = Notifications::in_dir(Some(dir.clone()));
        app.windows.choose(true);
        // The other window's word does not take the app out of the front.
        app.set_active(first, true);
        app.set_active(second, false);
        let both = [(PaneId(1), Some(1)), (PaneId(2), Some(1))];
        let both = waits(&[], &both, |_| (None, String::new()));
        let away = app.away(&open);
        let told = app.decide(7, 1, &both, away);
        // Closing one window leaves the notice of the other; the last one takes it back.
        let kept = app.window_gone(second, false);
        let taken = app.window_gone(first, true);
        let _ = fs::remove_dir_all(dir);
        assert!(
            matches!(told.as_slice(), [Notice::Show(shown)] if shown.tag == "termoth.wait.7.2")
        );
        assert!(kept.is_empty());
        assert!(matches!(taken.as_slice(), [Notice::Dismiss(tag)] if tag == "termoth.wait.7.2"));
        Ok(())
    }

    #[test]
    fn a_click_goes_to_the_window_that_holds_the_terminal_now() -> Result<(), LayoutError> {
        let (mut open, first, second) = two_windows()?;
        let none = iter::empty;
        let tag = "termoth.wait.7.2";
        assert_eq!(click_home(&open, tag, 7, none()), Some(second));
        // An id of another daemon run names no terminal of this one.
        assert_eq!(click_home(&open, tag, 8, none()), Some(first));
        let waiting = iter::once(PaneId(2));
        assert_eq!(
            click_home(&open, "termoth.more.7", 7, waiting),
            Some(second)
        );
        // Closed meanwhile.
        open.edit_tree(second, |tree| tree.close_pane(PaneId(2)))?;
        assert_eq!(click_home(&open, tag, 7, none()), Some(first));
        Ok(())
    }
}
