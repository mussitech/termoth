//! Keeps the daemon on the saved settings, over every connection.

use std::sync::Mutex as StdMutex;

use termoth_daemon::DaemonClient;
use termoth_protocol::DaemonSettings;

use crate::before_save::Before;
use crate::daemon_settings::{DaemonSettingsChoice, DaemonSettingsCommand, DaemonSettingsFiles};
use crate::state_persist::lock;

#[derive(Debug, Default)]
pub(crate) struct SettingsLink {
    /// `None` when there is nowhere to save.
    files: Option<DaemonSettingsFiles>,
    /// What this window changed and has not sent yet.
    changed: StdMutex<DaemonSettings>,
    /// Whether the daemon last told takes them; `None` before any was.
    takes: StdMutex<Option<bool>>,
    /// One send at a time, so the last one to arrive is the newest.
    order: tokio::sync::Mutex<()>,
}

impl SettingsLink {
    pub(crate) fn new(files: Option<DaemonSettingsFiles>) -> Self {
        Self {
            files,
            ..Self::default()
        }
    }

    pub(crate) fn saves(&self) -> bool {
        self.files.is_some()
    }

    /// The choice in force, over what the reader last `known`; `None` when there is nowhere to
    /// save one.
    pub(crate) fn saved(&self, known: DaemonSettingsChoice) -> Option<DaemonSettingsChoice> {
        self.files.as_ref().map(|files| files.read(known))
    }

    /// Saves one change and holds it for [`Self::send_changed`]. When it could not be saved
    /// nothing changes, and the error is what was saved then.
    pub(crate) fn choose(&self, command: DaemonSettingsCommand) -> Result<(), Before> {
        // shortcut: a few bytes written on the UI thread, move off it if a slow disk shows.
        if let Some(files) = &self.files
            && let Err(err) = files.save(command)
        {
            tracing::warn!(kind = err.kind(), "failed to save a daemon setting");
            return Err(files.before(command));
        }
        let wire = command.wire();
        let mut changed = lock(&self.changed);
        changed.history_bytes = wire.history_bytes.or(changed.history_bytes);
        changed.approval_wait_ms = wire.approval_wait_ms.or(changed.approval_wait_ms);
        Ok(())
    }

    pub(crate) fn taken(&self) -> Option<bool> {
        *lock(&self.takes)
    }

    /// Sends what is saved now, for a new connection.
    pub(crate) async fn send_saved(&self, client: &DaemonClient) {
        let _order = self.order.lock().await;
        // Dropped before the files are read, which hold it already.
        let changed = std::mem::take(&mut *lock(&self.changed));
        let saved = self
            .saved(DaemonSettingsChoice::default())
            .unwrap_or_default()
            .wire();
        // A file that cannot be read leaves what this window chose.
        let settings = DaemonSettings {
            history_bytes: saved.history_bytes.or(changed.history_bytes),
            approval_wait_ms: saved.approval_wait_ms.or(changed.approval_wait_ms),
        };
        self.send(client, settings).await;
    }

    /// Sends only what changed since the last send.
    pub(crate) async fn send_changed(&self, client: &DaemonClient) {
        let _order = self.order.lock().await;
        let changed = std::mem::take(&mut *lock(&self.changed));
        if changed != DaemonSettings::default() {
            self.send(client, changed).await;
        }
    }

    async fn send(&self, client: &DaemonClient, settings: DaemonSettings) {
        match tokio::time::timeout(
            crate::runtime::RPC_TIMEOUT,
            client.set_daemon_settings(settings),
        )
        .await
        {
            Ok(Ok(takes)) => *lock(&self.takes) = Some(takes),
            Ok(Err(err)) => tracing::debug!(error = %err, "daemon settings not sent"),
            Err(_) => tracing::debug!("daemon settings not answered in time"),
        }
    }
}
