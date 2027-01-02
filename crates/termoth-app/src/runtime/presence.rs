//! This app among the apps of the daemon: saying it is one, asking who else is there, and ending
//! everything when a person quits.

use std::sync::Arc;
use std::time::Duration;

use termoth_daemon::{DaemonClient, DaemonError};
use termoth_protocol::{AppPresence, PanePidInfo};
use tokio::sync::oneshot;

use super::{
    DaemonBridge, await_embedded_shutdown, clear_active_connection, run_rpc, safe_daemon_error_kind,
};

/// Longest a quit waits to hear who is there, and then for the daemon to take the request.
const QUIT_TIMEOUT: Duration = Duration::from_secs(2);

/// What the daemon said when a quit asked.
#[derive(Debug)]
pub struct Apps {
    /// Other apps connected to it.
    pub others: u32,
    pub daemon_pid: u32,
    pub panes: Vec<PanePidInfo>,
}

/// What the daemon answered when a quit asked.
#[derive(Debug)]
pub enum Look {
    Apps(Apps),
    /// Too old to count apps, so it must be left running.
    TooOld,
    /// Not connected, late or failed: nothing is known.
    NoAnswer,
}

/// Counts this connection as an app. Whether the daemon is on its way out, so that it must not be
/// used.
pub(super) async fn join(client: &DaemonClient) -> bool {
    // A daemon that ends closes what connects to it.
    match run_rpc(client.app_presence(AppPresence::Join)).await {
        Ok(reply) => reply.is_some_and(|(_, shutting_down)| shutting_down),
        Err(err) => {
            tracing::warn!(
                kind = safe_daemon_error_kind(&err),
                "could not tell the daemon that an app connected"
            );
            matches!(err, DaemonError::Disconnected | DaemonError::Io(_))
        }
    }
}

async fn look(client: &DaemonClient) -> Look {
    let others = match client.app_presence(AppPresence::Look).await {
        Ok(Some((others, _))) => others,
        Ok(None) => return Look::TooOld,
        Err(_) => return Look::NoAnswer,
    };
    match client.list_pane_pids().await {
        Ok((daemon_pid, panes)) => Look::Apps(Apps {
            others,
            daemon_pid,
            panes,
        }),
        Err(_) => Look::NoAnswer,
    }
}

impl DaemonBridge {
    pub fn look_for_apps(&self) -> oneshot::Receiver<Look> {
        let (reply, answer) = oneshot::channel();
        let client = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .client
            .clone();
        self.rt.spawn(async move {
            let found = match client {
                Some(client) => tokio::time::timeout(QUIT_TIMEOUT, look(&client))
                    .await
                    .unwrap_or(Look::NoAnswer),
                None => Look::NoAnswer,
            };
            let _ = reply.send(found);
        });
        answer
    }

    /// Stops using the daemon for good, and ends it with every terminal unless another app uses
    /// it. Nothing connects or starts a daemon afterwards, so only quitting may call this.
    pub fn end_everything(&self) -> oneshot::Receiver<()> {
        let (reply, done) = oneshot::channel();
        let (client, shutdown_tx, server_task) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.generation = guard.generation.wrapping_add(1).max(1);
            if let Some(pump) = guard.pump_task.take() {
                pump.abort();
            }
            let client = guard.client.take();
            clear_active_connection(&mut guard);
            (
                client,
                guard.embedded_shutdown.take(),
                guard.embedded_task.take(),
            )
        };
        self.rt.spawn(async move {
            if server_task.as_ref().is_some_and(|task| !task.is_finished()) {
                // The daemon lives in this process, and its terminals end with it either way.
                drop(client);
                await_embedded_shutdown(shutdown_tx, server_task).await;
            } else if let Some(client) = client {
                end_detached(client).await;
            }
            let _ = reply.send(());
        });
        done
    }
}

async fn end_detached(client: Arc<DaemonClient>) {
    let asked = client.app_presence(AppPresence::ShutdownIfLast);
    // `Ok(None)` is a daemon too old to be asked, which the person was told stays.
    if !matches!(tokio::time::timeout(QUIT_TIMEOUT, asked).await, Ok(Ok(_))) {
        tracing::warn!("the daemon did not answer the quit; it may still be running");
    }
}
