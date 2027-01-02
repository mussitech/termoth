//! Starts a pane's process off the async runtime.
//!
//! The parent waits for the child to change directory, and looks the program up before that, so a
//! stalled mount, home or program path may hold a start forever. A process that starts after its
//! caller stopped waiting is closed.

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use termoth_protocol::PaneId;
use termoth_pty::{
    PANE_ID_ENV, PANE_INSTANCE_ENV, PtyConfig, PtyError, PtySession, default_working_dir,
};
use tokio::runtime::Handle;

use crate::DaemonError;
use crate::offload::{Failed, Offload, Slot};
use crate::pane_actor::FORCE_CLOSE_GRACE_MS;

/// Room for a slow but healthy start (a cold disk, a virus scanner), and with the directory lookup
/// before it still well inside a client's request timeout.
const PANE_START_WAIT: Duration = Duration::from_secs(5);
/// A stuck start holds a thread, a PTY's descriptors and possibly a forked child. No start begins
/// while this many are late; those on time are one to a connection, and are never refused.
const MAX_PANE_STARTS: usize = 16;

// A client gets a refusal as its message only, and matches on these to tell them apart.
/// The start was run and is late.
pub const PANE_START_LATE: &str =
    "the pane start ran out of time; it may still run briefly before it is closed";
/// An earlier, same start is late, so this one was not run.
pub const PANE_START_STUCK: &str = "a pane start with this program, environment and directory has \
                                    not finished; this one was not run";
/// Too many starts are late, so this one was not run.
pub const PANE_START_LIMIT: &str = "too many pane starts have not finished; this one was not run";

type Start = dyn Fn(PtyConfig) -> Result<PtySession, PtyError> + Send + Sync;

/// A started session until its caller takes it. Dropped before that, it is forced closed.
struct Unclaimed(Option<(PtySession, Slot)>);

impl Drop for Unclaimed {
    fn drop(&mut self) {
        let Some((pty, slot)) = self.0.take() else {
            return;
        };
        tracing::warn!(
            after = ?slot.age(),
            "closing a pane process that started after its caller stopped waiting"
        );
        let grace = Duration::from_millis(FORCE_CLOSE_GRACE_MS);
        // A stopping daemon waits for the close.
        slot.renew(grace + PANE_START_WAIT);
        let close = move || {
            let _ = pty.close_with_grace(grace);
            drop(slot);
        };
        // Closing blocks. This is the start's own thread, unless the answer was already on its
        // way when the caller gave up.
        match Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(close)),
            Err(_) => close(),
        }
    }
}

pub(crate) struct PaneStarts {
    offload: Offload,
    start: Arc<Start>,
    seed: RandomState,
    instance_id: u64,
}

impl Default for PaneStarts {
    fn default() -> Self {
        Self {
            offload: Offload::new("termoth-pane-start", MAX_PANE_STARTS, PANE_START_WAIT),
            start: Arc::new(PtySession::spawn),
            seed: RandomState::new(),
            instance_id: 0,
        }
    }
}

impl PaneStarts {
    /// For the daemon whose `DaemonInfo` reports `instance_id`.
    pub(crate) fn for_daemon(instance_id: u64) -> Self {
        Self {
            instance_id,
            ..Self::default()
        }
    }

    /// Waits for every start that is not late, one being closed included.
    pub(crate) async fn settled(&self) {
        self.offload.settled().await;
    }

    /// The started session, and the directory it started in: the configured one, else, if
    /// `report_default_dir`, the default one where that can be told. The process is told it runs
    /// in `pane_id`, whatever `config` or the daemon's own environment says.
    pub(crate) async fn start(
        &self,
        mut config: PtyConfig,
        pane_id: PaneId,
        report_default_dir: bool,
    ) -> Result<(PtySession, Option<PathBuf>), DaemonError> {
        // Only a start with the same program and environment in the same directory is taken to
        // stall the same way. The key outlives a stuck start's caller and the environment may
        // hold secrets, so it keeps a hash of them only.
        let key = (
            config.cwd.clone().unwrap_or_default(),
            self.seed
                .hash_one((&config.program, &config.env))
                .to_string(),
        );
        // After the key, which the id of each new pane would otherwise change. The last of a
        // repeated name wins.
        config.env.extend([
            (PANE_ID_ENV.to_owned(), pane_id.0.to_string()),
            (PANE_INSTANCE_ENV.to_owned(), self.instance_id.to_string()),
        ]);
        let start = Arc::clone(&self.start);
        let (started, dir) = self
            .offload
            .run(key, move |slot| {
                let dir = match &config.cwd {
                    Some(dir) => Some(dir.clone()),
                    None if report_default_dir => default_working_dir(&config.env),
                    None => None,
                };
                let started = start(config).map(|pty| Unclaimed(Some((pty, slot))));
                (started, dir)
            })
            .await
            // Not a PTY error: the client is told nothing more about those.
            .map_err(|cause| match cause {
                Failed::Late => DaemonError::LimitExceeded(PANE_START_LATE),
                Failed::Stuck => DaemonError::LimitExceeded(PANE_START_STUCK),
                Failed::Limit => DaemonError::LimitExceeded(PANE_START_LIMIT),
                Failed::NotStarted => DaemonError::InternalClosed,
            })?;
        match started?.0.take() {
            Some((pty, _slot)) => Ok((pty, dir)),
            None => Err(DaemonError::InternalClosed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError, mpsc};

    use super::*;

    /// Long enough for any healthy start, and what keeps a broken rule from hanging the test.
    const LIMIT: Duration = Duration::from_secs(30);

    #[tokio::test]
    async fn a_stalled_start_fails_without_holding_back_others_and_is_closed_when_late() {
        let (release, blocked) = mpsc::channel::<()>();
        let blocked = Mutex::new(blocked);
        let (late_tx, late_rx) = mpsc::channel();
        let mut starts = PaneStarts {
            start: Arc::new(move |mut config: PtyConfig| {
                if config.program.take().is_none() {
                    return PtySession::spawn(config);
                }
                // Returns once `release` is dropped.
                let _ = blocked
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recv_timeout(LIMIT);
                let pty = PtySession::spawn(config)?;
                let _ = late_tx.send(pty.writer());
                Ok(pty)
            }),
            ..PaneStarts::default()
        };
        let config = |program: Option<&str>| PtyConfig {
            program: program.map(str::to_owned),
            grace_period_ms: 50,
            ..PtyConfig::default()
        };

        // A start still on time takes up none of the limit.
        starts.offload.wait = LIMIT;
        starts.offload.max = 1;
        {
            let mut on_time =
                std::pin::pin!(starts.start(config(Some("stalled")), PaneId(1), false));
            tokio::select! {
                biased;
                _ = &mut on_time => {}
                other = starts.start(config(None), PaneId(2), false) => assert!(other.is_ok()),
            }
        }
        starts.offload.max = MAX_PANE_STARTS;

        starts.offload.wait = Duration::ZERO;
        let stalled = starts
            .start(config(Some("stalled")), PaneId(3), false)
            .await;
        assert!(matches!(stalled, Err(DaemonError::LimitExceeded(_))));
        // The same start is not run again, for another pane either; the one below, which differs,
        // is.
        let again = starts
            .start(config(Some("stalled")), PaneId(4), false)
            .await;
        assert!(matches!(
            again,
            Err(DaemonError::LimitExceeded(PANE_START_STUCK))
        ));

        starts.offload.wait = LIMIT;
        assert!(starts.start(config(None), PaneId(5), false).await.is_ok());

        drop(release);
        let mut running = starts.offload.running.subscribe();
        let closed = running.wait_for(|running| running.jobs.is_empty());
        assert!(tokio::time::timeout(LIMIT, closed).await.is_ok());
        let late: Vec<_> = late_rx.try_iter().collect();
        assert_eq!(late.len(), 2);
        assert!(late.iter().all(|writer| writer.is_closed()));
    }
}
