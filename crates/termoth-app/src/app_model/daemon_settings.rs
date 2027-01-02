//! The settings the daemon applies, as every window shows them, and the link that saves and
//! sends them.

use std::path::Path;
use std::sync::Arc;

use gpui::Context;
use termoth_protocol::ApprovalLevel;

use super::AppModel;
use crate::before_save::Before;
use crate::daemon_settings::{
    DaemonSettingsChoice, DaemonSettingsCommand, DaemonSettingsFiles, DaemonUnsaved,
};
use crate::settings_link::SettingsLink;

#[derive(Debug)]
pub(super) struct DaemonSettingsState {
    link: Arc<SettingsLink>,
    choice: DaemonSettingsChoice,
    unsaved: DaemonUnsaved,
    /// The approval level saved, as last read.
    level: ApprovalLevel,
}

impl DaemonSettingsState {
    pub(super) fn new(ui_state_path: Option<&Path>) -> Self {
        let link = Arc::new(SettingsLink::new(
            ui_state_path.map(|path| DaemonSettingsFiles::beside(path.to_path_buf())),
        ));
        let choice = link
            .saved(DaemonSettingsChoice::default())
            .unwrap_or_default();
        let level = link.approval_level();
        Self {
            link,
            choice,
            unsaved: DaemonUnsaved::default(),
            level,
        }
    }
}

impl AppModel {
    /// For the connection, which sends what is saved here.
    pub(crate) fn settings_link(&self) -> Arc<SettingsLink> {
        Arc::clone(&self.daemon.link)
    }

    #[must_use]
    pub fn daemon_settings(&self) -> DaemonSettingsChoice {
        self.daemon.choice
    }

    #[must_use]
    pub fn daemon_unsaved(&self) -> &DaemonUnsaved {
        &self.daemon.unsaved
    }

    #[must_use]
    pub fn approval_level(&self) -> ApprovalLevel {
        self.daemon.level
    }

    /// Reads the values in force, and has every window draw them: the level the daemon is on
    /// may have changed too.
    pub fn read_daemon_settings(&mut self, cx: &mut Context<Self>) {
        let daemon = &mut self.daemon;
        daemon.level = daemon.link.approval_level();
        if let Some(saved) = daemon.link.saved(daemon.choice) {
            daemon.choice = saved;
        }
        cx.notify();
    }

    /// Notes how saving `command` went: `failed` is what was saved when it could not be.
    pub fn note_daemon_setting(
        &mut self,
        command: DaemonSettingsCommand,
        failed: Option<Before>,
        cx: &mut Context<Self>,
    ) {
        if failed.is_none() {
            self.daemon.choice.apply(command);
        }
        self.daemon.unsaved.note(command, failed);
        self.read_daemon_settings(cx);
    }

    /// [`Self::note_daemon_setting`] for the approval level.
    pub fn note_approval_level(
        &mut self,
        level: ApprovalLevel,
        failed: Option<Before>,
        cx: &mut Context<Self>,
    ) {
        self.daemon.unsaved.note_level(level, failed);
        self.read_daemon_settings(cx);
    }

    /// What to save again, each handed to one window only.
    pub fn due_daemon_settings(&mut self) -> (Vec<DaemonSettingsCommand>, Option<ApprovalLevel>) {
        (self.daemon.unsaved.due(), self.daemon.unsaved.due_level())
    }
}
