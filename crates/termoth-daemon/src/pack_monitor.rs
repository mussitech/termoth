//! Keeps workflow pack scans off the request path.
//!
//! A scan reads user files, which can stall for ever on a network mount. It runs on its own
//! detached thread, one at a time, and callers only ever see the last finished result:
//!
//! - a result is shown for at most [`PACK_STALE_AFTER`] after its scan finished;
//! - a scan that has not returned after that long is reported as stuck. It is never replaced, so
//!   it costs one thread, and it does not hold up shutdown;
//! - a scan that panicked or never started is reported as failed until one succeeds.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use termoth_adapters::PackScan;
use termoth_protocol::PackStatus;

pub(crate) const PACK_STALE_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(crate) enum PackView {
    Ready(Arc<PackScan>),
    /// No recent result yet; one is on its way.
    Pending,
    Stuck,
    Failed,
}

#[derive(Default)]
struct State {
    last: Option<Finished>,
    running_since: Option<Instant>,
    failed: bool,
}

struct Finished {
    roots: Vec<PathBuf>,
    scan: Arc<PackScan>,
    finished_at: Instant,
}

#[derive(Clone, Default)]
pub(crate) struct PackMonitor {
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held by the scan thread. Dropping it ends the run, also when the scan panicked.
struct Running {
    state: Arc<Mutex<State>>,
    finished: Option<Finished>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        state.running_since = None;
        state.failed = self.finished.is_none();
        if let Some(finished) = self.finished.take() {
            state.last = Some(finished);
        }
    }
}

impl PackMonitor {
    /// Returns the last finished scan without waiting, starting `scan` in the background when
    /// none is running and the last one is older than `interval` or used other roots.
    pub(crate) fn view(
        &self,
        roots: Vec<PathBuf>,
        interval: Duration,
        stale_after: Duration,
        scan: impl FnOnce(&[PathBuf]) -> PackScan + Send + 'static,
    ) -> PackView {
        let mut state = lock(&self.state);
        let view = match (&state.last, state.running_since) {
            (Some(last), _) if last.finished_at.elapsed() < stale_after => {
                PackView::Ready(Arc::clone(&last.scan))
            }
            (_, Some(since)) if since.elapsed() >= stale_after => PackView::Stuck,
            _ if state.failed => PackView::Failed,
            _ => PackView::Pending,
        };
        let due = state.running_since.is_none()
            && state
                .last
                .as_ref()
                .is_none_or(|last| last.roots != roots || last.finished_at.elapsed() >= interval);
        if !due {
            return view;
        }
        state.running_since = Some(Instant::now());
        drop(state);

        let shared = Arc::clone(&self.state);
        let spawned = thread::Builder::new()
            .name("termoth-pack-scan".to_owned())
            .spawn(move || {
                let mut running = Running {
                    state: shared,
                    finished: None,
                };
                let scan = Arc::new(scan(&roots));
                // Warned when the count changes, not on every scan.
                let invalid = invalid_count(&scan);
                let before = lock(&running.state)
                    .last
                    .as_ref()
                    .map(|last| invalid_count(&last.scan));
                if invalid > 0 && before != Some(invalid) {
                    tracing::warn!(invalid, "some workflow pack files are invalid");
                }
                running.finished = Some(Finished {
                    roots,
                    scan,
                    finished_at: Instant::now(),
                });
            });
        let Err(err) = spawned else {
            return view;
        };
        {
            let mut state = lock(&self.state);
            state.running_since = None;
            state.failed = true;
        }
        tracing::warn!(error = %err, "could not start a workflow pack scan");
        match view {
            PackView::Pending => PackView::Failed,
            other => other,
        }
    }
}

fn invalid_count(scan: &PackScan) -> usize {
    scan.packs
        .iter()
        .filter(|pack| pack.status == PackStatus::Invalid)
        .count()
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn a_stuck_scan_never_blocks_the_caller_or_starts_another() -> Result<(), Box<dyn Error>> {
        const LIMIT: Duration = Duration::from_secs(30);
        let monitor = PackMonitor::default();
        let (release, blocked) = mpsc::channel::<()>();
        let first = monitor.view(Vec::new(), Duration::ZERO, Duration::ZERO, move |_| {
            let _ = blocked.recv_timeout(LIMIT);
            PackScan::default()
        });
        assert!(matches!(first, PackView::Pending), "{first:?}");

        let second_ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&second_ran);
        let second = monitor.view(Vec::new(), Duration::ZERO, Duration::ZERO, move |_| {
            flag.store(true, Ordering::SeqCst);
            PackScan::default()
        });
        assert!(matches!(second, PackView::Stuck), "{second:?}");

        release.send(())?;
        let deadline = Instant::now() + LIMIT;
        while !matches!(
            monitor.view(Vec::new(), LIMIT, LIMIT, |_| PackScan::default()),
            PackView::Ready(_)
        ) {
            assert!(Instant::now() < deadline, "the released scan never landed");
            thread::yield_now();
        }
        assert!(!second_ran.load(Ordering::SeqCst));
        Ok(())
    }
}
