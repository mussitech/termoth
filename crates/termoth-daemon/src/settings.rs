//! What a client set, until the daemon ends.

use std::sync::{Mutex, MutexGuard};

use termoth_protocol::DaemonSettings;
use termoth_vt::PaneConfig;

use crate::control_plane::{MAX_BROKER_APPROVAL_TIMEOUT_MS, MIN_APPROVAL_TIMEOUT_MS};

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
            approval_wait_ms: settings
                .approval_wait_ms
                .map(|ms| ms.clamp(MIN_APPROVAL_TIMEOUT_MS, MAX_BROKER_APPROVAL_TIMEOUT_MS)),
        };
    }

    pub(crate) fn get(&self) -> DaemonSettings {
        *self.lock()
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
    fn a_client_cannot_set_anything_outside_the_limits() {
        let settings = LiveSettings::default();
        let history = |asked| {
            settings.set(DaemonSettings {
                history_bytes: asked,
                ..DaemonSettings::default()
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

        let wait = |asked| {
            settings.set(DaemonSettings {
                approval_wait_ms: asked,
                ..DaemonSettings::default()
            });
            settings.get().approval_wait_ms
        };
        assert_eq!(wait(Some(u64::MAX)), Some(MAX_BROKER_APPROVAL_TIMEOUT_MS));
        assert_eq!(wait(Some(0)), Some(MIN_APPROVAL_TIMEOUT_MS));
        assert_eq!(wait(None), None);
    }
}
