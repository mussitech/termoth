//! The settings the daemon applies: what is saved, and what is sent to it.
//!
//! Each has a file of its own beside the layout. Every window writes the layout whole, so one
//! with an old copy would undo another's choice; here a change writes only what changed, and
//! the file is the truth.

use std::path::{Path, PathBuf};

use termoth_protocol::{ApprovalLevel, DaemonSettings};

use crate::before_save::Before;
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

/// The choices that could not be saved.
#[derive(Debug, Clone, Default)]
pub struct DaemonUnsaved {
    history: Option<(u16, Before)>,
    approval_wait: Option<(u16, Before)>,
    approval_level: Option<(ApprovalLevel, Before)>,
}

impl DaemonUnsaved {
    /// Notes how saving `command` went: `failed` is what was saved when it could not be.
    pub fn note(&mut self, command: DaemonSettingsCommand, failed: Option<Before>) {
        match command {
            DaemonSettingsCommand::History(mib) => {
                self.history = failed.map(|before| (mib, before));
            }
            DaemonSettingsCommand::ApprovalWait(secs) => {
                self.approval_wait = failed.map(|before| (secs, before));
            }
        }
    }

    /// Notes how saving the approval level went, as [`Self::note`] does.
    pub fn note_level(&mut self, level: ApprovalLevel, failed: Option<Before>) {
        self.approval_level = failed.map(|before| (level, before));
    }

    /// The approval level still to be saved.
    #[must_use]
    pub fn approval_level(&self) -> Option<ApprovalLevel> {
        self.approval_level.as_ref().map(|(level, _)| *level)
    }

    /// The level to save again, by the rule of [`Self::due`].
    pub fn due_level(&mut self) -> Option<ApprovalLevel> {
        let (level, before) = self.approval_level.as_ref()?;
        let level = *level;
        match before.replaced()? {
            true => {
                self.approval_level = None;
                None
            }
            false => Some(level),
        }
    }

    /// The history size still to be saved.
    #[must_use]
    pub fn history(&self) -> Option<u16> {
        self.history.as_ref().map(|(mib, _)| *mib)
    }

    /// The approval wait still to be saved.
    #[must_use]
    pub fn approval_wait(&self) -> Option<u16> {
        self.approval_wait.as_ref().map(|(secs, _)| *secs)
    }

    /// What to save again. One saved over since, by another window, is a later choice and is
    /// dropped instead; one whose file cannot be read waits.
    pub fn due(&mut self) -> Vec<DaemonSettingsCommand> {
        let mut due = Vec::new();
        if let Some((mib, before)) = &self.history {
            match before.replaced() {
                Some(true) => self.history = None,
                Some(false) => due.push(DaemonSettingsCommand::History(*mib)),
                None => {}
            }
        }
        if let Some((secs, before)) = &self.approval_wait {
            match before.replaced() {
                Some(true) => self.approval_wait = None,
                Some(false) => due.push(DaemonSettingsCommand::ApprovalWait(*secs)),
                None => {}
            }
        }
        due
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
const APPROVAL_LEVEL_FILE: &str = "daemon-approval-level";

/// How each level is saved.
const fn level_name(level: ApprovalLevel) -> &'static str {
    match level {
        ApprovalLevel::AskMe => "ask-me",
        ApprovalLevel::RiskyOnly => "risky-only",
        ApprovalLevel::Full => "full",
    }
}

/// The saved value, `None` when there is none or it is not one offered. A file that cannot be
/// read leaves the `known` one: it may hold a choice, which a default must not replace.
fn read_value(path: &Path, options: &[u16], known: Option<u16>) -> Option<u16> {
    match read_state_file_if_present(path) {
        Ok(raw) => {
            let saved: u16 = std::str::from_utf8(raw?.trim_ascii()).ok()?.parse().ok()?;
            options.contains(&saved).then_some(saved)
        }
        Err(err) => {
            tracing::warn!(kind = err.kind(), "could not read a daemon setting");
            known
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

    /// What is saved, over what the reader last `known`.
    #[must_use]
    pub fn read(&self, known: DaemonSettingsChoice) -> DaemonSettingsChoice {
        DaemonSettingsChoice {
            history_mib: read_value(
                &self.ui_state_path.with_file_name(HISTORY_FILE),
                &HISTORY_SIZES,
                known.history_mib,
            ),
            approval_wait_secs: read_value(
                &self.ui_state_path.with_file_name(APPROVAL_WAIT_FILE),
                &APPROVAL_WAITS,
                known.approval_wait_secs,
            ),
        }
    }

    /// The chosen approval level: the default when none was chosen, and
    /// [`ApprovalLevel::AskMe`] when what was saved cannot be read.
    #[must_use]
    pub fn approval_level(&self) -> ApprovalLevel {
        let path = self.ui_state_path.with_file_name(APPROVAL_LEVEL_FILE);
        // No file is no choice, even in a folder the checked read would refuse, as on a first
        // start before the folder is made private.
        if std::fs::symlink_metadata(&path)
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        {
            return ApprovalLevel::default();
        }
        match read_state_file_if_present(&path) {
            Ok(None) => ApprovalLevel::default(),
            Ok(Some(raw)) => ApprovalLevel::ALL
                .into_iter()
                .find(|level| level_name(*level).as_bytes() == raw.trim_ascii())
                .unwrap_or(ApprovalLevel::AskMe),
            Err(err) => {
                tracing::warn!(kind = err.kind(), "could not read the approval level");
                ApprovalLevel::AskMe
            }
        }
    }

    /// What the file of the level is now, for a save of it that failed.
    #[must_use]
    pub fn level_before(&self) -> Before {
        Before::of(self.ui_state_path.with_file_name(APPROVAL_LEVEL_FILE))
    }

    /// # Errors
    ///
    /// The file could not be replaced safely.
    pub fn save_approval_level(&self, level: ApprovalLevel) -> Result<(), StatePersistError> {
        write_private_file(
            &self.ui_state_path.with_file_name(APPROVAL_LEVEL_FILE),
            format!("{}\n", level_name(level)).as_bytes(),
        )
    }

    fn path(&self, command: DaemonSettingsCommand) -> PathBuf {
        self.ui_state_path.with_file_name(match command {
            DaemonSettingsCommand::History(_) => HISTORY_FILE,
            DaemonSettingsCommand::ApprovalWait(_) => APPROVAL_WAIT_FILE,
        })
    }

    /// What the file of `command` is now, for a save of it that failed.
    #[must_use]
    pub fn before(&self, command: DaemonSettingsCommand) -> Before {
        Before::of(self.path(command))
    }

    /// Writes the one value that changed, at once.
    ///
    /// # Errors
    ///
    /// The file could not be replaced safely.
    pub fn save(&self, command: DaemonSettingsCommand) -> Result<(), StatePersistError> {
        let (DaemonSettingsCommand::History(value) | DaemonSettingsCommand::ApprovalWait(value)) =
            command;
        write_private_file(&self.path(command), format!("{value}\n").as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_that_cannot_be_read_asks_the_person() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("termoth-level-{}", std::process::id()));
        let files = DaemonSettingsFiles::beside(dir.join("ui.json"));
        // Before the folder exists, and once it does.
        assert_eq!(files.approval_level(), ApprovalLevel::RiskyOnly);
        std::fs::create_dir_all(&dir)?;
        assert_eq!(files.approval_level(), ApprovalLevel::RiskyOnly);
        // Saving makes the folder private, as the reader requires.
        files.save_approval_level(ApprovalLevel::Full)?;
        assert_eq!(files.approval_level(), ApprovalLevel::Full);
        std::fs::write(dir.join(APPROVAL_LEVEL_FILE), "everything")?;
        let unreadable = files.approval_level();
        std::fs::remove_dir_all(&dir)?;
        assert_eq!(unreadable, ApprovalLevel::AskMe);
        Ok(())
    }
}
