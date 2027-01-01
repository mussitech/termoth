//! The settings the daemon applies: its rows in Settings and what is sent to it.

use gpui::Context;

use super::WorkspaceView;
use crate::chrome::daemon_rows::DaemonRowsModel;
use crate::daemon_settings::{APPROVAL_WAITS, DaemonSettingsCommand, HISTORY_SIZES};

/// Where `key` takes the choice in `options`: arrows step, `Home` and `End` go to the ends.
fn stepped<T: Copy + PartialEq>(options: &[T], now: T, key: &str) -> Option<T> {
    let at = options.iter().position(|&other| other == now).unwrap_or(0);
    let last = options.len().saturating_sub(1);
    let next = match key {
        "left" | "up" => at.saturating_sub(1),
        "right" | "down" => at.saturating_add(1).min(last),
        "home" => 0,
        _ => last,
    };
    options.get(next).copied()
}

impl WorkspaceView {
    pub(super) fn daemon_rows_model(&self) -> DaemonRowsModel {
        DaemonRowsModel {
            history_mib: self.daemon_settings.choice.history(),
            approval_wait_secs: self.daemon_settings.choice.approval_wait(),
            daemon_takes: self.daemon.daemon_takes_settings(),
            focus: self.terminal_font.focus,
        }
    }

    pub(super) fn push_daemon_settings(&self) {
        self.daemon
            .set_daemon_settings(self.daemon_settings.choice.wire());
    }

    pub(super) fn run_daemon_settings_command(
        &mut self,
        command: DaemonSettingsCommand,
        cx: &mut Context<Self>,
    ) {
        let unsaved = self.layout_pending();
        match command {
            DaemonSettingsCommand::History(mib) => {
                if self.daemon_settings.choice.history() == mib {
                    return;
                }
                self.daemon_settings
                    .choose(|choice| choice.history_mib = Some(mib), unsaved);
            }
            DaemonSettingsCommand::ApprovalWait(secs) => {
                if self.daemon_settings.choice.approval_wait() == secs {
                    return;
                }
                self.daemon_settings
                    .choose(|choice| choice.approval_wait_secs = Some(secs), unsaved);
            }
        }
        self.push_daemon_settings();
        self.schedule_ui_state_save();
        cx.notify();
    }

    pub(super) fn step_history(&mut self, key: &str, cx: &mut Context<Self>) {
        let now = self.daemon_settings.choice.history();
        if let Some(mib) = stepped(&HISTORY_SIZES, now, key) {
            self.run_daemon_settings_command(DaemonSettingsCommand::History(mib), cx);
        }
    }

    pub(super) fn step_approval_wait(&mut self, key: &str, cx: &mut Context<Self>) {
        let now = self.daemon_settings.choice.approval_wait();
        if let Some(secs) = stepped(&APPROVAL_WAITS, now, key) {
            self.run_daemon_settings_command(DaemonSettingsCommand::ApprovalWait(secs), cx);
        }
    }
}
