//! The view's side of [`crate::notify`], and of its row in Settings.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{App, Context, Task, WeakEntity, Window};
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
            notifier: Notifier::default(),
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
        self.win.handle = Some(window.window_handle());
        self.shared.update(cx, |shared, _| {
            shared.notifications.set_front(window.is_window_active())
        });
        if self.shared.read(cx).notifications.on {
            self.listen_for_notification_clicks(cx);
        }
    }

    /// Only once the setting is on, so that the system is not touched before.
    fn listen_for_notification_clicks(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.win.handle else {
            return;
        };
        if self.shared.update(cx, |shared, _| {
            std::mem::replace(&mut shared.notifications.listening, true)
        }) {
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
        self.shared.update(cx, |shared, _| {
            shared.notifications.clicked = Some((tag, Instant::now()))
        });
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
        let (pane, list) = match target {
            Clicked::More { run } | Clicked::Wait { run, .. } if run != self.daemon_run(cx) => {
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

    /// The daemon run that pane and approval ids belong to.
    fn daemon_run(&self, cx: &App) -> u64 {
        let daemon = self.shared.read(cx).layout_daemon;
        daemon
            .instance_id
            .or(daemon.pid.map(u64::from))
            .unwrap_or(0)
    }

    /// Tells the system of the waits that began, and takes back those that ended.
    pub(super) fn sync_notifications(&mut self, cx: &mut Context<Self>) {
        // Until this connection lists its asks, no wait is known to have ended.
        if !self.shared.read(cx).notifications.on
            || !matches!(
                self.shared.read(cx).daemon_state,
                DaemonConnectionState::Connected
            )
            || !self.shared.read(cx).control_plane.has_snapshot()
        {
            return;
        }
        let Some(connection) = self
            .shared
            .read(cx)
            .control_plane
            .active_connection_generation()
        else {
            return;
        };
        let answering: Vec<(PaneId, Option<u64>)> = self
            .shared
            .read(cx)
            .panes
            .keys()
            .copied()
            .filter(|&pane| {
                self.agent_kind(pane, cx).is_some() && self.pane_needs_you(pane, cx).is_some()
            })
            .map(|pane| (pane, self.shared.read(cx).agent_bar.panes.waiting_at(pane)))
            .collect();
        let tree = self.tree(cx);
        let waits = waits(
            &self.shared.read(cx).control_plane.pending_asks,
            &answering,
            |pane| {
                let workspace = pane.and_then(|pane| {
                    let tree = tree.as_ref();
                    tree.projects()
                        .iter()
                        .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane)))
                });
                (
                    pane.and_then(|pane| self.agent_kind(pane, cx)),
                    workspace.map_or_else(String::new, |p| self.shared.read(cx).sanitize(&p.name)),
                )
            },
        );
        let run = self.daemon_run(cx);
        let notices = self.shared.update(cx, |shared, _| {
            let notifications = &mut shared.notifications;
            notifications.notifier.update(
                Instant::now(),
                run,
                connection,
                &waits,
                &mut notifications.windows.turn(),
            )
        });
        post(notices, cx);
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
        if problem_changed {
            cx.notify();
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

    /// Takes back what this window shows, as it goes away.
    pub(super) fn take_back_notifications(&mut self, cx: &mut App) -> Vec<Task<()>> {
        let notices = self.shared.update(cx, |shared, _| {
            shared.notifications.set_front(false);
            shared.notifications.on = false;
            shared.notifications.withdraw_all()
        });
        notices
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
        let answer = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Ok(permission) = answered.recv().await {
                let _ = this.update(cx, |view, cx| {
                    view.shared.update(cx, |shared, _| {
                        shared.notifications.permission = Some(permission)
                    });
                    cx.notify();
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
