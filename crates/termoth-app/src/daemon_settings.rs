//! The settings the daemon applies: what is saved, and what is sent to it.
//!
//! Each has a file of its own beside the layout. Every window writes the layout whole, so one
//! with an old copy would undo another's choice; here a change writes only what changed, and
//! the file is the truth.

use std::path::{Path, PathBuf};

use termoth_protocol::DaemonSettings;

use crate::state_persist::{StatePersistError, read_state_file_if_present, write_private_file};

/// History of each terminal, in MiB.
pub const HISTORY_SIZES: [u16; 5] = [8, 16, 32, 64, 128];
pub(crate) const DEFAULT_HISTORY: u16 = 32;
/// How long an approval waits, in seconds. The last is the most the daemon keeps one.
pub const APPROVAL_WAITS: [u16; 4] = [30, 60, 120, 300];
/// What `termoth-hook` waits when told nothing.
pub(crate) const DEFAULT_APPROVAL_WAIT: u16 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonSettingsCommand {
    History(u16),
    ApprovalWait(u16),
}

/// The choices that could not be saved, each with what was saved at that moment.
#[derive(Debug, Clone, Copy, Default)]
pub struct DaemonUnsaved {
    history: Option<(u16, Option<u16>)>,
    approval_wait: Option<(u16, Option<u16>)>,
}

impl DaemonUnsaved {
    /// Notes how saving `command` went; `on_disk` is what is saved now.
    pub fn note(
        &mut self,
        command: DaemonSettingsCommand,
        saved: bool,
        on_disk: DaemonSettingsChoice,
    ) {
        match command {
            DaemonSettingsCommand::History(mib) => {
                self.history = (!saved).then_some((mib, on_disk.history_mib));
            }
            DaemonSettingsCommand::ApprovalWait(secs) => {
                self.approval_wait = (!saved).then_some((secs, on_disk.approval_wait_secs));
            }
        }
    }

    #[must_use]
    pub fn history(&self) -> bool {
        self.history.is_some()
    }

    #[must_use]
    pub fn approval_wait(&self) -> bool {
        self.approval_wait.is_some()
    }

    /// What to save again. One saved over since, by another window, is a later choice and is
    /// dropped instead.
    pub fn due(&mut self, on_disk: DaemonSettingsChoice) -> Vec<DaemonSettingsCommand> {
        self.history
            .take_if(|(_, then)| *then != on_disk.history_mib);
        self.approval_wait
            .take_if(|(_, then)| *then != on_disk.approval_wait_secs);
        let history = self
            .history
            .map(|(mib, _)| DaemonSettingsCommand::History(mib));
        let wait = self
            .approval_wait
            .map(|(secs, _)| DaemonSettingsCommand::ApprovalWait(secs));
        history.into_iter().chain(wait).collect()
    }
}

/// What is chosen; each part is `None` until the person chooses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DaemonSettingsChoice {
    pub history_mib: Option<u16>,
    pub approval_wait_secs: Option<u16>,
}

impl DaemonSettingsChoice {
    #[must_use]
    pub fn history(&self) -> u16 {
        self.history_mib.unwrap_or(DEFAULT_HISTORY)
    }

    #[must_use]
    pub fn approval_wait(&self) -> u16 {
        self.approval_wait_secs.unwrap_or(DEFAULT_APPROVAL_WAIT)
    }

    /// Whether exactly this value was already chosen.
    #[must_use]
    pub fn holds(&self, command: DaemonSettingsCommand) -> bool {
        let mut with = *self;
        with.apply(command);
        with == *self
    }

    pub fn apply(&mut self, command: DaemonSettingsCommand) {
        match command {
            DaemonSettingsCommand::History(mib) => self.history_mib = Some(mib),
            DaemonSettingsCommand::ApprovalWait(secs) => self.approval_wait_secs = Some(secs),
        }
    }
}

impl DaemonSettingsCommand {
    /// What the daemon is told: this one value and no other.
    #[must_use]
    pub fn wire(self) -> DaemonSettings {
        let mut choice = DaemonSettingsChoice::default();
        choice.apply(self);
        choice.wire()
    }
}

impl DaemonSettingsChoice {
    /// What the daemon is told: nothing chosen is left as the daemon has it.
    #[must_use]
    pub fn wire(&self) -> DaemonSettings {
        DaemonSettings {
            history_bytes: self.history_mib.map(|mib| u64::from(mib) * 1024 * 1024),
            approval_wait_ms: self.approval_wait_secs.map(|secs| u64::from(secs) * 1000),
        }
    }
}

const HISTORY_FILE: &str = "daemon-history";
const APPROVAL_WAIT_FILE: &str = "daemon-approval-wait";

/// The saved value, `None` when there is none or it is not one offered.
fn read_value(path: &Path, options: &[u16]) -> Option<u16> {
    match read_state_file_if_present(path) {
        Ok(raw) => {
            let saved: u16 = std::str::from_utf8(raw?.trim_ascii()).ok()?.parse().ok()?;
            options.contains(&saved).then_some(saved)
        }
        Err(err) => {
            tracing::warn!(kind = err.kind(), "could not read a daemon setting");
            None
        }
    }
}

/// Where the choices are saved, named after the layout file they sit beside.
#[derive(Debug, Clone)]
pub struct DaemonSettingsFiles {
    ui_state_path: PathBuf,
}

impl DaemonSettingsFiles {
    #[must_use]
    pub fn beside(ui_state_path: PathBuf) -> Self {
        Self { ui_state_path }
    }

    #[must_use]
    pub fn read(&self) -> DaemonSettingsChoice {
        DaemonSettingsChoice {
            history_mib: read_value(
                &self.ui_state_path.with_file_name(HISTORY_FILE),
                &HISTORY_SIZES,
            ),
            approval_wait_secs: read_value(
                &self.ui_state_path.with_file_name(APPROVAL_WAIT_FILE),
                &APPROVAL_WAITS,
            ),
        }
    }

    /// Writes the one value that changed, at once.
    ///
    /// # Errors
    ///
    /// The file could not be replaced safely.
    pub fn save(&self, command: DaemonSettingsCommand) -> Result<(), StatePersistError> {
        let (name, value) = match command {
            DaemonSettingsCommand::History(mib) => (HISTORY_FILE, mib),
            DaemonSettingsCommand::ApprovalWait(secs) => (APPROVAL_WAIT_FILE, secs),
        };
        write_private_file(
            &self.ui_state_path.with_file_name(name),
            format!("{value}\n").as_bytes(),
        )
    }
}
