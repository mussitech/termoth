//! Looks up a requested pane directory off the async runtime.
//!
//! A lookup on a stalled network mount may never return, so each request runs its own on its own
//! thread and waits for it only briefly. A directory with a lookup that outlived that wait and is
//! still running gets no further thread, and at most [`MAX_CWD_PROBES`] run at once.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

/// Well inside a client's request timeout.
const CWD_PROBE_WAIT: Duration = Duration::from_secs(1);
/// Far more than the panes opened within one wait, so only lookups that do not return can use it
/// up, and those cost no more than this many parked threads.
const MAX_CWD_PROBES: usize = 32;

type IsDir = dyn Fn(&Path) -> bool + Send + Sync;

/// Why a requested directory is not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unused {
    /// Not a local absolute path.
    Invalid,
    Missing,
    /// No answer in time, now or from an earlier lookup that is still running.
    Late,
    /// [`MAX_CWD_PROBES`] lookups are running.
    Limit,
    /// The lookup thread could not start or died.
    NotStarted,
}

#[derive(Default)]
struct Running {
    next_id: u64,
    /// The directory of each running lookup, and when its caller stops waiting.
    lookups: HashMap<u64, (PathBuf, Instant)>,
}

fn lock(running: &Mutex<Running>) -> MutexGuard<'_, Running> {
    running.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held by a lookup thread: one of the [`MAX_CWD_PROBES`].
struct Slot {
    running: Arc<Mutex<Running>>,
    id: u64,
}

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.running).lookups.remove(&self.id);
    }
}

pub(crate) struct CwdProbes {
    running: Arc<Mutex<Running>>,
    is_dir: Arc<IsDir>,
    wait: Duration,
}

impl Default for CwdProbes {
    fn default() -> Self {
        Self {
            running: Arc::default(),
            is_dir: Arc::new(|dir| std::fs::metadata(dir).is_ok_and(|meta| meta.is_dir())),
            wait: CWD_PROBE_WAIT,
        }
    }
}

impl CwdProbes {
    /// `dir`, if it answers in time that it is a directory.
    pub(crate) async fn find_dir(&self, dir: PathBuf) -> Result<PathBuf, Unused> {
        let slot = self.claim(&dir)?;
        let (answer_tx, answer_rx) = oneshot::channel();
        let is_dir = Arc::clone(&self.is_dir);
        let looked_up = dir.clone();
        thread::Builder::new()
            .name("termoth-cwd-probe".to_owned())
            .spawn(move || {
                let found = is_dir(&looked_up);
                // Freed first, so the caller never finds its own answered lookup still running.
                drop(slot);
                let _ = answer_tx.send(found);
            })
            .map_err(|_| Unused::NotStarted)?;
        match tokio::time::timeout(self.wait, answer_rx).await {
            Ok(Ok(true)) => Ok(dir),
            Ok(Ok(false)) => Err(Unused::Missing),
            Ok(Err(_)) => Err(Unused::NotStarted),
            Err(_) => Err(Unused::Late),
        }
    }

    fn claim(&self, dir: &Path) -> Result<Slot, Unused> {
        let now = Instant::now();
        let mut running = lock(&self.running);
        if running
            .lookups
            .values()
            .any(|(other, late_at)| other == dir && now >= *late_at)
        {
            return Err(Unused::Late);
        }
        if running.lookups.len() >= MAX_CWD_PROBES {
            return Err(Unused::Limit);
        }
        running.next_id += 1;
        let id = running.next_id;
        running
            .lookups
            .insert(id, (dir.to_path_buf(), now + self.wait));
        Ok(Slot {
            running: Arc::clone(&self.running),
            id,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    /// Long enough for any healthy lookup, and what keeps a broken rule from hanging the test.
    const LIMIT: Duration = Duration::from_secs(30);

    #[tokio::test]
    async fn a_stalled_directory_falls_back_without_holding_back_others() {
        let (release, blocked) = mpsc::channel::<()>();
        let blocked = Mutex::new(blocked);
        let mut probes = CwdProbes {
            is_dir: Arc::new(move |dir| {
                if dir.starts_with("mount") {
                    // Returns once `release` is dropped.
                    let _ = blocked
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .recv_timeout(LIMIT);
                }
                true
            }),
            ..CwdProbes::default()
        };
        let stalled = |n: usize| PathBuf::from(format!("mount/{n}"));
        let running = |probes: &CwdProbes| lock(&probes.running).lookups.len();

        probes.wait = Duration::ZERO;
        for n in 1..MAX_CWD_PROBES {
            assert_eq!(probes.find_dir(stalled(n)).await, Err(Unused::Late));
        }
        probes.wait = LIMIT;
        let good = PathBuf::from("local");
        assert_eq!(probes.find_dir(good.clone()).await, Ok(good));

        // A stuck directory asked for again gets no second thread.
        assert_eq!(probes.find_dir(stalled(1)).await, Err(Unused::Late));
        assert_eq!(running(&probes), MAX_CWD_PROBES - 1);

        probes.wait = Duration::ZERO;
        let last = probes.find_dir(stalled(MAX_CWD_PROBES)).await;
        assert_eq!(last, Err(Unused::Late));
        let over = probes.find_dir(stalled(MAX_CWD_PROBES + 1)).await;
        assert_eq!(over, Err(Unused::Limit));
        assert_eq!(running(&probes), MAX_CWD_PROBES);
        drop(release);
    }
}
