use crate::types::BackpressureStats;
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Result of reading a chunk from a PTY session's bounded output queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyRead {
    /// A chunk of raw PTY output bytes.
    Data(Vec<u8>),
    /// No chunk is currently queued (non-blocking or timeout elapsed), and EOF has not arrived.
    WouldBlock,
    /// The PTY reader reached EOF and all previously buffered chunks have been consumed.
    Eof,
}

struct QueueInner {
    chunks: VecDeque<Vec<u8>>,
    buffered_bytes: usize,
    high_water_bytes: usize,
    low_water_bytes: usize,
    paused: bool,
    pause_events: u64,
    draining: bool,
    eof: bool,
    read_error: Option<String>,
    discarded_during_drain_bytes: u64,
}

/// Bounded byte-budget FIFO queue connecting a PTY reader thread to its consumer.
///
/// While running normally (`draining == false`):
/// - The producer pauses once `buffered_bytes >= high_water_bytes`.
/// - The producer stays paused until the consumer drains `buffered_bytes <= low_water_bytes`.
/// - Zero bytes are ever dropped and userspace memory stays bounded by `high_water_bytes`
///   plus at most one in-flight read buffer.
///
/// Once [`Self::enter_drain_mode`] is invoked during Drain-on-Close teardown:
/// - Any paused producer immediately unblocks so OS PTY/ConPTY pipes continue draining and
///   `ClosePseudoConsole` cannot deadlock.
/// - Chunks continue buffering up to `high_water_bytes`; bytes arriving beyond the budget
///   during teardown are discarded and counted in
///   [`BackpressureStats::discarded_during_drain_bytes`].
pub struct BoundedOutputQueue {
    inner: Mutex<QueueInner>,
    not_full: Condvar,
    not_empty: Condvar,
    state_changed: Condvar,
}

impl fmt::Debug for BoundedOutputQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = lock_unpoisoned(&self.inner);
        f.debug_struct("BoundedOutputQueue")
            .field("buffered_bytes", &inner.buffered_bytes)
            .field("high_water_bytes", &inner.high_water_bytes)
            .field("low_water_bytes", &inner.low_water_bytes)
            .field("paused", &inner.paused)
            .field("pause_events", &inner.pause_events)
            .field("draining", &inner.draining)
            .field("eof", &inner.eof)
            .field(
                "discarded_during_drain_bytes",
                &inner.discarded_during_drain_bytes,
            )
            .finish()
    }
}

impl BoundedOutputQueue {
    /// Creates a new bounded queue with the given high/low byte watermarks.
    ///
    /// Callers should validate `high_water_bytes > 0` and `low_water_bytes <= high_water_bytes`
    /// beforehand; this constructor clamps defensively to avoid invalid internal state.
    #[must_use]
    pub fn new(high_water_bytes: usize, low_water_bytes: usize) -> Self {
        let high = high_water_bytes.max(1);
        let low = low_water_bytes.min(high);
        Self {
            inner: Mutex::new(QueueInner {
                chunks: VecDeque::new(),
                buffered_bytes: 0,
                high_water_bytes: high,
                low_water_bytes: low,
                paused: false,
                pause_events: 0,
                draining: false,
                eof: false,
                read_error: None,
                discarded_during_drain_bytes: 0,
            }),
            not_full: Condvar::new(),
            not_empty: Condvar::new(),
            state_changed: Condvar::new(),
        }
    }

    /// Blocks the producer thread before issuing the next OS `read()` if the queue is currently
    /// backpressure-paused and not in drain mode.
    pub fn wait_while_paused(&self) {
        let mut inner = lock_unpoisoned(&self.inner);
        if !inner.draining && inner.buffered_bytes >= inner.high_water_bytes && !inner.paused {
            inner.paused = true;
            inner.pause_events = inner.pause_events.saturating_add(1);
            self.state_changed.notify_all();
        }
        while !inner.draining && inner.paused {
            inner = wait_unpoisoned(&self.not_full, inner);
        }
    }

    /// Pushes a non-empty output chunk into the queue.
    ///
    /// In normal running mode, waits if already paused, appends the chunk, and transitions to
    /// paused state if `buffered_bytes >= high_water_bytes`.
    /// In drain mode, never blocks: buffers up to `high_water_bytes` and discards overflow so
    /// the OS output pipe keeps draining freely.
    pub fn push(&self, mut chunk: Vec<u8>) {
        if chunk.is_empty() {
            return;
        }
        let mut inner = lock_unpoisoned(&self.inner);

        if !inner.draining {
            if inner.buffered_bytes >= inner.high_water_bytes && !inner.paused {
                inner.paused = true;
                inner.pause_events = inner.pause_events.saturating_add(1);
                self.state_changed.notify_all();
            }
            while !inner.draining && inner.paused {
                inner = wait_unpoisoned(&self.not_full, inner);
            }
        }

        let chunk_len = chunk.len();
        if inner.draining && inner.buffered_bytes >= inner.high_water_bytes {
            inner.discarded_during_drain_bytes = inner
                .discarded_during_drain_bytes
                .saturating_add(chunk_len as u64);
            return;
        }

        // Coalesce small consecutive chunks so 1-byte drips cannot amplify per-Vec heap
        // overhead beyond a tiny fraction of `high_water_bytes`.
        let coalesce_cap = (inner.high_water_bytes / 8)
            .clamp(64, 1024)
            .min(inner.high_water_bytes);
        let coalesced = if let Some(back) = inner.chunks.back_mut()
            && back.len().saturating_add(chunk_len) <= coalesce_cap
        {
            back.extend_from_slice(&chunk);
            true
        } else {
            false
        };
        if !coalesced {
            if chunk.capacity() > chunk_len.saturating_mul(2) && chunk.capacity() > 64 {
                chunk.shrink_to_fit();
            }
            inner.chunks.push_back(chunk);
        }

        inner.buffered_bytes = inner.buffered_bytes.saturating_add(chunk_len);
        if !inner.draining && inner.buffered_bytes >= inner.high_water_bytes && !inner.paused {
            inner.paused = true;
            inner.pause_events = inner.pause_events.saturating_add(1);
            self.state_changed.notify_all();
        }
        self.not_empty.notify_one();
    }

    /// Attempts to pop the next queued chunk without blocking.
    #[must_use]
    pub fn try_pop(&self) -> PtyRead {
        let mut inner = lock_unpoisoned(&self.inner);
        self.pop_locked(&mut inner)
    }

    /// Waits up to `timeout` for the next queued chunk or EOF.
    ///
    /// Durations that overflow [`Instant`] (such as [`Duration::MAX`]) are treated as an
    /// unbounded wait.
    #[must_use]
    pub fn pop_timeout(&self, timeout: Duration) -> PtyRead {
        let deadline = Instant::now().checked_add(timeout);
        let mut inner = lock_unpoisoned(&self.inner);

        loop {
            match self.pop_locked(&mut inner) {
                PtyRead::WouldBlock => {}
                ready => return ready,
            }

            match deadline {
                Some(dl) => {
                    let remaining = dl.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return PtyRead::WouldBlock;
                    }

                    let (guard, timed_out) =
                        wait_timeout_unpoisoned(&self.not_empty, inner, remaining);
                    inner = guard;
                    if timed_out {
                        return self.pop_locked(&mut inner);
                    }
                }
                None => {
                    inner = wait_unpoisoned(&self.not_empty, inner);
                }
            }
        }
    }

    /// Blocks until a chunk arrives or EOF is reached.
    #[must_use]
    pub fn pop_blocking(&self) -> Option<Vec<u8>> {
        let mut inner = lock_unpoisoned(&self.inner);
        loop {
            match self.pop_locked(&mut inner) {
                PtyRead::Data(bytes) => return Some(bytes),
                PtyRead::Eof => return None,
                PtyRead::WouldBlock => {
                    inner = wait_unpoisoned(&self.not_empty, inner);
                }
            }
        }
    }

    /// Transitions the queue into drain mode and wakes any backpressure-paused producer.
    pub fn enter_drain_mode(&self) {
        let mut inner = lock_unpoisoned(&self.inner);
        if !inner.draining {
            inner.draining = true;
            inner.paused = false;
            self.not_full.notify_all();
            self.state_changed.notify_all();
        }
    }

    /// Marks the stream as EOF (optionally recording a terminal read error description) and
    /// wakes all consumer and state waiters.
    pub fn mark_eof(&self, read_error: Option<String>) {
        let mut inner = lock_unpoisoned(&self.inner);
        inner.eof = true;
        if inner.read_error.is_none() {
            inner.read_error = read_error;
        }
        self.not_empty.notify_all();
        self.state_changed.notify_all();
    }

    /// Returns `true` if the producer reached EOF.
    #[must_use]
    pub fn is_eof(&self) -> bool {
        lock_unpoisoned(&self.inner).eof
    }

    /// Returns any terminal read error recorded by the reader thread, if present.
    #[must_use]
    pub fn read_error(&self) -> Option<String> {
        lock_unpoisoned(&self.inner).read_error.clone()
    }

    /// Returns a consistent snapshot of current backpressure watermarks and counters.
    #[must_use]
    pub fn stats(&self) -> BackpressureStats {
        let inner = lock_unpoisoned(&self.inner);
        BackpressureStats {
            buffered_bytes: inner.buffered_bytes,
            high_water_bytes: inner.high_water_bytes,
            low_water_bytes: inner.low_water_bytes,
            paused: inner.paused,
            pause_events: inner.pause_events,
            discarded_during_drain_bytes: inner.discarded_during_drain_bytes,
        }
    }

    /// Waits on a condition variable until the producer enters the backpressure-paused state
    /// (or until `timeout` expires / EOF or drain mode occurs).
    ///
    /// Durations that overflow [`Instant`] (such as [`Duration::MAX`]) are treated as an
    /// unbounded wait.
    ///
    /// Returns `true` if the queue is paused.
    #[must_use]
    pub fn wait_until_paused(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut inner = lock_unpoisoned(&self.inner);

        loop {
            if inner.paused {
                return true;
            }
            if inner.eof || inner.draining {
                return false;
            }
            match deadline {
                Some(dl) => {
                    let remaining = dl.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return inner.paused;
                    }
                    let (guard, timed_out) =
                        wait_timeout_unpoisoned(&self.state_changed, inner, remaining);
                    inner = guard;
                    if timed_out {
                        return inner.paused;
                    }
                }
                None => {
                    inner = wait_unpoisoned(&self.state_changed, inner);
                }
            }
        }
    }

    /// Waits on the state condition variable up to `timeout` for EOF notification (used by
    /// close/wait routines to wake immediately when the PTY stream closes).
    pub(crate) fn wait_for_eof_notification(&self, timeout: Duration) -> bool {
        let inner = lock_unpoisoned(&self.inner);
        if inner.eof {
            return true;
        }
        let (guard, _) = wait_timeout_unpoisoned(&self.state_changed, inner, timeout);
        guard.eof
    }

    /// Waits on the state condition variable until EOF is marked or `timeout` elapses,
    /// handling spurious wakeups and `Duration::MAX` cleanly.
    pub(crate) fn wait_for_eof_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut inner = lock_unpoisoned(&self.inner);
        loop {
            if inner.eof {
                return true;
            }
            match deadline {
                Some(dl) => {
                    let remaining = dl.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return inner.eof;
                    }
                    let (guard, timed_out) =
                        wait_timeout_unpoisoned(&self.state_changed, inner, remaining);
                    inner = guard;
                    if timed_out {
                        return inner.eof;
                    }
                }
                None => {
                    inner = wait_unpoisoned(&self.state_changed, inner);
                }
            }
        }
    }

    fn pop_locked(&self, inner: &mut QueueInner) -> PtyRead {
        if let Some(chunk) = inner.chunks.pop_front() {
            inner.buffered_bytes = inner.buffered_bytes.saturating_sub(chunk.len());
            if inner.paused && inner.buffered_bytes <= inner.low_water_bytes {
                inner.paused = false;
                self.not_full.notify_all();
                self.state_changed.notify_all();
            }
            PtyRead::Data(chunk)
        } else if inner.eof {
            PtyRead::Eof
        } else {
            PtyRead::WouldBlock
        }
    }
}

pub(crate) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) fn wait_unpoisoned<'a, T>(cv: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    match cv.wait(guard) {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) fn wait_timeout_unpoisoned<'a, T>(
    cv: &Condvar,
    guard: MutexGuard<'a, T>,
    timeout: Duration,
) -> (MutexGuard<'a, T>, bool) {
    match cv.wait_timeout(guard, timeout) {
        Ok((guard, result)) => (guard, result.timed_out()),
        Err(poisoned) => {
            let (guard, result) = poisoned.into_inner();
            (guard, result.timed_out())
        }
    }
}
