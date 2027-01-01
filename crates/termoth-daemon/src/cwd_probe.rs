//! Looks up a requested pane directory off the async runtime.
//!
//! A lookup on a stalled network mount may never return, so each request runs through [`Offload`],
//! keyed by its directory: a directory with a late lookup gets no further thread, and no lookup
//! starts while [`MAX_CWD_PROBES`] are late.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::offload::{Failed, Offload};

/// Well inside a client's request timeout.
const CWD_PROBE_WAIT: Duration = Duration::from_secs(1);
/// Only late lookups count, so healthy ones are never refused. Each connection has one lookup at a
/// time, so the parked threads stay under this plus the connection limit.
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
    /// [`MAX_CWD_PROBES`] lookups are late.
    Limit,
    /// The lookup thread could not start or died.
    NotStarted,
}

impl From<Failed> for Unused {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::Late | Failed::Stuck => Self::Late,
            Failed::Limit => Self::Limit,
            Failed::NotStarted => Self::NotStarted,
        }
    }
}

pub(crate) struct CwdProbes {
    offload: Offload,
    is_dir: Arc<IsDir>,
}

impl Default for CwdProbes {
    fn default() -> Self {
        Self {
            offload: Offload::new("termoth-cwd-probe", MAX_CWD_PROBES, CWD_PROBE_WAIT),
            is_dir: Arc::new(|dir| std::fs::metadata(dir).is_ok_and(|meta| meta.is_dir())),
        }
    }
}

impl CwdProbes {
    /// `dir`, if it answers in time that it is a directory.
    pub(crate) async fn find_dir(&self, dir: PathBuf) -> Result<PathBuf, Unused> {
        let is_dir = Arc::clone(&self.is_dir);
        let looked_up = dir.clone();
        let found = self
            .offload
            .run((dir.clone(), String::new()), move |slot| {
                let found = is_dir(&looked_up);
                // Freed first, so the caller never finds its own answered lookup still running.
                drop(slot);
                found
            })
            .await?;
        if found { Ok(dir) } else { Err(Unused::Missing) }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError, mpsc};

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
        let running = |probes: &CwdProbes| probes.offload.running.borrow().jobs.len();

        probes.offload.wait = Duration::ZERO;
        for n in 1..MAX_CWD_PROBES {
            assert_eq!(probes.find_dir(stalled(n)).await, Err(Unused::Late));
        }
        probes.offload.wait = LIMIT;
        let good = PathBuf::from("local");
        assert_eq!(probes.find_dir(good.clone()).await, Ok(good));

        // A stuck directory asked for again gets no second thread.
        assert_eq!(probes.find_dir(stalled(1)).await, Err(Unused::Late));
        assert_eq!(running(&probes), MAX_CWD_PROBES - 1);

        probes.offload.wait = Duration::ZERO;
        let last = probes.find_dir(stalled(MAX_CWD_PROBES)).await;
        assert_eq!(last, Err(Unused::Late));
        let over = probes.find_dir(stalled(MAX_CWD_PROBES + 1)).await;
        assert_eq!(over, Err(Unused::Limit));
        assert_eq!(running(&probes), MAX_CWD_PROBES);
        drop(release);
    }
}
