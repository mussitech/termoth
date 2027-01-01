//! Runs work that may never return, such as a call into a stalled network mount, off the async
//! runtime: each job gets its own thread and its caller waits only briefly. Once so many jobs are
//! late, no further one starts.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, watch};

/// What a job works on: a directory, and whatever else tells it apart from other jobs there.
pub(crate) type Key = (PathBuf, String);

/// Why a job gave its caller nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failed {
    /// No answer in time. The job is still running.
    Late,
    /// An earlier job with the same key is late and still running, so this one was not run.
    Stuck,
    /// The most late jobs allowed are running, so this one was not run.
    Limit,
    /// The job thread could not start or died.
    NotStarted,
}

#[derive(Default)]
pub(crate) struct Running {
    next_id: u64,
    /// The key of each running job, and when it counts as late.
    pub(crate) jobs: HashMap<u64, (Key, Instant)>,
}

/// One of the running jobs, until dropped.
pub(crate) struct Slot {
    running: Arc<watch::Sender<Running>>,
    id: u64,
    claimed_at: Instant,
}

impl Slot {
    /// How long ago the job was started.
    pub(crate) fn age(&self) -> Duration {
        self.claimed_at.elapsed()
    }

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
    pub(crate) max: usize,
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

    /// Runs `job` on its own thread, unless a job with the same `key`, or `max` jobs in all, are
    /// late. Jobs still on time are never refused: their callers bound how many there are.
    ///
    /// The job holds its [`Slot`] for as long as it is to count as running. An answer nobody waits
    /// for any more is dropped.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        key: Key,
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
        loop {
            let now = Instant::now();
            let last_on_time = running
                .borrow_and_update()
                .jobs
                .values()
                .map(|&(_, late_at)| late_at)
                .filter(|&late_at| late_at > now)
                .max();
            let Some(late_at) = last_on_time else {
                return;
            };
            // A job becoming late changes nothing that could be waited for, so wait for the time.
            tokio::select! {
                _ = running.changed() => {}
                () = tokio::time::sleep_until(late_at.into()) => {}
            }
        }
    }

    fn claim(&self, key: Key) -> Result<Slot, Failed> {
        let now = Instant::now();
        let mut claimed = Err(Failed::Limit);
        self.running.send_if_modified(|running| {
            let late = running.jobs.values().filter(|(_, late_at)| now >= *late_at);
            if late.clone().any(|(other, _)| *other == key) {
                claimed = Err(Failed::Stuck);
            } else if late.count() < self.max {
                running.next_id += 1;
                running.jobs.insert(running.next_id, (key, now + self.wait));
                claimed = Ok(running.next_id);
            }
            claimed.is_ok()
        });
        claimed.map(|id| Slot {
            running: Arc::clone(&self.running),
            id,
            claimed_at: now,
        })
    }
}
