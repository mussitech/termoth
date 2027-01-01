//! The view's side of [`crate::notify`], and the keyboard on the rows of
//! [`crate::chrome::attention_rows`].

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, Context, Modifiers, ScrollHandle, Task, WeakEntity, Window, px};
use termoth_protocol::PaneId;

use super::reduced_motion::Motion;
use super::{DaemonConnectionState, JumpTrigger, WorkspaceView, unix_now_ms};
use crate::chrome::attention_rows::{AttentionCommand, AttentionControl, AttentionModel};
use crate::chrome::scroll_hint::FADE_DEPTH_PX;
use crate::chrome::terminal_font_rows::TerminalControl;
use crate::control_plane_state::SettingsSection;
use crate::notify::{Clicked, Notice, Notifier, Now, clicked, waits};
use crate::notify_windows::SharedWindows;
use crate::reduced_motion::MotionChoice;
use crate::state_persist::default_ui_state_path;
use crate::system::{Permission, ask_notification_permission};

/// How long a click waits for the daemon to say what waits.
const CLICK_KEPT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(super) struct Notifications {
    /// The setting as this window last read it. Off until the person turns it on.
    on: bool,
    /// The choice made here is not saved yet.
    unsaved: bool,
    /// The saved setting could not be read.
    unreadable: bool,
    windows: SharedWindows,
    notifier: Notifier,
    /// The window a click comes to, once it is drawn.
    window: Option<AnyWindowHandle>,
    listening: bool,
    /// A click that came before the daemon had said what waits, and when.
    clicked: Option<(String, Instant)>,
    permission: Option<Permission>,
    focus: Option<AttentionControl>,
    row: ScrollHandle,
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
            focus: None,
            row: ScrollHandle::new(),
            _answer: None,
        }
    }

    pub(super) fn set_front(&mut self, active: bool) {
        self.windows.set_front(active);
    }

    pub(super) fn hold_front(&mut self) {
        self.windows.hold_front();
    }

    pub(super) fn model(&self, motion: &Motion) -> AttentionModel {
        AttentionModel {
            notify: self.on,
            unsaved: self.unsaved,
            unreadable: self.unreadable,
            permission: self.permission,
            focus: self.focus,
            notify_row: self.row.clone(),
            motion: motion.saved.choice,
            system_motion: motion.system,
            motion_row: motion.row.clone(),
        }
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
        self.notifications.window = Some(window.window_handle());
        self.notifications.set_front(window.is_window_active());
        if self.notifications.on {
            self.listen_for_notification_clicks(cx);
        }
    }

    /// Only once the setting is on, so that the system is not touched before.
    fn listen_for_notification_clicks(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.notifications.window else {
            return;
        };
        if std::mem::replace(&mut self.notifications.listening, true) {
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
        self.enter_repeat_guard.arm_opening(Instant::now());
        self.notifications.clicked = Some((tag, Instant::now()));
        self.open_clicked_notification(window, cx);
    }

    /// Goes to what was clicked, once the daemon has said what waits. A target that is gone
    /// leaves the window as it is.
    pub(super) fn open_clicked_notification(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.daemon_state, DaemonConnectionState::Connected)
            || !self.control_plane.has_snapshot()
        {
            return;
        }
        let Some(target) = self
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
            } if self.workspace.contains_pane(pane) => (Some(pane), false),
            Clicked::Wait {
                pane: None,
                approval: true,
                ..
            } => (None, true),
            Clicked::Wait { .. } => return,
            Clicked::More { .. } => (
                None,
                !self
                    .panes
                    .keys()
                    .any(|&pane| self.pane_needs_you(pane).is_some()),
            ),
        };
        self.dismiss_inline_rename_if_active(window, cx);
        if self.control_plane.settings_open {
            self.close_settings(window, cx);
        }
        self.close_transient_overlays(cx);
        match pane {
            Some(pane) => self.jump_to_waiting(pane, JumpTrigger::Enter, window, cx),
            None if list => self.open_asks_hub(window, cx),
            None => self.go_to_next_waiting(None, JumpTrigger::Enter, window, cx),
        }
        // Again, as the jump counts only `Enter`.
        self.enter_repeat_guard.arm_opening(Instant::now());
        cx.notify();
    }

    /// The daemon run that pane and approval ids belong to.
    fn daemon_run(&self) -> u64 {
        let daemon = self.layout_daemon;
        daemon
            .instance_id
            .or(daemon.pid.map(u64::from))
            .unwrap_or(0)
    }

    /// Tells the system of the waits that began, and takes back those that ended.
    pub(super) fn sync_notifications(&mut self, cx: &mut Context<Self>) {
        // Until this connection lists its asks, no wait is known to have ended.
        if !self.notifications.on
            || !matches!(self.daemon_state, DaemonConnectionState::Connected)
            || !self.control_plane.has_snapshot()
        {
            return;
        }
        let Some(connection) = self.control_plane.active_connection_generation() else {
            return;
        };
        let answering: Vec<PaneId> = self
            .panes
            .keys()
            .copied()
            .filter(|&pane| self.agent_kind(pane).is_some() && self.pane_needs_you(pane).is_some())
            .collect();
        let waits = waits(&self.control_plane.pending_asks, &answering, |pane| {
            let workspace = pane.and_then(|pane| {
                let projects = self.workspace.projects();
                projects
                    .iter()
                    .find(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane)))
            });
            (
                pane.and_then(|pane| self.agent_kind(pane)),
                workspace.map_or_else(String::new, |p| self.sanitize(&p.name)),
            )
        });
        let run = self.daemon_run();
        let notices = self.notifications.notifier.update(
            Now {
                at: Instant::now(),
                unix_ms: unix_now_ms(),
            },
            run,
            connection,
            &waits,
            &mut self.notifications.windows.turn(),
        );
        post(notices, cx);
    }

    /// Takes up a change of the setting made in another window.
    pub(super) fn refresh_notification_choice(&mut self, cx: &mut Context<Self>) {
        let on = self.notifications.windows.on();
        let problem = (
            self.notifications.windows.unsaved(),
            self.notifications.windows.unreadable(),
        );
        if problem != (self.notifications.unsaved, self.notifications.unreadable) {
            (self.notifications.unsaved, self.notifications.unreadable) = problem;
            cx.notify();
        }
        if on == self.notifications.on {
            return;
        }
        self.notifications.on = on;
        if on {
            self.listen_for_notification_clicks(cx);
        } else {
            self.notifications.permission = None;
            let notices = self.notifications.withdraw_all();
            post(notices, cx);
        }
        cx.notify();
    }

    /// Takes back what this window shows, as it goes away.
    pub(super) fn take_back_notifications(&mut self, cx: &mut App) -> Vec<Task<()>> {
        self.notifications.set_front(false);
        self.notifications.on = false;
        self.notifications
            .withdraw_all()
            .into_iter()
            .filter_map(|notice| match notice {
                Notice::Dismiss(tag) => Some(cx.dismiss_system_notification(&tag)),
                Notice::Show(_) => None,
            })
            .collect()
    }

    fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.refresh_notification_choice(cx);
        // Choosing again what could not be saved or read writes it.
        if on == self.notifications.on
            && !self.notifications.unsaved
            && !self.notifications.unreadable
        {
            return;
        }
        self.notifications.windows.choose(on);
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
        self.notifications._answer = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Ok(permission) = answered.recv().await {
                let _ = this.update(cx, |view, cx| {
                    view.notifications.permission = Some(permission);
                    cx.notify();
                });
            }
        }));
    }

    /// The window is in front again, maybe from the system's settings. A refusal means the system
    /// already asked, so asking again shows no dialog.
    pub(super) fn recheck_notification_refusal(&mut self, cx: &mut Context<Self>) {
        if self.notifications.on && self.notifications.permission == Some(Permission::Refused) {
            self.ask_to_notify(cx);
        }
    }

    /// Settings was opened or changed tab.
    pub(super) fn open_attention_rows(&mut self, cx: &mut Context<Self>) {
        self.notifications.focus = None;
        self.refresh_system_motion(cx);
        self.refresh_notification_choice(cx);
        // Not for a setting that only could not be read, as asking may show the system's dialog.
        if self.notifications.on
            && !self.notifications.unreadable
            && self.control_plane.settings_section == SettingsSection::General
        {
            self.ask_to_notify(cx);
        }
    }

    pub(super) fn run_attention_command(
        &mut self,
        command: AttentionCommand,
        cx: &mut Context<Self>,
    ) {
        match command {
            AttentionCommand::Notify(on) => self.set_notifications(on, cx),
            AttentionCommand::Motion(choice) => self.choose_motion(choice, cx),
        }
    }

    /// `Tab` from the `TERMINAL` rows through these and back, and arrows on the one focused.
    /// `false` leaves the key to those rows.
    pub(super) fn handle_attention_key(
        &mut self,
        key: &str,
        mods: &Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.control_plane.settings_section != SettingsSection::General
            || mods.platform
            || mods.control
            || mods.alt
        {
            return false;
        }
        let Some(focus) = self.notifications.focus else {
            let enters = match (self.terminal_font.focus, mods.shift) {
                _ if key != "tab" => return false,
                (Some(TerminalControl::Folder), false) => AttentionControl::Notify,
                (Some(TerminalControl::Size) | None, true) => AttentionControl::Motion,
                _ => return false,
            };
            self.terminal_font.focus = None;
            self.focus_attention_row(enters);
            return true;
        };
        match (focus, key) {
            (AttentionControl::Notify, "tab") if !mods.shift => {
                self.focus_attention_row(AttentionControl::Motion);
            }
            (AttentionControl::Motion, "tab") if mods.shift => {
                self.focus_attention_row(AttentionControl::Notify);
            }
            // Their own cycle starts at one end with `Tab` and at the other with `Shift-Tab`.
            (_, "tab") => {
                self.notifications.focus = None;
                self.terminal_font.focus = None;
                return self.handle_terminal_font_key(key, mods, cx);
            }
            (AttentionControl::Notify, "left" | "up" | "home") => {
                self.set_notifications(false, cx);
            }
            (AttentionControl::Notify, "right" | "down" | "end") => {
                self.set_notifications(true, cx);
            }
            (AttentionControl::Motion, "left" | "up" | "right" | "down" | "home" | "end") => {
                self.step_motion(key, cx);
            }
            _ => return false,
        }
        true
    }

    /// Chooses the option next to the shown one, stopping at the ends.
    fn step_motion(&mut self, key: &str, cx: &mut Context<Self>) {
        let (choice, system) = (self.reduced_motion.saved.choice, self.reduced_motion.system);
        let options = MotionChoice::options(system);
        let shown = MotionChoice::shown(choice, system);
        let at = options.iter().position(|&o| o == shown).unwrap_or(0);
        let next = match key {
            "left" | "up" => at.saturating_sub(1),
            "right" | "down" => at + 1,
            "home" => 0,
            _ => options.len() - 1,
        };
        if let Some(&next) = options.get(next).filter(|&&next| next != shown) {
            self.choose_motion(next, cx);
        }
    }

    /// Focuses a row and scrolls until it is clear of the top and bottom fades.
    fn focus_attention_row(&mut self, control: AttentionControl) {
        self.notifications.focus = Some(control);
        let row = match control {
            AttentionControl::Notify => self.notifications.row.bounds(),
            AttentionControl::Motion => self.reduced_motion.row.bounds(),
        };
        let view = self.settings_scroll.bounds();
        let fade = px(FADE_DEPTH_PX);
        let mut offset = self.settings_scroll.offset();
        if row.bottom() > view.bottom() - fade {
            offset.y -= row.bottom() - view.bottom() + fade;
        } else if row.top() < view.top() + fade {
            offset.y += view.top() + fade - row.top();
        }
        offset.y = offset.y.min(px(0.0));
        self.settings_scroll.set_offset(offset);
    }
}
