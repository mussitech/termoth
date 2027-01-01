//! Keeps the daemon on the settings of this window, over every connection.

use std::sync::{Mutex as StdMutex, MutexGuard, PoisonError};

use termoth_daemon::DaemonClient;
use termoth_protocol::DaemonSettings;

#[derive(Debug, Default)]
pub(crate) struct SettingsLink {
    wanted: StdMutex<DaemonSettings>,
    /// Whether the daemon last told takes them; `None` before any was.
    takes: StdMutex<Option<bool>>,
    /// One send at a time, each of what is wanted then, so the last one to arrive is the newest.
    order: tokio::sync::Mutex<()>,
}

fn lock<T>(value: &StdMutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SettingsLink {
    pub(crate) fn want(&self, settings: DaemonSettings) {
        *lock(&self.wanted) = settings;
    }

    pub(crate) fn taken(&self) -> Option<bool> {
        *lock(&self.takes)
    }

    pub(crate) async fn send(&self, client: &DaemonClient) {
        let _order = self.order.lock().await;
        let wanted = *lock(&self.wanted);
        match tokio::time::timeout(
            crate::runtime::RPC_TIMEOUT,
            client.set_daemon_settings(wanted),
        )
        .await
        {
            Ok(Ok(takes)) => *lock(&self.takes) = Some(takes),
            Ok(Err(err)) => tracing::debug!(error = %err, "daemon settings not sent"),
            Err(_) => tracing::debug!("daemon settings not answered in time"),
        }
    }
}
