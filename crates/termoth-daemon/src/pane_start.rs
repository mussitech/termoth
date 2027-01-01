//! Starts a pane's process off the async runtime.
//!
//! The parent waits for the child to change directory, and looks the program up before that, so a
//! stalled mount, home or program path may hold a start forever. A process that starts after its
//! caller stopped waiting is closed.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use termoth_pty::{PtyConfig, PtyError, PtySession, default_working_dir};

use crate::DaemonError;
use crate::offload::{Failed, Offload, Slot};

/// Room for a slow but healthy start (a cold disk, a virus scanner), and with the directory lookup
/// before it still well inside a client's request timeout.
const PANE_START_WAIT: Duration = Duration::from_secs(5);
/// A stuck start holds a thread, a PTY's descriptors and possibly a forked child, so few may.
/// A client connection starts one at a time, so healthy starts alone do not reach this.
const MAX_PANE_STARTS: usize = 16;

type Start = dyn Fn(PtyConfig) -> Result<PtySession, PtyError> + Send + Sync;

/// A started session until its caller takes it. Dropped before that, it is closed.
struct Unclaimed {
    pty: Option<PtySession>,
    slot: Option<Slot>,
}

impl Drop for Unclaimed {
    fn drop(&mut self) {
        let Some(pty) = self.pty.take() else {
            return;
        };
        let slot = self.slot.take();
        if let Some(slot) = &slot {
            // A stopping daemon waits for the close.
            slot.renew(PANE_START_WAIT);
        }
        // Closing blocks, and this may run on a runtime worker. If the thread cannot start, the
        // closure is dropped right here, which closes the session all the same.
        let _ = thread::Builder::new()
            .name("termoth-pane-reap".to_owned())
            .spawn(move || {
                drop(pty);
                drop(slot);
            });
    }
}

pub(crate) struct PaneStarts {
    offload: Offload,
    start: Arc<Start>,
}

impl Default for PaneStarts {
    fn default() -> Self {
        Self {
            offload: Offload::new("termoth-pane-start", MAX_PANE_STARTS, PANE_START_WAIT),
            start: Arc::new(PtySession::spawn),
        }
    }
}

impl PaneStarts {
    /// Waits for every start that is not late, one being closed included.
    pub(crate) async fn settled(&self) {
        self.offload.settled().await;
    }

    /// The started session, and the directory it started in: the configured one, else, if
    /// `report_default_dir`, the default one where that can be told.
    pub(crate) async fn start(
        &self,
        config: PtyConfig,
        report_default_dir: bool,
    ) -> Result<(PtySession, Option<PathBuf>), DaemonError> {
        let program = config.program.clone();
        let failed = |reason: &str| {
            DaemonError::Pty(PtyError::SpawnFailed {
                program: program
                    .clone()
                    .unwrap_or_else(|| "default shell".to_owned()),
                reason: reason.to_owned(),
            })
        };
        let start = Arc::clone(&self.start);
        let (started, dir) = self
            .offload
            .run(None, move |slot| {
                let dir = match &config.cwd {
                    Some(dir) => Some(dir.clone()),
                    None if report_default_dir => default_working_dir(&config.env),
                    None => None,
                };
                let started = start(config).map(|pty| Unclaimed {
                    pty: Some(pty),
                    slot: Some(slot),
                });
                (started, dir)
            })
            .await
            .map_err(|cause| match cause {
                Failed::Late => failed("the process did not start in time"),
                Failed::Limit => {
                    DaemonError::LimitExceeded("too many pane starts have not finished")
                }
                Failed::NotStarted => failed("the start thread failed"),
            })?;
        match started?.pty.take() {
            Some(pty) => Ok((pty, dir)),
            None => Err(failed("the started session was lost")),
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

        starts.offload.wait = Duration::ZERO;
        let stalled = starts.start(config(Some("stalled")), false).await;
        assert!(matches!(
            stalled,
            Err(DaemonError::Pty(PtyError::SpawnFailed { .. }))
        ));

        starts.offload.wait = LIMIT;
        assert!(starts.start(config(None), false).await.is_ok());

        drop(release);
        let mut running = starts.offload.running.subscribe();
        let closed = running.wait_for(|running| running.jobs.is_empty());
        assert!(tokio::time::timeout(LIMIT, closed).await.is_ok());
        assert!(late_rx.try_recv().is_ok_and(|writer| writer.is_closed()));
    }
}
