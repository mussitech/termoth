//! The view's side of [`crate::notify`], and of its row in Settings.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, Context, Task, WeakEntity, Window};
use termoth_protocol::PaneId;

use super::{DaemonConnectionState, JumpTrigger, WorkspaceView};
use crate::notify::{Clicked, Notice, Notifier, clicked, waits};
use crate::notify_windows::SharedWindows;
use crate::state_persist::default_ui_state_path;
use crate::system::{Permission, ask_notification_permission};

/// How long a click waits for the daemon to say what waits.
const CLICK_KEPT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(super) struct Notifications {
    /// The setting as this window last read it. Off until the person turns it on.
    pub(super) on: bool,
    /// The choice made here is not saved yet.
    pub(super) unsaved: bool,
    /// The saved setting could not be read.
    pub(super) unreadable: bool,
    windows: SharedWindows,
    notifier: Notifier,
    /// The window a click comes to, once it is drawn.
    window: Option<AnyWindowHandle>,
    listening: bool,
    /// A click that came before the daemon had said what waits, and when.
    clicked: Option<(String, Instant)>,
    pub(super) permission: Option<Permission>,
    _answer: Option<Task<()>>,
}

impl Notifications {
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
            notifier: Notifier::default(),
            window: None,
            listening: false,
            clicked: None,
            permission: None,
            _answer: None,
        }
    }

    pub(super) fn set_front(&mut self, active: bool) {
        self.windows.set_front(active);
    }

    pub(super) fn hold_front(&mut self) {
        self.windows.hold_front();
    }

    /// What takes back all that this window shows.
    fn withdraw_all(&mut self) -> Vec<Notice> {
        self.notifier.clear(&mut self.windows.turn())
    }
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
        self.shared.notifications.window = Some(window.window_handle());
        self.shared
            .notifications
            .set_front(window.is_window_active());
        if self.shared.notifications.on {
            self.listen_for_notification_clicks(cx);
        }
    }

    /// Only once the setting is on, so that the system is not touched before.
    fn listen_for_notification_clicks(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.shared.notifications.window else {
            return;
        };
        if std::mem::replace(&mut self.shared.notifications.listening, true) {
            return;
        }
        let view = cx.weak_entity();
        cx.on_system_notification_response(move |response, cx| {
            let view = view.clone();
            let _ = window.update(cx, move |_, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.open_notification(response.tag.to_string(), window, cx);
                });
            });
        });
    }

    /// A click on a notification shows what it is about, and does nothing else.
    fn open_notification(&mut self, tag: String, window: &mut Window, cx: &mut Context<Self>) {
        cx.activate(true);
        window.activate_window();
        // The system may have opened it with `Enter` or `Space`, still held.
        self.win.enter_repeat_guard.arm_opening(Instant::now());
        self.shared.notifications.clicked = Some((tag, Instant::now()));
        self.open_clicked_notification(window, cx);
    }

    /// Goes to what was clicked, once the daemon has said what waits. A target that is gone
    /// leaves the window as it is.
    pub(super) fn open_clicked_notification(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.shared.daemon_state, DaemonConnectionState::Connected)
            || !self.shared.control_plane.has_snapshot()
        {
            return;
        }
        let Some(target) = self
            .shared
            .notifications
            .clicked
            .take()
            .filter(|(_, at)| at.elapsed() < CLICK_KEPT)
            .and_then(|(tag, _)| clicked(&tag))
        else {
            return;
        };
        let (pane, list) = match target {
            Clicked::More { run } | Clicked::Wait { run, .. } if run != self.daemon_run() => {
                return;
            }
            Clicked::Wait {
                pane: Some(pane), ..
            } if self.win.workspace.contains_pane(pane) => (Some(pane), false),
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
                    .panes
                    .keys()
                    .any(|&pane| self.pane_needs_you(pane).is_some()),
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

    /// The daemon run that pane and approval ids belong to.
    fn daemon_run(&self) -> u64 {
        let daemon = self.shared.layout_daemon;
        daemon
            .instance_id
            .or(daemon.pid.map(u64::from))
            .unwrap_or(0)
    }

    /// Tells the system of the waits that began, and takes back those that ended.
    pub(super) fn sync_notifications(&mut self, cx: &mut Context<Self>) {
        // Until this connection lists its asks, no wait is known to have ended.
        if !self.shared.notifications.on
            || !matches!(self.shared.daemon_state, DaemonConnectionState::Connected)
            || !self.shared.control_plane.has_snapshot()
        {
            return;
        }
        let Some(connection) = self.shared.control_plane.active_connection_generation() else {
            return;
        };
        let answering: Vec<(PaneId, Option<u64>)> = self
            .shared
            .panes
            .keys()
            .copied()
            .filter(|&pane| self.agent_kind(pane).is_some() && self.pane_needs_you(pane).is_some())
            .map(|pane| (pane, self.shared.agent_bar.panes.waiting_at(pane)))
            .collect();
        let waits = waits(
            &self.shared.control_plane.pending_asks,
            &answering,
            |pane| {
                let workspace = pane.and_then(|pane| {
                    let projects = self.win.workspace.projects();
                    projects
                        .iter()
                        .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane)))
                });
                (
                    pane.and_then(|pane| self.agent_kind(pane)),
                    workspace.map_or_else(String::new, |p| self.sanitize(&p.name)),
                )
            },
        );
        let run = self.daemon_run();
        let notices = self.shared.notifications.notifier.update(
            Instant::now(),
            run,
            connection,
            &waits,
            &mut self.shared.notifications.windows.turn(),
        );
        post(notices, cx);
    }

    /// Takes up a change of the setting made in another window.
    pub(super) fn refresh_notification_choice(&mut self, cx: &mut Context<Self>) {
        let on = self.shared.notifications.windows.on();
        let problem = (
            self.shared.notifications.windows.unsaved(),
            self.shared.notifications.windows.unreadable(),
        );
        if problem
            != (
                self.shared.notifications.unsaved,
                self.shared.notifications.unreadable,
            )
        {
            (
                self.shared.notifications.unsaved,
                self.shared.notifications.unreadable,
            ) = problem;
            cx.notify();
        }
        if on == self.shared.notifications.on {
            return;
        }
        self.shared.notifications.on = on;
        if on {
            self.listen_for_notification_clicks(cx);
        } else {
            self.shared.notifications.permission = None;
            let notices = self.shared.notifications.withdraw_all();
            post(notices, cx);
        }
        cx.notify();
    }

    /// Takes back what this window shows, as it goes away.
    pub(super) fn take_back_notifications(&mut self, cx: &mut App) -> Vec<Task<()>> {
        self.shared.notifications.set_front(false);
        self.shared.notifications.on = false;
        self.shared
            .notifications
            .withdraw_all()
            .into_iter()
            .filter_map(|notice| match notice {
                Notice::Dismiss(tag) => Some(cx.dismiss_system_notification(&tag)),
                Notice::Show(_) => None,
            })
            .collect()
    }

    pub(super) fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.refresh_notification_choice(cx);
        // Choosing again what could not be saved or read writes it.
        if on == self.shared.notifications.on
            && !self.shared.notifications.unsaved
            && !self.shared.notifications.unreadable
        {
            return;
        }
        self.shared.notifications.windows.choose(on);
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
        self.shared.notifications._answer =
            Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
                if let Ok(permission) = answered.recv().await {
                    let _ = this.update(cx, |view, cx| {
                        view.shared.notifications.permission = Some(permission);
                        cx.notify();
                    });
                }
            }));
    }

    /// The window is in front again, maybe from the system's settings. A refusal means the system
    /// already asked, so asking again shows no dialog.
    pub(super) fn recheck_notification_refusal(&mut self, cx: &mut Context<Self>) {
        if self.shared.notifications.on
            && self.shared.notifications.permission == Some(Permission::Refused)
        {
            self.ask_to_notify(cx);
        }
    }

    /// Settings shows the row: reads the choice again and what the system allows.
    pub(super) fn open_notification_row(&mut self, cx: &mut Context<Self>) {
        self.refresh_notification_choice(cx);
        // Not for a setting that only could not be read, as asking may show the system's dialog.
        if self.shared.notifications.on && !self.shared.notifications.unreadable {
            self.ask_to_notify(cx);
        }
    }
}
