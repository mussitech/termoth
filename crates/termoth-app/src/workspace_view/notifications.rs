//! The view's side of [`crate::notify`], and the keyboard on the rows of
//! [`crate::chrome::attention_rows`].

use std::time::Instant;

use gpui::{App, Context, Modifiers, ScrollHandle, Task, WeakEntity, Window, px};
use termoth_protocol::PaneId;

use super::reduced_motion::Motion;
use super::{DaemonConnectionState, JumpTrigger, WorkspaceView};
use crate::agent_panes::{AgentState, agent_state};
use crate::chrome::attention_rows::{AttentionCommand, AttentionControl, AttentionModel};
use crate::chrome::scroll_hint::FADE_DEPTH_PX;
use crate::chrome::terminal_font_rows::TerminalControl;
use crate::control_plane_state::SettingsSection;
use crate::notify::{Notice, Notifier, pane_of_tag, waits};
use crate::reduced_motion::MotionChoice;
use crate::state_persist::SavedSwitch;
use crate::system::{Permission, ask_notification_permission};

#[derive(Debug)]
pub(super) struct Notifications {
    /// Off until the person turns it on.
    pub(super) saved: SavedSwitch,
    notifier: Notifier,
    permission: Option<Permission>,
    focus: Option<AttentionControl>,
    row: ScrollHandle,
    _answer: Option<Task<()>>,
}

impl Notifications {
    pub(super) fn new(choice: Option<bool>) -> Self {
        Self {
            saved: SavedSwitch::new(choice),
            notifier: Notifier::default(),
            permission: None,
            focus: None,
            row: ScrollHandle::new(),
            _answer: None,
        }
    }

    fn on(&self) -> bool {
        self.saved.choice == Some(true)
    }

    pub(super) fn model(&self, motion: &Motion) -> AttentionModel {
        AttentionModel {
            notify: self.on(),
            permission: self.permission,
            focus: self.focus,
            notify_row: self.row.clone(),
            motion: motion.saved.choice,
            system_motion: motion.system,
            motion_row: motion.row.clone(),
        }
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
    /// A click on a notification shows its terminal, and does nothing else.
    pub(super) fn listen_for_notification_clicks(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window = window.window_handle();
        let view = cx.weak_entity();
        cx.on_system_notification_response(move |response, cx| {
            let view = view.clone();
            let _ = window.update(cx, move |_, window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.open_notification(&response.tag, window, cx);
                });
            });
        });
    }

    fn open_notification(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        cx.activate(true);
        window.activate_window();
        if self.control_plane.settings_open {
            self.close_settings(window, cx);
        }
        self.close_transient_overlays(cx);
        match pane_of_tag(tag) {
            Some(pane) => self.jump_to_waiting(pane, JumpTrigger::Direct, window, cx),
            None => self.go_to_next_waiting(None, JumpTrigger::Direct, window, cx),
        }
        cx.notify();
    }

    /// Tells the system of the waits that began, and takes back those that ended.
    pub(super) fn sync_notifications(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Without a daemon no wait is known to have ended.
        if !self.notifications.on()
            || !matches!(self.daemon_state, DaemonConnectionState::Connected)
        {
            return;
        }
        let answering: Vec<PaneId> = self
            .panes
            .keys()
            .copied()
            .filter(|&pane| {
                self.agent_kind(pane).is_some()
                    && agent_state(self.pane_waiting(pane), self.agent_bar.panes.reported(pane))
                        == Some(AgentState::WaitingForYou)
            })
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
        let may_send = !window.is_window_active();
        let notices = self
            .notifications
            .notifier
            .update(Instant::now(), &waits, may_send);
        post(notices, cx);
    }

    fn set_notifications(&mut self, on: bool, window: &Window, cx: &mut Context<Self>) {
        if on == self.notifications.on() {
            return;
        }
        let unsaved = self.layout_pending();
        self.notifications.saved.choose(on, unsaved);
        self.schedule_ui_state_save();
        if on {
            self.ask_to_notify(cx);
            self.sync_notifications(window, cx);
        } else {
            self.notifications.permission = None;
            post(self.notifications.notifier.clear(), cx);
        }
        cx.notify();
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
        if self.notifications.on() && self.notifications.permission == Some(Permission::Refused) {
            self.ask_to_notify(cx);
        }
    }

    /// Settings was opened or changed tab.
    pub(super) fn open_attention_rows(&mut self, cx: &mut Context<Self>) {
        self.notifications.focus = None;
        self.refresh_system_motion(cx);
        if self.notifications.on()
            && self.control_plane.settings_section == SettingsSection::General
        {
            self.ask_to_notify(cx);
        }
    }

    pub(super) fn run_attention_command(
        &mut self,
        command: AttentionCommand,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            AttentionCommand::Notify(on) => self.set_notifications(on, window, cx),
            AttentionCommand::Motion(choice) => self.choose_motion(choice, cx),
        }
    }

    /// `Tab` from the `TERMINAL` rows through these and back, and arrows on the one focused.
    /// `false` leaves the key to those rows.
    pub(super) fn handle_attention_key(
        &mut self,
        key: &str,
        mods: &Modifiers,
        window: &Window,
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
                self.set_notifications(false, window, cx);
            }
            (AttentionControl::Notify, "right" | "down" | "end") => {
                self.set_notifications(true, window, cx);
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
