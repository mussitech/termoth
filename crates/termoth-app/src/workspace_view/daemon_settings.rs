//! The settings the daemon applies: what is sent to it.

use gpui::Context;
use termoth_protocol::ApprovalLevel;

use super::WorkspaceView;
use crate::daemon_settings::{DaemonSettingsChoice, DaemonSettingsCommand};

impl WorkspaceView {
    /// Shows the values in force: another window may have changed them.
    pub(super) fn read_daemon_settings(&mut self, cx: &mut Context<Self>) {
        self.app
            .model
            .update(cx, |model, cx| model.read_daemon_settings(cx));
    }

    pub(super) fn choose_level(&mut self, level: ApprovalLevel, cx: &mut Context<Self>) {
        let failed = self
            .shared
            .read(cx)
            .daemon
            .choose_approval_level(level)
            .err()
            .flatten();
        self.app.model.update(cx, |model, cx| {
            model.note_approval_level(level, failed, cx);
        });
        cx.notify();
    }

    pub(super) fn run_daemon_settings_command(
        &mut self,
        command: DaemonSettingsCommand,
        cx: &mut Context<Self>,
    ) {
        // The file is the truth: the model's copy may be behind it.
        let held = self
            .shared
            .read(cx)
            .daemon
            .saved_daemon_settings(DaemonSettingsChoice::default())
            .is_some_and(|saved| saved.holds(command));
        let failed = if held {
            None
        } else {
            self.shared
                .read(cx)
                .daemon
                .choose_daemon_setting(command)
                .err()
        };
        self.app.model.update(cx, |model, cx| {
            model.note_daemon_setting(command, failed, cx);
        });
        cx.notify();
    }
}
