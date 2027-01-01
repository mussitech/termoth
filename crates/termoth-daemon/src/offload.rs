//! Runs work that may never return, such as a call into a stalled network mount, off the async
//! runtime: each job gets its own thread, its caller waits only briefly, and only so many run at
//! once.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, watch};

/// Why a job gave its caller nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failed {
    /// No answer in time, now or from an earlier job with the same key that is still running.
    Late,
    /// The most jobs allowed are running.
    Limit,
    /// The job thread could not start or died.
    NotStarted,
}

#[derive(Default)]
pub(crate) struct Running {
    next_id: u64,
    /// The key of each running job, and when it counts as late.
    pub(crate) jobs: HashMap<u64, (Option<PathBuf>, Instant)>,
}

/// One of the running jobs, until dropped.
pub(crate) struct Slot {
    running: Arc<watch::Sender<Running>>,
    id: u64,
}

impl Slot {
    /// Counts the job as on time for `wait` from now.
    pub(crate) fn renew(&self, wait: Duration) {
        self.running.send_modify(|running| {
            if let Some((_, late_at)) = running.jobs.get_mut(&self.id) {
                *late_at = Instant::now() + wait;
            }
        });
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.running.send_modify(|running| {
            running.jobs.remove(&self.id);
        });
    }
}

pub(crate) struct Offload {
    pub(crate) running: Arc<watch::Sender<Running>>,
    pub(crate) wait: Duration,
    max: usize,
    thread_name: &'static str,
}

impl Offload {
    pub(crate) fn new(thread_name: &'static str, max: usize, wait: Duration) -> Self {
        Self {
            running: Arc::default(),
            wait,
            max,
            thread_name,
        }
    }

    /// Runs `job` on its own thread. A `key` with a late job still running gets no further one.
    ///
    /// The job holds its [`Slot`] for as long as it is to count as running. An answer nobody waits
    /// for any more is dropped.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        key: Option<&Path>,
        job: impl FnOnce(Slot) -> T + Send + 'static,
    ) -> Result<T, Failed> {
        let slot = self.claim(key)?;
        let (answer_tx, answer_rx) = oneshot::channel();
        thread::Builder::new()
            .name(self.thread_name.to_owned())
            .spawn(move || {
                let _ = answer_tx.send(job(slot));
            })
            .map_err(|_| Failed::NotStarted)?;
        match tokio::time::timeout(self.wait, answer_rx).await {
            Ok(answer) => answer.map_err(|_| Failed::NotStarted),
            Err(_) => Err(Failed::Late),
        }
    }

    /// Waits until every job still running is a late one.
    pub(crate) async fn settled(&self) {
        let mut running = self.running.subscribe();
        let _ = running
            .wait_for(|running| {
                let now = Instant::now();
                running.jobs.values().all(|(_, late_at)| now >= *late_at)
            })
            .await;
    }

    fn claim(&self, key: Option<&Path>) -> Result<Slot, Failed> {
        let now = Instant::now();
        let mut claimed = Err(Failed::Limit);
        self.running.send_if_modified(|running| {
            let stuck = key.is_some()
                && running
                    .jobs
                    .values()
                    .any(|(other, late_at)| other.as_deref() == key && now >= *late_at);
            if stuck {
                claimed = Err(Failed::Late);
            } else if running.jobs.len() < self.max {
                running.next_id += 1;
                let late_at = now + self.wait;
                running
                    .jobs
                    .insert(running.next_id, (key.map(Path::to_path_buf), late_at));
                claimed = Ok(running.next_id);
            }
            claimed.is_ok()
        });
        claimed.map(|id| Slot {
            running: Arc::clone(&self.running),
            id,
        })
    }
}
