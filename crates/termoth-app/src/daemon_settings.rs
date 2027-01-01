//! The settings the daemon applies: what is saved, and what is sent to it.

use serde::{Deserialize, Deserializer, Serialize};
use termoth_protocol::DaemonSettings;

/// History of each terminal, in MiB.
pub const HISTORY_SIZES: [u16; 5] = [8, 16, 32, 64, 128];
const DEFAULT_HISTORY: u16 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonSettingsCommand {
    History(u16),
}

/// The person's choice as saved with the layout; each part is absent until they make it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DaemonSettingsChoice {
    #[serde(
        default,
        deserialize_with = "history_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub history_mib: Option<u16>,
}

impl DaemonSettingsChoice {
    #[must_use]
    pub fn history(&self) -> u16 {
        self.history_mib.unwrap_or(DEFAULT_HISTORY)
    }

    /// What the daemon is told: nothing chosen stays its own default.
    #[must_use]
    pub fn wire(&self) -> DaemonSettings {
        DaemonSettings {
            history_bytes: self.history_mib.map(|mib| u64::from(mib) * 1024 * 1024),
        }
    }
}

fn history_or_none<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u16>, D::Error> {
    Ok(serde_json::Value::deserialize(deserializer)?
        .as_u64()
        .and_then(|saved| {
            HISTORY_SIZES
                .into_iter()
                .find(|&size| u64::from(size) == saved)
        }))
}

/// The choice of one window. A layout without a value never clears one.
#[derive(Debug, Default)]
pub struct SavedDaemonSettings {
    pub choice: DaemonSettingsChoice,
    keep_over_load: bool,
}

impl SavedDaemonSettings {
    #[must_use]
    pub fn new(choice: DaemonSettingsChoice) -> Self {
        Self {
            choice,
            keep_over_load: false,
        }
    }

    /// `unsaved` makes the next [`Self::load`] keep this window's choice.
    pub fn choose(&mut self, change: impl FnOnce(&mut DaemonSettingsChoice), unsaved: bool) {
        change(&mut self.choice);
        self.keep_over_load |= unsaved;
    }

    /// Takes the choice of a loaded layout.
    pub fn load(&mut self, stored: &DaemonSettingsChoice) -> DaemonSettingsChoice {
        if !std::mem::take(&mut self.keep_over_load) {
            self.choice.history_mib = stored.history_mib.or(self.choice.history_mib);
        }
        self.choice
    }
}
