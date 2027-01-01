//! Keeps the daemon on the saved settings, over every connection.

use std::sync::{Mutex as StdMutex, MutexGuard, PoisonError};

use termoth_daemon::DaemonClient;
use termoth_protocol::DaemonSettings;

use crate::daemon_settings::{DaemonSettingsChoice, DaemonSettingsCommand, DaemonSettingsFiles};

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

fn lock<T>(value: &StdMutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SettingsLink {
    pub(crate) fn new(files: Option<DaemonSettingsFiles>) -> Self {
        Self {
            files,
            ..Self::default()
        }
    }

    /// The choice in force, `None` when there is nowhere to save one.
    pub(crate) fn saved(&self) -> Option<DaemonSettingsChoice> {
        self.files.as_ref().map(DaemonSettingsFiles::read)
    }

    /// Saves one change and holds it for [`Self::send_changed`]. `false` when it could not be
    /// saved, and then nothing changes.
    pub(crate) fn choose(&self, command: DaemonSettingsCommand) -> bool {
        // shortcut: a few bytes written on the UI thread, move off it if a slow disk shows.
        if let Some(files) = &self.files
            && let Err(err) = files.save(command)
        {
            tracing::warn!(kind = err.kind(), "failed to save a daemon setting");
            return false;
        }
        let wire = command.wire();
        let mut changed = lock(&self.changed);
        changed.history_bytes = wire.history_bytes.or(changed.history_bytes);
        changed.approval_wait_ms = wire.approval_wait_ms.or(changed.approval_wait_ms);
        true
    }

    pub(crate) fn taken(&self) -> Option<bool> {
        *lock(&self.takes)
    }

    /// Sends what is saved now, for a new connection.
    pub(crate) async fn send_saved(&self, client: &DaemonClient) {
        let _order = self.order.lock().await;
        // Dropped before the files are read, which hold it already.
        let changed = std::mem::take(&mut *lock(&self.changed));
        let saved = self.saved().map_or(changed, |choice| choice.wire());
        self.send(client, saved).await;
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
