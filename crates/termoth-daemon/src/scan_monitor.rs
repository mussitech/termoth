//! Keeps scans of user files off the request path.
//!
//! Reading user files, or only looking them up, can stall for ever on a network mount. A scan
//! runs on its own detached thread, one at a time per [`ScanMonitor`], and callers only ever see
//! the last finished result:
//!
//! - a result is shown for at most [`SCAN_STALE_AFTER`] after its scan finished;
//! - a scan that has not returned after that long is reported as stuck. It is never replaced, so
//!   it costs one thread, and it does not hold up shutdown;
//! - a scan that panicked or never started is reported as failed until one succeeds.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const SCAN_STALE_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(crate) enum ScanView<T> {
    Ready(Arc<T>),
    /// No recent result yet; one is on its way.
    Pending,
    Stuck,
    Failed,
}

struct State<T> {
    last: Option<Finished<T>>,
    running_since: Option<Instant>,
    failed: bool,
}

struct Finished<T> {
    roots: Vec<PathBuf>,
    scan: Arc<T>,
    finished_at: Instant,
}

pub(crate) struct ScanMonitor<T> {
    state: Arc<Mutex<State<T>>>,
}

// Written out: deriving it would ask for `T: Default`.
impl<T> Default for ScanMonitor<T> {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                last: None,
                running_since: None,
                failed: false,
            })),
        }
    }
}

fn lock<T>(state: &Mutex<State<T>>) -> MutexGuard<'_, State<T>> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held by the scan thread. Dropping it ends the run, also when the scan panicked.
struct Running<T> {
    state: Arc<Mutex<State<T>>>,
    finished: Option<Finished<T>>,
}

impl<T> Drop for Running<T> {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        state.running_since = None;
        state.failed = self.finished.is_none();
        if let Some(finished) = self.finished.take() {
            state.last = Some(finished);
        }
    }
}

impl<T: Send + Sync + 'static> ScanMonitor<T> {
    /// Whether a scan was started and has not returned.
    pub(crate) fn is_running(&self) -> bool {
        lock(&self.state).running_since.is_some()
    }

    /// Returns the last finished scan without waiting, starting `scan` in the background when
    /// none is running and the last one is older than `interval` or used other roots. `scan`
    /// also gets the previous result.
    pub(crate) fn view(
        &self,
        thread_name: &str,
        roots: Vec<PathBuf>,
        interval: Duration,
        stale_after: Duration,
        scan: impl FnOnce(&[PathBuf], Option<&T>) -> T + Send + 'static,
    ) -> ScanView<T> {
        let mut state = lock(&self.state);
        let view = match (&state.last, state.running_since) {
            (Some(last), _) if last.finished_at.elapsed() < stale_after => {
                ScanView::Ready(Arc::clone(&last.scan))
            }
            (_, Some(since)) if since.elapsed() >= stale_after => ScanView::Stuck,
            _ if state.failed => ScanView::Failed,
            _ => ScanView::Pending,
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
            .name(thread_name.to_owned())
            .spawn(move || {
                let mut running = Running {
                    state: shared,
                    finished: None,
                };
                let before = lock(&running.state)
                    .last
                    .as_ref()
                    .map(|last| Arc::clone(&last.scan));
                let scan = Arc::new(scan(&roots, before.as_deref()));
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
        tracing::warn!(error = %err, thread = thread_name, "could not start a background scan");
        match view {
            ScanView::Pending => ScanView::Failed,
            other => other,
        }
    }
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
        let monitor = ScanMonitor::<()>::default();
        let (release, blocked) = mpsc::channel::<()>();
        let first = monitor.view(
            "scan",
            Vec::new(),
            Duration::ZERO,
            Duration::ZERO,
            move |_, _| {
                let _ = blocked.recv_timeout(LIMIT);
            },
        );
        assert!(matches!(first, ScanView::Pending), "{first:?}");
        assert!(monitor.is_running());

        let second_ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&second_ran);
        let second = monitor.view(
            "scan",
            Vec::new(),
            Duration::ZERO,
            Duration::ZERO,
            move |_, _| flag.store(true, Ordering::SeqCst),
        );
        assert!(matches!(second, ScanView::Stuck), "{second:?}");

        release.send(())?;
        let deadline = Instant::now() + LIMIT;
        while !matches!(
            monitor.view("scan", Vec::new(), LIMIT, LIMIT, |_, _| ()),
            ScanView::Ready(_)
        ) {
            assert!(Instant::now() < deadline, "the released scan never landed");
            thread::yield_now();
        }
        assert!(!second_ran.load(Ordering::SeqCst));
        Ok(())
    }
}
