//! The settings the daemon applies: what is sent to it.

use gpui::Context;

use super::WorkspaceView;
use crate::daemon_settings::DaemonSettingsCommand;

impl WorkspaceView {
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
        // The file is the truth: this window's copy may be behind it.
        let held = self
            .daemon
            .saved_daemon_settings()
            .is_some_and(|saved| saved.holds(command));
        let saved = held || self.daemon.choose_daemon_setting(command);
        let on_disk = self.daemon.saved_daemon_settings().unwrap_or_default();
        self.daemon_unsaved.note(command, saved, on_disk);
        if saved {
            self.daemon_settings.apply(command);
        }
        self.read_daemon_settings();
        cx.notify();
    }
}
