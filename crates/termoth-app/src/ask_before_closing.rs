//! When closing and quitting ask before they end something.

use serde::{Deserialize, Serialize};

/// Only a person is ever asked: command line, hook and daemon requests end things at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskBeforeClosing {
    #[default]
    WhenRunning,
    Always,
    Never,
}

impl AskBeforeClosing {
    pub const ALL: [Self; 3] = [Self::WhenRunning, Self::Always, Self::Never];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WhenRunning => "When something is running",
            Self::Always => "Always",
            Self::Never => "Never",
        }
    }
}
