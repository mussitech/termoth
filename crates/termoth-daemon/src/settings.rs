//! What a client set, until the daemon ends.

use std::sync::{Mutex, MutexGuard};

use termoth_protocol::DaemonSettings;
use termoth_vt::PaneConfig;

const MIB: u64 = 1024 * 1024;
const MIN_HISTORY_BYTES: u64 = 8 * MIB;
const MAX_HISTORY_BYTES: u64 = 128 * MIB;

#[derive(Debug, Default)]
pub(crate) struct LiveSettings(Mutex<DaemonSettings>);

impl LiveSettings {
    fn lock(&self) -> MutexGuard<'_, DaemonSettings> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn set(&self, settings: DaemonSettings) {
        *self.lock() = DaemonSettings {
            history_bytes: settings
                .history_bytes
                .map(|bytes| bytes.clamp(MIN_HISTORY_BYTES, MAX_HISTORY_BYTES)),
        };
    }

    /// The configuration of a pane opened now. Open panes keep theirs: a smaller history would
    /// drop what they hold.
    pub(crate) fn pane_config(&self, mut config: PaneConfig) -> PaneConfig {
        if let Some(bytes) = self.lock().history_bytes
            && let Ok(bytes) = usize::try_from(bytes)
        {
            config.scrollback_max_bytes = bytes;
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_cannot_set_a_history_outside_the_limits() {
        let settings = LiveSettings::default();
        let history = |asked| {
            settings.set(DaemonSettings {
                history_bytes: asked,
            });
            settings
                .pane_config(PaneConfig::default())
                .scrollback_max_bytes as u64
        };

        assert_eq!(history(Some(u64::MAX)), MAX_HISTORY_BYTES);
        assert_eq!(history(Some(0)), MIN_HISTORY_BYTES);
        assert_eq!(
            history(None),
            PaneConfig::default().scrollback_max_bytes as u64
        );
    }
}
