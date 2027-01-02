//! Which connections are apps. The daemon decides under one lock whether an app that quits is the
//! last one, so that quitting never takes the terminals from another app.

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};

use termoth_protocol::AppPresence;

use crate::pane_actor::ClientId;

#[derive(Default)]
struct Connected {
    apps: BTreeSet<ClientId>,
    /// The last app asked to shut down. Final.
    shutting_down: bool,
}

#[derive(Default)]
pub(crate) struct Apps(Mutex<Connected>);

impl Apps {
    fn lock(&self) -> MutexGuard<'_, Connected> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// An app from before [`AppPresence`] is told by what only an app does: showing a pane.
    pub(crate) fn join(&self, client: ClientId) {
        self.lock().apps.insert(client);
    }

    pub(crate) fn leave(&self, client: ClientId) {
        self.lock().apps.remove(&client);
    }

    /// The other apps connected, and whether the daemon shuts down.
    pub(crate) fn answer(&self, client: ClientId, ask: AppPresence) -> (u32, bool) {
        let mut connected = self.lock();
        let others = connected.apps.iter().filter(|&&app| app != client).count();
        let others = u32::try_from(others).unwrap_or(u32::MAX);
        match ask {
            AppPresence::Join => {
                connected.apps.insert(client);
            }
            AppPresence::Look => {}
            AppPresence::ShutdownIfLast => {
                connected.apps.remove(&client);
                connected.shutting_down |= others == 0;
            }
        }
        (others, connected.shutting_down)
    }
}
