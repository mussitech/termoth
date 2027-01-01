//! The settings the daemon applies: its rows in Settings and what is sent to it.

use gpui::Context;

use super::WorkspaceView;
use super::new_terminals::stepped;
use crate::chrome::daemon_rows::DaemonRowsModel;
use crate::daemon_settings::{APPROVAL_WAITS, DaemonSettingsCommand, HISTORY_SIZES};

impl WorkspaceView {
    pub(super) fn daemon_rows_model(&self) -> DaemonRowsModel {
        DaemonRowsModel {
            history_mib: self.daemon_settings.history(),
            approval_wait_secs: self.daemon_settings.approval_wait(),
            daemon_takes: self.daemon.daemon_takes_settings(),
            focus: self.terminal_font.focus,
        }
    }

    /// Shows the values in force: another window may have changed them.
    pub(super) fn read_daemon_settings(&mut self) {
        if let Some(saved) = self.daemon.saved_daemon_settings() {
            self.daemon_settings = saved;
        }
    }

    pub(super) fn run_daemon_settings_command(
        &mut self,
        command: DaemonSettingsCommand,
        cx: &mut Context<Self>,
    ) {
        let unchanged = match command {
            DaemonSettingsCommand::History(mib) => self.daemon_settings.history() == mib,
            DaemonSettingsCommand::ApprovalWait(secs) => {
                self.daemon_settings.approval_wait() == secs
            }
        };
        if unchanged || !self.daemon.choose_daemon_setting(command) {
            return;
        }
        self.daemon_settings.apply(command);
        cx.notify();
    }

    pub(super) fn step_history(&mut self, key: &str, cx: &mut Context<Self>) {
        let now = self.daemon_settings.history();
        if let Some(mib) = stepped(&HISTORY_SIZES, now, key) {
            self.run_daemon_settings_command(DaemonSettingsCommand::History(mib), cx);
        }
    }

    pub(super) fn step_approval_wait(&mut self, key: &str, cx: &mut Context<Self>) {
        let now = self.daemon_settings.approval_wait();
        if let Some(secs) = stepped(&APPROVAL_WAITS, now, key) {
            self.run_daemon_settings_command(DaemonSettingsCommand::ApprovalWait(secs), cx);
        }
    }
}
