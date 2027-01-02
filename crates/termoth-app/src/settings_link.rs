//! Keeps the daemon on the saved settings, over every connection.

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use termoth_daemon::{ApprovalLevelInForce, DaemonClient};
use termoth_protocol::{ApprovalLevel, DaemonSettings};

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
    /// Who is connected and what was heard from them, checked and written under one lock.
    seats: StdMutex<Seats>,
    bridges: AtomicU64,
}

#[derive(Debug, Default)]
struct Seats {
    /// The newest connection of each open bridge: its generation, and the address of its client.
    newest: HashMap<u64, (u64, usize)>,
    /// Some bridge has connected.
    connected: bool,
    /// What the newest connection's daemon says it is on.
    level_in_force: ApprovalLevelInForce,
    /// Whether that daemon is too old to have levels.
    no_levels: bool,
}

impl Seats {
    /// Whether `client` is still the connection of some bridge, or none was made yet.
    fn is_current(&self, client: &DaemonClient) -> bool {
        let address = std::ptr::from_ref(client).addr();
        !self.connected || self.newest.values().any(|(_, current)| *current == address)
    }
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

    /// The level chosen here. With nowhere to save one, the strictest.
    pub(crate) fn approval_level(&self) -> ApprovalLevel {
        self.files
            .as_ref()
            .map_or(ApprovalLevel::AskMe, DaemonSettingsFiles::approval_level)
    }

    pub(crate) fn level_in_force(&self) -> Option<ApprovalLevel> {
        lock(&self.seats).level_in_force.get()
    }

    pub(crate) fn daemon_has_no_levels(&self) -> bool {
        lock(&self.seats).no_levels
    }

    /// A name for one bridge, whose connections are counted apart from every other's.
    pub(crate) fn add_bridge(&self) -> u64 {
        let seat = self.bridges.fetch_add(1, Ordering::Relaxed);
        lock(&self.seats).newest.insert(seat, (0, 0));
        seat
    }

    /// The bridge is closed: no connection of it says anything more.
    pub(crate) fn remove_bridge(&self, bridge: u64) {
        lock(&self.seats).newest.remove(&bridge);
    }

    /// Says which client a bridge is connected with now, so that an older one of it no longer
    /// says what is in force.
    pub(crate) fn connected(&self, bridge: u64, generation: u64, client: &DaemonClient) {
        let mut seats = lock(&self.seats);
        let Some(current) = seats.newest.get_mut(&bridge) else {
            return;
        };
        if generation >= current.0 {
            *current = (generation, std::ptr::from_ref(client).addr());
            seats.connected = true;
            seats.level_in_force = client.approval_level_in_force();
            seats.no_levels = false;
        }
    }

    /// Saves the level for [`Self::send_level`].
    ///
    /// # Errors
    ///
    /// It could not be saved: what was saved then, `None` when there is nowhere to save.
    pub(crate) fn choose_level(&self, level: ApprovalLevel) -> Result<(), Option<Before>> {
        let Some(files) = &self.files else {
            return Err(None);
        };
        // shortcut: a few bytes written on the UI thread, move off it if a slow disk shows.
        if let Err(err) = files.save_approval_level(level) {
            tracing::warn!(kind = err.kind(), "failed to save the approval level");
            return Err(Some(files.level_before()));
        }
        Ok(())
    }

    /// Tells the daemon the saved level. Until it takes one, it keeps what it had, and a
    /// daemon that was never told asks the person. `true` when the send failed and is worth
    /// trying again.
    pub(crate) async fn send_level(&self, client: &DaemonClient) -> bool {
        let _order = self.order.lock().await;
        let level = self.approval_level();
        let sent = tokio::time::timeout(
            crate::runtime::RPC_TIMEOUT,
            client.set_approval_level(level),
        )
        .await;
        let (no_levels, failed) = match sent {
            Ok(Ok(true)) => (false, false),
            // A daemon too old to have levels.
            Ok(Ok(false)) => (true, false),
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "approval level not taken by the daemon");
                (false, true)
            }
            Err(_) => {
                tracing::warn!("approval level not answered in time");
                (false, true)
            }
        };
        let mut seats = lock(&self.seats);
        // A retry of a replaced connection says nothing about the new one.
        if !seats.is_current(client) {
            return false;
        }
        // Another bridge may have connected since: what this one was told is the later word.
        if !no_levels && !failed {
            seats.level_in_force = client.approval_level_in_force();
        }
        seats.no_levels = no_levels;
        failed
    }

    /// [`Self::send_level`] until the daemon takes it, waiting longer each time. Until then
    /// [`Self::level_in_force`] differs from [`Self::approval_level`].
    ///
    /// shortcut: gives up after about a minute; the next connection or choice sends it again.
    pub(crate) async fn keep_level_sent(&self, client: &DaemonClient) {
        for wait_secs in [1, 2, 4, 8, 16, 32] {
            if !self.send_level(client).await {
                return;
            }
            tokio::time::sleep(Duration::from_secs(wait_secs)).await;
        }
        self.send_level(client).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_that_was_not_saved_is_not_the_chosen_one() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = std::env::temp_dir().join(format!("termoth-unsaved-{}", std::process::id()));
        // A folder where the file goes makes the save fail.
        std::fs::create_dir_all(dir.join("daemon-approval-level"))?;
        let link = SettingsLink::new(Some(DaemonSettingsFiles::beside(dir.join("ui.json"))));
        let chosen = link.choose_level(ApprovalLevel::Full);
        let level = link.approval_level();
        std::fs::remove_dir_all(&dir)?;
        assert!(chosen.is_err());
        assert_ne!(level, ApprovalLevel::Full);
        Ok(())
    }
}
