//! Keeps scans of user files off the request path.
//!
//! Reading user files, or only looking them up, can stall for ever on a network mount. A scan
//! runs on its own detached thread, one at a time per [`ScanMonitor`], and callers only ever see
//! finished results. With none to show, a caller may wait for the running scan through
//! [`Waiting`], for a bounded time of its own choosing:
//!
//! - a result is shown for at most [`SCAN_STALE_AFTER`] after its scan finished;
//! - a scan that has not returned after that long is reported as stuck. It is never replaced, so
//!   it costs one thread, and it does not hold up shutdown;
//! - once a wait for a scan has run out, or it has run as long as a wait may last, nobody is
//!   offered to wait for it;
//! - a scan that panicked or never started is reported as failed until one succeeds.

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::watch;

pub(crate) const SCAN_STALE_AFTER: Duration = Duration::from_secs(30);
/// The longest a caller waits for a scan.
pub(crate) const FIRST_SCAN_WAIT: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub(crate) enum ScanView<T> {
    Ready(Arc<T>),
    /// No recent result yet; one is on its way. Holds the means to wait for it, unless it is
    /// already overdue.
    Pending(Option<Waiting<T>>),
    Stuck,
    Failed,
}

struct State<T> {
    last: Option<Finished<T>>,
    running: Option<Run>,
    failed: bool,
}

struct Run {
    since: Instant,
    /// Closed when the scan ends.
    done: watch::Receiver<()>,
    /// A wait for this scan ran out.
    missed: bool,
}

/// A running scan that a caller without a result may wait for.
pub(crate) struct Waiting<T> {
    state: Arc<Mutex<State<T>>>,
    done: watch::Receiver<()>,
}

impl<T> fmt::Debug for Waiting<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Waiting").finish_non_exhaustive()
    }
}

impl<T> Waiting<T> {
    /// Returns when the scan has ended. The caller bounds the wait.
    pub(crate) async fn ended(&mut self) {
        // Nothing is ever sent: this returns when the scan thread drops the sender.
        let _ = self.done.changed().await;
    }

    /// The result, if there is a recent one by now. A scan still running has missed the wait.
    pub(crate) fn result(self, stale_after: Duration) -> Option<Arc<T>> {
        let mut state = lock(&self.state);
        if let Some(run) = state.running.as_mut()
            && run.done.same_channel(&self.done)
        {
            run.missed = true;
        }
        state
            .last
            .as_ref()
            .filter(|last| last.finished_at.elapsed() < stale_after)
            .map(|last| Arc::clone(&last.scan))
    }
}

struct Finished<T> {
    roots: Vec<PathBuf>,
    scan: Arc<T>,
    finished_at: Instant,
}

pub(crate) struct ScanMonitor<T> {
    state: Arc<Mutex<State<T>>>,
}

/// A run that is marked as running and has yet to get its thread. Dropping it ends the run as
/// failed.
pub(crate) struct Claim<T> {
    running: Running<T>,
    roots: Vec<PathBuf>,
}

// Written out: deriving them would ask the same of `T`.
impl<T> Clone for ScanMonitor<T> {
    /// Another handle to the same monitor.
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<T> Default for ScanMonitor<T> {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                last: None,
                running: None,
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
    /// Dropped after `drop` has stored the result, which is what ends a wait.
    _done: watch::Sender<()>,
}

impl<T> Drop for Running<T> {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        state.running = None;
        state.failed = self.finished.is_none();
        if let Some(finished) = self.finished.take() {
            state.last = Some(finished);
        }
    }
}

impl<T: Send + Sync + 'static> ScanMonitor<T> {
    /// Whether a scan has run for `after` and has still not returned.
    pub(crate) fn is_overdue(&self, after: Duration) -> bool {
        lock(&self.state)
            .running
            .as_ref()
            .is_some_and(|run| run.since.elapsed() >= after)
    }

    /// Whether another handle, a scan thread or a waiter still holds this monitor.
    pub(crate) fn is_in_use(&self) -> bool {
        Arc::strong_count(&self.state) > 1
    }

    /// Drops a result that is too old to be shown.
    pub(crate) fn drop_stale(&self, stale_after: Duration) {
        lock(&self.state)
            .last
            .take_if(|last| last.finished_at.elapsed() >= stale_after);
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
        scan: impl FnOnce(&[PathBuf], Option<Arc<T>>) -> T + Send + 'static,
    ) -> ScanView<T> {
        let (view, claim, _) = self.claim(roots, true, interval, stale_after);
        match claim {
            Some(claim) => claim.start(thread_name, view, scan),
            None => view,
        }
    }

    /// [`Self::view`] up to the start of the thread: a due scan is marked as running, if
    /// `may_start`, and handed to the caller to [`Claim::start`]. Starts no thread itself. The
    /// flag says whether a scan is running, the claimed one included.
    pub(crate) fn claim(
        &self,
        roots: Vec<PathBuf>,
        may_start: bool,
        interval: Duration,
        stale_after: Duration,
    ) -> (ScanView<T>, Option<Claim<T>>, bool) {
        let mut state = lock(&self.state);
        let recent = state
            .last
            .as_ref()
            .filter(|last| last.finished_at.elapsed() < stale_after)
            .map(|last| Arc::clone(&last.scan));
        let mut view = match (recent, &state.running) {
            (Some(scan), _) => ScanView::Ready(scan),
            (None, Some(run)) if run.since.elapsed() >= stale_after => ScanView::Stuck,
            _ if state.failed => ScanView::Failed,
            _ => ScanView::Pending(None),
        };
        let due = may_start
            && state.running.is_none()
            && state
                .last
                .as_ref()
                .is_none_or(|last| last.roots != roots || last.finished_at.elapsed() >= interval);
        let sender = due.then(|| {
            let (sender, done) = watch::channel(());
            state.running = Some(Run {
                since: Instant::now(),
                done,
                missed: false,
            });
            sender
        });
        if let ScanView::Pending(waiting) = &mut view {
            *waiting = state
                .running
                .as_ref()
                .filter(|run| !run.missed && run.since.elapsed() < FIRST_SCAN_WAIT)
                .map(|run| Waiting {
                    state: Arc::clone(&self.state),
                    done: run.done.clone(),
                });
        }
        let running = state.running.is_some();
        drop(state);
        let claim = sender.map(|sender| Claim {
            running: Running {
                state: Arc::clone(&self.state),
                finished: None,
                _done: sender,
            },
            roots,
        });
        (view, claim, running)
    }
}

impl<T: Send + Sync + 'static> Claim<T> {
    /// Starts the thread. `view` is what came with the claim.
    pub(crate) fn start(
        self,
        thread_name: &str,
        view: ScanView<T>,
        scan: impl FnOnce(&[PathBuf], Option<Arc<T>>) -> T + Send + 'static,
    ) -> ScanView<T> {
        let Self { running, roots } = self;
        let spawned = thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                let mut running = running;
                let before = lock(&running.state)
                    .last
                    .as_ref()
                    .map(|last| Arc::clone(&last.scan));
                let scan = Arc::new(scan(&roots, before));
                running.finished = Some(Finished {
                    roots,
                    scan,
                    finished_at: Instant::now(),
                });
            });
        // A thread that did not start dropped `running`, which ended the run as failed.
        let Err(err) = spawned else {
            return view;
        };
        tracing::warn!(error = %err, thread = thread_name, "could not start a background scan");
        match view {
            ScanView::Pending(_) => ScanView::Failed,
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
        let first = monitor.view("scan", Vec::new(), Duration::ZERO, LIMIT, move |_, _| {
            let _ = blocked.recv_timeout(LIMIT);
        });
        let ScanView::Pending(Some(waiting)) = first else {
            return Err(format!("no wait offered for a first scan: {first:?}").into());
        };
        assert!(monitor.is_overdue(Duration::ZERO));
        assert!(waiting.result(LIMIT).is_none());
        let after_miss = monitor.view("scan", Vec::new(), Duration::ZERO, LIMIT, |_, _| ());
        assert!(
            matches!(after_miss, ScanView::Pending(None)),
            "{after_miss:?}"
        );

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
