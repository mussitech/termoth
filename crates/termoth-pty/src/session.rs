use crate::error::PtyError;
use crate::queue::{BoundedOutputQueue, PtyRead, lock_unpoisoned, wait_unpoisoned};
use crate::shell::default_shell;
use crate::shell_integration::prepare_shell_launch;
#[cfg(unix)]
use crate::sys;
#[cfg(target_os = "linux")]
use crate::sys::linux_writer::{LinuxPtyWriter, WriterGate};
#[cfg(unix)]
use crate::sys::unix_reader::{UnixPtyReader, UnixReaderWakeup};
#[cfg(windows)]
use crate::sys::win::{ProcessExit, WindowsJobObject};
#[cfg(not(unix))]
use crate::types::is_scrubbed_nested_agent_env_key;
#[cfg(unix)]
use crate::types::is_scrubbed_nested_agent_env_key_bytes;
use crate::types::{
    BackpressureStats, ExitStatus, INHERITED_AGENT_SESSION_ENV_VARS, PtyConfig, PtySize, PtyState,
};
use portable_pty::{Child, CommandBuilder, MasterPty, native_pty_system};
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FORCE_KILL_REAP_TIMEOUT: Duration = Duration::from_secs(2);
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(windows)]
const CONPTY_STARTUP_SCAN_LIMIT: usize = 1024;
#[cfg(windows)]
const CONPTY_STARTUP_DSR_QUERY: &[u8] = b"\x1b[6n";
#[cfg(windows)]
const CONPTY_STARTUP_DSR_REPLY: &[u8] = b"\x1b[1;1R";

struct StateInner {
    current: PtyState,
    exit_status: Option<ExitStatus>,
    reaped: bool,
}

struct ChildSlot {
    handle: Option<Box<dyn Child + Send + Sync>>,
    /// Once `true`, the child has been reaped (`try_wait() == Ok(Some(_))`), wait failed
    /// (`try_wait() == Err(_)`), or teardown took ownership. Once disarmed, we must never signal
    /// `self.pid` or its process group again to prevent Unix PID-reuse kill races.
    signaling_disarmed: bool,
}

enum PtyReaderStream {
    #[cfg(unix)]
    Unix(UnixPtyReader),
    Generic(Box<dyn Read + Send>),
}

/// Shared state across [`PtySession`], [`PtyWriter`], and the background reader thread.
///
/// Strict lock hierarchy (never invert):
/// `child` -> `master` -> `job` -> `state`.
///
/// `writer` is NEVER locked blocking during teardown or from the reader thread; teardown only
/// inspects it via `try_lock()` so a caller stalled in `write_all()` can never block signaling
/// or force-killing the child.
struct SessionShared {
    state: Mutex<StateInner>,
    reaped_cv: Condvar,
    close_started: AtomicBool,
    soft_close_sent: AtomicBool,
    /// The live shell's session was asked to end, so what is left of it is ended too.
    #[cfg(unix)]
    session_asked: AtomicBool,
    /// The output ended by itself: nobody asked for the shell's jobs to end.
    #[cfg(unix)]
    spare_session: AtomicBool,
    writer_closed: AtomicBool,
    reader_stop: AtomicBool,
    grace_period_ms: u64,
    pid: Option<u32>,
    queue: Arc<BoundedOutputQueue>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    /// Weak, so that the writer alone keeps its descriptors open.
    #[cfg(target_os = "linux")]
    writer_gate: Weak<WriterGate>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    child: Mutex<ChildSlot>,
    #[cfg(unix)]
    reader_wakeup: Option<UnixReaderWakeup>,
    #[cfg(windows)]
    job: Mutex<Option<WindowsJobObject>>,
    reader_handle: Mutex<Option<JoinHandle<()>>>,
}

fn default_forced_exit_status() -> ExitStatus {
    if cfg!(unix) {
        ExitStatus::signaled("SIGKILL")
    } else {
        ExitStatus::exited(1)
    }
}

/// Ensures `state.reaped = true` and `reaped_cv.notify_all()` always fire even if teardown
/// unwinds on a panic, so concurrent callers waiting in `close_with_grace` can never hang.
struct CloseReapGuard<'a> {
    shared: &'a SessionShared,
    completed: bool,
}

impl Drop for CloseReapGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.shared.writer_closed.store(true, Ordering::Release);
            self.shared.queue.enter_drain_mode();
            self.shared.signal_reader_stop();
            self.shared.queue.mark_eof(None);
            let mut state = lock_unpoisoned(&self.shared.state);
            if state.exit_status.is_none() {
                state.exit_status = Some(default_forced_exit_status());
            }
            state.current = PtyState::Reaped;
            state.reaped = true;
            self.shared.reaped_cv.notify_all();
        }
    }
}

struct ReaderExitGuard {
    shared: Arc<SessionShared>,
    read_error: Option<String>,
}

impl Drop for ReaderExitGuard {
    fn drop(&mut self) {
        self.shared.queue.mark_eof(self.read_error.take());
    }
}

impl SessionShared {
    fn is_closing_or_writer_closed(&self) -> bool {
        self.close_started.load(Ordering::Acquire) || self.writer_closed.load(Ordering::Acquire)
    }

    fn current_state(&self) -> PtyState {
        lock_unpoisoned(&self.state).current.clone()
    }

    fn set_state(&self, next: PtyState) {
        let mut state = lock_unpoisoned(&self.state);
        if !state.reaped {
            state.current = next;
        }
    }

    fn is_signaling_disarmed(&self) -> bool {
        lock_unpoisoned(&self.child).signaling_disarmed
    }

    /// Records the first observed exit status without overwriting an earlier one and without
    /// ever transitioning backwards after `Reaped`.
    fn record_exit_status(&self, status: ExitStatus) -> ExitStatus {
        let mut state = lock_unpoisoned(&self.state);
        let recorded = state
            .exit_status
            .get_or_insert_with(|| status.clone())
            .clone();
        if !state.reaped && !state.current.is_closing_or_closed() {
            state.current = PtyState::Exited(recorded.clone());
        }
        recorded
    }

    fn signal_reader_stop(&self) {
        self.reader_stop.store(true, Ordering::Release);
        // The child is dead or being given up on: stop waiting for it to take input.
        #[cfg(target_os = "linux")]
        if let Some(gate) = self.writer_gate.upgrade() {
            gate.stop();
        }
        #[cfg(unix)]
        if let Some(wakeup) = &self.reader_wakeup {
            wakeup.wake();
        }
    }

    fn take_writer_nonblocking(&self) -> Option<Box<dyn Write + Send>> {
        match self.writer.try_lock() {
            Ok(mut guard) => guard.take(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().take(),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn drop_writer_nonblocking(&self) {
        self.writer_closed.store(true, Ordering::Release);
        let Some(writer) = self.take_writer_nonblocking() else {
            return;
        };

        #[cfg(unix)]
        {
            // Dropping the Unix writer (`portable_pty`'s, or `LinuxPtyWriter`) writes `\n` + VEOF
            // to the master PTY fd (`LinuxPtyWriter` only when no write was cut). With the input
            // buffer full, that blocks on macOS and is refused on Linux, where the thread first
            // waits for room so the child can still get it during the grace period.
            // Off-thread so teardown never stalls before `SIGKILL`.
            #[cfg(target_os = "linux")]
            let gate = self.writer_gate.upgrade();
            let _ = thread::Builder::new()
                .name("termoth-pty-writer-drop".to_owned())
                .spawn(move || {
                    #[cfg(target_os = "linux")]
                    if let Some(gate) = gate {
                        let _ = gate.wait_for_room();
                    }
                    drop(writer);
                });
        }

        #[cfg(not(unix))]
        {
            drop(writer);
        }
    }

    /// Drops a writer on this thread, first giving its closing `\n` + VEOF the chance to be
    /// delivered that a blocking drop has. Only Linux needs the wait to be explicit.
    fn drop_writer_when_room(&self, writer: Option<Box<dyn Write + Send>>) {
        let Some(writer) = writer else {
            return;
        };
        #[cfg(target_os = "linux")]
        if let Some(gate) = self.writer_gate.upgrade() {
            let _ = gate.wait_for_room();
        }
        drop(writer);
    }

    #[cfg(windows)]
    fn send_windows_etx_and_drop_writer_nonblocking(&self) {
        self.writer_closed.store(true, Ordering::Release);
        let Some(mut writer) = self.take_writer_nonblocking() else {
            return;
        };

        // Send Ctrl+C (ETX) off-thread so a full/stalled ConPTY input pipe can never block
        // `close_with_grace` before Job Object escalation. If thread creation fails, the
        // closure drops `writer` immediately to close the input pipe.
        let _ = thread::Builder::new()
            .name("termoth-pty-etx".to_owned())
            .spawn(move || {
                let _ = writer.write_all(&[0x03]);
                let _ = writer.flush();
                drop(writer);
            });
    }

    fn try_wait_child(&self) -> Result<Option<ExitStatus>, PtyError> {
        {
            let state = lock_unpoisoned(&self.state);
            if let Some(status) = &state.exit_status {
                return Ok(Some(status.clone()));
            }
            if state.reaped {
                return Ok(Some(ExitStatus::exited(0)));
            }
        }

        let mut child_slot = lock_unpoisoned(&self.child);
        if child_slot.signaling_disarmed {
            let state = lock_unpoisoned(&self.state);
            if let Some(status) = &state.exit_status {
                return Ok(Some(status.clone()));
            }
            if state.reaped {
                return Ok(Some(ExitStatus::exited(0)));
            }
            if child_slot.handle.is_some() {
                return Err(PtyError::WaitFailed(io::Error::other(
                    "child process wait previously failed",
                )));
            }
            return Ok(None);
        }

        let Some(child) = child_slot.handle.as_mut() else {
            child_slot.signaling_disarmed = true;
            return Ok(None);
        };

        match poll_child(child.as_mut()) {
            Ok(Some(raw_status)) => {
                // Disarm signaling BEFORE releasing `self.child` so no concurrent caller can
                // ever signal a reaped (and potentially recycled) Unix PID.
                child_slot.signaling_disarmed = true;
                let recorded = self.record_exit_status(ExitStatus::from(raw_status));
                Ok(Some(recorded))
            }
            Ok(None) => Ok(None),
            Err(err) => {
                // Disarm signaling on wait error as well: an `ECHILD` or OS wait failure means
                // the child may already be gone and its PID eligible for reuse.
                child_slot.signaling_disarmed = true;
                Err(PtyError::WaitFailed(err))
            }
        }
    }

    fn wait_timeout(&self, timeout: Duration) -> Result<Option<ExitStatus>, PtyError> {
        if let Some(status) = self.try_wait_child()? {
            return Ok(Some(status));
        }

        let deadline = Instant::now().checked_add(timeout);
        let mut poll_step = Duration::from_millis(2);

        loop {
            let wait_slice = match deadline {
                Some(dl) => {
                    let remaining = dl.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return self.try_wait_child();
                    }
                    remaining.min(poll_step)
                }
                None => {
                    // Overflowed `Instant` (e.g. `Duration::MAX`): treat as an unbounded wait.
                    poll_step
                }
            };

            let _ = self.queue.wait_for_eof_notification(wait_slice);

            if let Some(status) = self.try_wait_child()? {
                return Ok(Some(status));
            }

            poll_step = (poll_step * 2).min(Duration::from_millis(15));
        }
    }

    /// Initiates a non-blocking soft close: unblocks backpressure into drain mode, sends a
    /// soft termination signal (only if the child is still unreaped), and closes the input
    /// writer handle without blocking behind a stalled writer.
    fn request_soft_close(&self) {
        if self.close_started.load(Ordering::Acquire) {
            return;
        }
        if self.soft_close_sent.swap(true, Ordering::AcqRel) {
            return;
        }

        self.queue.enter_drain_mode();
        self.writer_closed.store(true, Ordering::Release);

        let already_exited = {
            let mut state = lock_unpoisoned(&self.state);
            if state.exit_status.is_some() || state.reaped {
                true
            } else {
                if matches!(state.current, PtyState::Spawning | PtyState::Running) {
                    state.current = PtyState::SoftClosing;
                }
                false
            }
        };

        if already_exited {
            self.drop_writer_nonblocking();
            return;
        }

        self.send_soft_termination_and_drop_writer();
    }

    fn send_soft_termination_and_drop_writer(&self) {
        self.writer_closed.store(true, Ordering::Release);

        #[cfg(unix)]
        {
            // Serialize signaling under `self.child` and verify the child is still unreaped
            // before sending SIGTERM, never blocking on `self.writer` first.
            {
                let mut child_slot = lock_unpoisoned(&self.child);
                if !child_slot.signaling_disarmed {
                    let should_signal = match child_slot.handle.as_mut() {
                        Some(child) => match poll_child(child.as_mut()) {
                            Ok(Some(raw)) => {
                                child_slot.signaling_disarmed = true;
                                let _ = self.record_exit_status(ExitStatus::from(raw));
                                false
                            }
                            Ok(None) => true,
                            Err(_) => {
                                child_slot.signaling_disarmed = true;
                                false
                            }
                        },
                        None => {
                            child_slot.signaling_disarmed = true;
                            false
                        }
                    };

                    if should_signal {
                        let whole_session = !self.spare_session.load(Ordering::Acquire);
                        self.session_asked.store(whole_session, Ordering::Release);
                        let fg_pgid = {
                            let master_guard = lock_unpoisoned(&self.master);
                            master_guard
                                .as_ref()
                                .and_then(|master| master.process_group_leader())
                        };
                        sys::send_sigterm(fg_pgid, self.pid, whole_session);
                    }
                }
            }

            self.drop_writer_nonblocking();
        }

        #[cfg(windows)]
        {
            let still_running = {
                let mut child_slot = lock_unpoisoned(&self.child);
                if child_slot.signaling_disarmed {
                    false
                } else {
                    match child_slot.handle.as_mut() {
                        Some(child) => match poll_child(child.as_mut()) {
                            Ok(Some(raw)) => {
                                child_slot.signaling_disarmed = true;
                                let _ = self.record_exit_status(ExitStatus::from(raw));
                                false
                            }
                            Ok(None) => true,
                            Err(_) => {
                                child_slot.signaling_disarmed = true;
                                false
                            }
                        },
                        None => {
                            child_slot.signaling_disarmed = true;
                            false
                        }
                    }
                }
            };

            if still_running {
                self.send_windows_etx_and_drop_writer_nonblocking();
            } else {
                self.drop_writer_nonblocking();
            }
        }

        #[cfg(not(any(unix, windows)))]
        {
            self.drop_writer_nonblocking();
        }
    }

    fn force_kill_child(&self) {
        self.writer_closed.store(true, Ordering::Release);

        {
            let mut child_slot = lock_unpoisoned(&self.child);
            if !child_slot.signaling_disarmed {
                let should_kill = match child_slot.handle.as_mut() {
                    Some(child) => match poll_child(child.as_mut()) {
                        Ok(Some(raw)) => {
                            child_slot.signaling_disarmed = true;
                            let _ = self.record_exit_status(ExitStatus::from(raw));
                            false
                        }
                        Ok(None) => true,
                        Err(_) => {
                            child_slot.signaling_disarmed = true;
                            false
                        }
                    },
                    None => {
                        child_slot.signaling_disarmed = true;
                        false
                    }
                };

                if should_kill {
                    #[cfg(unix)]
                    {
                        let fg_pgid = {
                            let master_guard = lock_unpoisoned(&self.master);
                            master_guard
                                .as_ref()
                                .and_then(|master| master.process_group_leader())
                        };
                        let whole_session = !self.spare_session.load(Ordering::Acquire);
                        sys::send_sigkill(fg_pgid, self.pid, whole_session);
                    }

                    #[cfg(windows)]
                    {
                        let job_guard = lock_unpoisoned(&self.job);
                        if let Some(job) = job_guard.as_ref() {
                            job.terminate(1);
                        }
                    }

                    if let Some(child) = child_slot.handle.as_mut() {
                        let _ = child.kill();
                    }
                }
            }
        }

        self.drop_writer_nonblocking();
    }

    /// Waits until `deadline` for what was asked to end with the shell, then ends it by force. The
    /// shell being gone does not mean its jobs are.
    #[cfg(unix)]
    fn end_session(&self, deadline: Option<Instant>) {
        if !self.session_asked.load(Ordering::Acquire) {
            return;
        }
        let Some(leader) = self.pid else {
            return;
        };
        let mut step = Duration::from_millis(2);
        loop {
            let groups = sys::session_groups(leader, self.is_signaling_disarmed());
            if groups.is_empty() {
                return;
            }
            if deadline.is_none_or(|deadline| Instant::now() >= deadline) {
                sys::signal_groups(&groups, libc::SIGKILL);
                return;
            }
            thread::sleep(step);
            step = (step * 2).min(Duration::from_millis(50));
        }
    }

    /// Executes the single-close Drain-on-Close FSM:
    /// `Running -> SoftClosing -> Draining -> [Killed] -> Exited -> Reaped`.
    ///
    /// Safe to invoke repeatedly or concurrently from multiple threads; only the first caller
    /// closes OS handles, while subsequent callers wait until reaping finishes and receive the
    /// same [`ExitStatus`].
    fn close_with_grace(&self, grace: Duration) -> Result<ExitStatus, PtyError> {
        if self.close_started.swap(true, Ordering::AcqRel) {
            let mut state = lock_unpoisoned(&self.state);
            while !state.reaped {
                state = wait_unpoisoned(&self.reaped_cv, state);
            }
            return Ok(state
                .exit_status
                .clone()
                .unwrap_or_else(|| ExitStatus::exited(0)));
        }

        #[cfg(unix)]
        let deadline = Instant::now().checked_add(grace);
        let mut reap_guard = CloseReapGuard {
            shared: self,
            completed: false,
        };

        // Always lift backpressure pause immediately so the dedicated reader thread keeps
        // draining the OS output pipe concurrently with child shutdown and ConPTY closure.
        self.queue.enter_drain_mode();
        self.writer_closed.store(true, Ordering::Release);

        let (mut final_status, wait_failed) = match self.try_wait_child() {
            Ok(status) => (status, false),
            Err(_) => (None, true),
        };

        if final_status.is_none() && !wait_failed {
            self.set_state(PtyState::SoftClosing);
            if !self.soft_close_sent.swap(true, Ordering::AcqRel) {
                self.send_soft_termination_and_drop_writer();
            } else {
                self.drop_writer_nonblocking();
            }

            final_status = lock_unpoisoned(&self.state).exit_status.clone();

            if final_status.is_none() {
                self.set_state(PtyState::Draining);
                final_status = match self.wait_timeout(grace) {
                    Ok(status) => status,
                    Err(_) => lock_unpoisoned(&self.state).exit_status.clone(),
                };
            }

            if final_status.is_none() && !self.is_signaling_disarmed() {
                self.set_state(PtyState::Killed);
                self.force_kill_child();
                final_status = lock_unpoisoned(&self.state).exit_status.clone();
                if final_status.is_none() {
                    final_status = self
                        .wait_timeout(FORCE_KILL_REAP_TIMEOUT)
                        .ok()
                        .flatten()
                        .or_else(|| lock_unpoisoned(&self.state).exit_status.clone());
                }
            }
        } else {
            self.set_state(PtyState::Draining);
            self.drop_writer_nonblocking();
        }

        #[cfg(unix)]
        self.end_session(deadline);

        let fallback_status = final_status.unwrap_or_else(default_forced_exit_status);
        let status = {
            let mut state = lock_unpoisoned(&self.state);
            let recorded = state
                .exit_status
                .get_or_insert_with(|| fallback_status.clone())
                .clone();
            if !state.reaped {
                state.current = PtyState::Exited(recorded.clone());
            }
            recorded
        };

        // CRITICAL ConPTY & POSIX teardown order:
        // - On Windows, drop the Job Object (`KILL_ON_JOB_CLOSE`) BEFORE dropping `master` so
        //   all descendants terminate before `ClosePseudoConsole` runs, while the reader thread
        //   is still running and draining the output pipe.
        // - On Unix, drop `master` and `child`, then wake & stop the interruptible reader so
        //   orphaned grandchildren holding the slave PTY cannot hang `reader_handle.join()`.
        #[cfg(windows)]
        {
            let job = lock_unpoisoned(&self.job).take();
            drop(job);
        }

        let master = lock_unpoisoned(&self.master).take();
        drop(master);

        let child = {
            let mut child_slot = lock_unpoisoned(&self.child);
            child_slot.signaling_disarmed = true;
            child_slot.handle.take()
        };
        drop(child);

        self.drop_writer_nonblocking();
        // The Windows reader ends at the EOF of the closing console, which the exit thread may
        // still be closing: stopped now, it could leave that thread blocked on queued output.
        #[cfg(not(windows))]
        self.signal_reader_stop();

        let has_reader = lock_unpoisoned(&self.reader_handle).is_some();
        if has_reader {
            if self.queue.wait_for_eof_timeout(READER_JOIN_TIMEOUT) {
                let reader_handle = lock_unpoisoned(&self.reader_handle).take();
                if let Some(handle) = reader_handle {
                    let _ = handle.join();
                }
            } else {
                // Bounded teardown guard: if an escaped descendant still holds a pipe handle
                // open past the timeout, detach the handle rather than deadlocking `close()`.
                // The Windows reader is not stopped: it drains on, discarding what is over the
                // queue's limit, so the thread closing the console is never left blocked.
                let _ = lock_unpoisoned(&self.reader_handle).take();
                self.queue.mark_eof(None);
            }
        } else {
            self.queue.mark_eof(None);
        }

        {
            let mut state = lock_unpoisoned(&self.state);
            state.current = PtyState::Reaped;
            state.reaped = true;
            self.reaped_cv.notify_all();
        }
        reap_guard.completed = true;

        Ok(status)
    }
}

/// Dedicated, non-blocking input/control handle decoupled from PTY output backpressure.
///
/// Writing control sequences (such as `Ctrl+C`) or resizing the PTY through [`PtyWriter`]
/// never waits on the bounded output queue, even while output reading is paused at
/// `high_water_bytes`.
#[derive(Clone)]
pub struct PtyWriter {
    shared: Arc<SessionShared>,
}

impl fmt::Debug for PtyWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PtyWriter")
            .field("pid", &self.shared.pid)
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl PtyWriter {
    /// Writes all bytes to the PTY input stream and flushes immediately.
    pub fn write_all(&self, data: &[u8]) -> Result<(), PtyError> {
        if self.shared.is_closing_or_writer_closed() {
            return Err(PtyError::Closed);
        }
        let mut writer_guard = lock_unpoisoned(&self.shared.writer);
        if self.shared.is_closing_or_writer_closed() {
            let stale = writer_guard.take();
            drop(writer_guard);
            self.shared.drop_writer_when_room(stale);
            return Err(PtyError::Closed);
        }
        let Some(writer) = writer_guard.as_mut() else {
            return Err(PtyError::Closed);
        };
        let res = writer.write_all(data).and_then(|()| writer.flush());
        if self.shared.is_closing_or_writer_closed() {
            let stale = writer_guard.take();
            drop(writer_guard);
            self.shared.drop_writer_when_room(stale);
        }
        res?;
        Ok(())
    }

    /// Resizes the underlying PTY grid dimensions.
    pub fn resize(&self, size: PtySize) -> Result<(), PtyError> {
        size.validate()?;
        if self.shared.close_started.load(Ordering::Acquire) {
            return Err(PtyError::Closed);
        }
        let master_guard = lock_unpoisoned(&self.shared.master);
        let Some(master) = master_guard.as_ref() else {
            return Err(PtyError::Closed);
        };
        master
            .resize(size.into())
            .map_err(|err| PtyError::ResizeFailed {
                cols: size.cols,
                rows: size.rows,
                reason: err.to_string(),
            })
    }

    /// Initiates a non-blocking soft close of the PTY input stream and process group.
    ///
    /// Idempotent and safe to call even after [`PtySession::close`] has completed.
    pub fn try_close(&self) -> Result<(), PtyError> {
        self.shared.request_soft_close();
        Ok(())
    }

    /// Returns `true` if the session has begun closing or has already closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.is_closing_or_writer_closed()
    }
}

/// Managed cross-platform PTY session with bounded output backpressure and a single-close
/// Drain-on-Close lifecycle state machine.
pub struct PtySession {
    shared: Arc<SessionShared>,
}

impl fmt::Debug for PtySession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PtySession")
            .field("pid", &self.shared.pid)
            .field("state", &self.state())
            .field("backpressure", &self.backpressure_stats())
            .finish()
    }
}

impl PtySession {
    /// Opens a native PTY, spawns the configured command (or default discovered shell),
    /// attaches OS process-tree lifecycle tracking, and starts the bounded output reader thread.
    pub fn spawn(config: PtyConfig) -> Result<Self, PtyError> {
        config.validate()?;

        let program = resolve_program(&config);
        let cmd = build_command(&program, &config);

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(config.size.into())
            .map_err(|err| PtyError::OpenFailed(err.to_string()))?;

        #[cfg(unix)]
        let (reader, reader_wakeup) = match pair.master.as_raw_fd() {
            Some(master_fd) => {
                let (unix_reader, wakeup) = UnixPtyReader::from_master_fd(master_fd)
                    .map_err(|err| PtyError::OpenFailed(err.to_string()))?;
                (PtyReaderStream::Unix(unix_reader), Some(wakeup))
            }
            None => {
                let fallback = pair
                    .master
                    .try_clone_reader()
                    .map_err(|err| PtyError::OpenFailed(err.to_string()))?;
                (PtyReaderStream::Generic(fallback), None)
            }
        };
        #[cfg(not(unix))]
        let reader = PtyReaderStream::Generic(
            pair.master
                .try_clone_reader()
                .map_err(|err| PtyError::OpenFailed(err.to_string()))?,
        );

        #[cfg(not(target_os = "linux"))]
        let writer = pair
            .master
            .take_writer()
            .map_err(|err| PtyError::OpenFailed(err.to_string()))?;
        #[cfg(target_os = "linux")]
        let (writer, writer_gate) = {
            let master_fd = pair
                .master
                .as_raw_fd()
                .ok_or_else(|| PtyError::OpenFailed("PTY master has no descriptor".to_owned()))?;
            let (writer, gate) = LinuxPtyWriter::new(master_fd)
                .map_err(|err| PtyError::OpenFailed(err.to_string()))?;
            let writer: Box<dyn Write + Send> = Box::new(writer);
            (writer, Arc::downgrade(&gate))
        };

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|err| PtyError::SpawnFailed {
                program: program.clone(),
                reason: err.to_string(),
            })?;

        // Drop slave immediately so POSIX readers receive EOF on child exit and Windows
        // ConPTY releases the slave's Arc clone of the PseudoConsole handle.
        drop(pair.slave);

        let pid = child.process_id();

        #[cfg(windows)]
        let job = child
            .as_raw_handle()
            .and_then(WindowsJobObject::create_and_assign);
        #[cfg(windows)]
        let child_exit = ProcessExit::of(&*child);

        let queue = Arc::new(BoundedOutputQueue::new(
            config.high_water_bytes,
            config.low_water_bytes,
        ));

        let shared = Arc::new(SessionShared {
            state: Mutex::new(StateInner {
                current: PtyState::Spawning,
                exit_status: None,
                reaped: false,
            }),
            reaped_cv: Condvar::new(),
            close_started: AtomicBool::new(false),
            soft_close_sent: AtomicBool::new(false),
            #[cfg(unix)]
            session_asked: AtomicBool::new(false),
            #[cfg(unix)]
            spare_session: AtomicBool::new(false),
            writer_closed: AtomicBool::new(false),
            reader_stop: AtomicBool::new(false),
            grace_period_ms: config.grace_period_ms,
            pid,
            queue,
            writer: Mutex::new(Some(writer)),
            #[cfg(target_os = "linux")]
            writer_gate,
            master: Mutex::new(Some(pair.master)),
            child: Mutex::new(ChildSlot {
                handle: Some(child),
                signaling_disarmed: false,
            }),
            #[cfg(unix)]
            reader_wakeup,
            #[cfg(windows)]
            job: Mutex::new(job),
            reader_handle: Mutex::new(None),
        });

        let read_chunk_size = (config.high_water_bytes / 2).clamp(512, 16 * 1024);
        let reader_shared = Arc::clone(&shared);
        let spawn_res = thread::Builder::new()
            .name("termoth-pty-reader".to_owned())
            .spawn(move || run_reader_loop(reader, reader_shared, read_chunk_size));

        match spawn_res {
            Ok(handle) => {
                *lock_unpoisoned(&shared.reader_handle) = Some(handle);
                shared.set_state(PtyState::Running);
                #[cfg(windows)]
                if let Err(err) = child_exit.and_then(|exit| end_output_at_exit(exit, &shared)) {
                    tracing::warn!(error = %err, "the end of a shell will not be noticed");
                }
                Ok(Self { shared })
            }
            Err(err) => {
                let _ = shared.close_with_grace(Duration::from_millis(50));
                Err(PtyError::ReaderThreadSpawn(err))
            }
        }
    }

    /// Returns a decoupled [`PtyWriter`] handle that can write input, resize, or request a
    /// soft close independently of output backpressure.
    #[must_use]
    pub fn writer(&self) -> PtyWriter {
        PtyWriter {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Returns the OS process identifier of the spawned child, if available.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.shared.pid
    }

    /// Returns the current lifecycle state of the PTY session.
    #[must_use]
    pub fn state(&self) -> PtyState {
        self.shared.current_state()
    }

    /// Queries the current PTY dimensions from the kernel/ConPTY handle.
    pub fn size(&self) -> Result<PtySize, PtyError> {
        if self.shared.close_started.load(Ordering::Acquire) {
            return Err(PtyError::Closed);
        }
        let master_guard = lock_unpoisoned(&self.shared.master);
        let Some(master) = master_guard.as_ref() else {
            return Err(PtyError::Closed);
        };
        master
            .get_size()
            .map(PtySize::from)
            .map_err(|err| PtyError::OpenFailed(err.to_string()))
    }

    /// Writes all bytes to the PTY input stream via the decoupled writer handle.
    pub fn write_all(&self, data: &[u8]) -> Result<(), PtyError> {
        self.writer().write_all(data)
    }

    /// Resizes the PTY grid via the decoupled writer handle.
    pub fn resize(&self, size: PtySize) -> Result<(), PtyError> {
        self.writer().resize(size)
    }

    /// The process group in the foreground of the terminal. `None` once closed, and where the OS
    /// has no such thing or will not tell.
    #[must_use]
    pub fn foreground_group(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            lock_unpoisoned(&self.shared.master)
                .as_ref()
                .and_then(|master| master.process_group_leader())
                .and_then(|group| u32::try_from(group).ok())
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// Attempts to read the next buffered output chunk without blocking.
    #[must_use]
    pub fn try_read_chunk(&self) -> PtyRead {
        self.shared.queue.try_pop()
    }

    /// Waits up to `timeout` for the next buffered output chunk or EOF.
    #[must_use]
    pub fn read_chunk_timeout(&self, timeout: Duration) -> PtyRead {
        self.shared.queue.pop_timeout(timeout)
    }

    /// Blocks until the next buffered output chunk arrives or EOF is reached.
    #[must_use]
    pub fn read_chunk(&self) -> Option<Vec<u8>> {
        self.shared.queue.pop_blocking()
    }

    /// Returns a snapshot of bounded queue occupancy and backpressure statistics.
    #[must_use]
    pub fn backpressure_stats(&self) -> BackpressureStats {
        self.shared.queue.stats()
    }

    /// Waits up to `timeout` on a condition variable until the reader thread pauses at
    /// `high_water_bytes`.
    #[must_use]
    pub fn wait_until_paused(&self, timeout: Duration) -> bool {
        self.shared.queue.wait_until_paused(timeout)
    }

    /// Non-blocking poll of child exit status.
    pub fn try_wait(&self) -> Result<Option<ExitStatus>, PtyError> {
        self.shared.try_wait_child()
    }

    /// Waits up to `timeout` for the child process to exit without discarding unread output.
    pub fn wait_timeout(&self, timeout: Duration) -> Result<Option<ExitStatus>, PtyError> {
        self.shared.wait_timeout(timeout)
    }

    /// Executes the single-close Drain-on-Close FSM using [`PtyConfig::grace_period_ms`].
    ///
    /// Safe to call multiple times; subsequent calls are idempotent and return the same
    /// [`ExitStatus`].
    pub fn close(&self) -> Result<ExitStatus, PtyError> {
        self.shared
            .close_with_grace(Duration::from_millis(self.shared.grace_period_ms))
    }

    /// Closes after the output ended by itself, as when the shell runs `exit`: waits up to
    /// `grace` for the shell, and leaves the jobs it did not end itself.
    pub fn close_ended(&self, grace: Duration) -> Result<ExitStatus, PtyError> {
        #[cfg(unix)]
        self.shared.spare_session.store(true, Ordering::Release);
        // The end of the output comes before the shell can be reaped.
        let deadline = Instant::now().checked_add(grace);
        while matches!(self.shared.try_wait_child(), Ok(None))
            && deadline.is_some_and(|deadline| Instant::now() < deadline)
        {
            thread::sleep(Duration::from_millis(2));
        }
        self.shared.close_with_grace(grace)
    }

    /// Executes the single-close Drain-on-Close FSM using an explicit grace duration.
    pub fn close_with_grace(&self, grace: Duration) -> Result<ExitStatus, PtyError> {
        self.shared.close_with_grace(grace)
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        let _ = self
            .shared
            .close_with_grace(Duration::from_millis(self.shared.grace_period_ms));
    }
}

fn resolve_program(config: &PtyConfig) -> String {
    if let Some(program) = &config.program {
        return program.clone();
    }
    if let Some(shell) = default_shell() {
        return shell.path.to_string_lossy().into_owned();
    }
    if cfg!(windows) {
        "cmd.exe".to_owned()
    } else {
        "/bin/sh".to_owned()
    }
}

/// Where a session without a [`PtyConfig::cwd`] starts, told the way `portable-pty` picks it from
/// the environment the child gets, `env` being [`PtyConfig::env`]. `None` when it cannot be told.
#[must_use]
pub fn default_working_dir(env: &[(String, String)]) -> Option<PathBuf> {
    let mut cmd = CommandBuilder::new("");
    for (key, value) in env {
        cmd.env(key, value);
    }
    #[cfg(not(windows))]
    {
        let home = match cmd.get_env("HOME") {
            // For one that is not UTF-8, `portable-pty` takes the password database's directory,
            // which cannot be read from here.
            Some(home) => PathBuf::from(home.to_str()?),
            // Without `HOME` both go to the password database.
            None => std::env::home_dir()?,
        };
        // A relative one is taken from this process's directory.
        std::path::absolute(home).ok()
    }
    #[cfg(windows)]
    {
        // Without a usable profile the child inherits this process's directory.
        cmd.get_env("USERPROFILE")
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir())
            .and_then(|dir| std::path::absolute(dir).ok())
            .or_else(|| std::env::current_dir().ok())
    }
}

fn is_scrubbed_nested_agent_env_os_key(key: &OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        is_scrubbed_nested_agent_env_key_bytes(key.as_bytes())
    }
    #[cfg(not(unix))]
    {
        let lossy = key.to_string_lossy();
        is_scrubbed_nested_agent_env_key(lossy.as_ref())
    }
}

fn build_command(program: &str, config: &PtyConfig) -> CommandBuilder {
    let launch_plan = prepare_shell_launch(program, config);
    let mut cmd = CommandBuilder::new(program);
    if let Some(plan) = &launch_plan {
        cmd.args(&plan.args);
    } else {
        cmd.args(&config.args);
    }

    if let Some(cwd) = &config.cwd {
        cmd.cwd(cwd);
    }

    if config.clear_inherited_claude_env {
        // Strip inherited nested coding-agent and launcher session variables so spawned terminal
        // shells start with a clean session environment (before applying explicit `config.env`).
        for (key, _) in std::env::vars_os() {
            if is_scrubbed_nested_agent_env_os_key(&key) {
                cmd.env_remove(&key);
            }
        }
        // Explicitly remove all known session keys that may also originate from Windows registry
        // base environments populated by `portable-pty`.
        for known in INHERITED_AGENT_SESSION_ENV_VARS {
            cmd.env_remove(known);
        }
    }

    let has_explicit_env = |name: &str| {
        config.env.iter().any(|(k, _)| {
            #[cfg(windows)]
            {
                k.eq_ignore_ascii_case(name)
            }
            #[cfg(not(windows))]
            {
                k == name
            }
        })
    };

    // Unconditionally advertise Termoth's VT capabilities instead of inheriting a parent
    // `TERM=dumb` or foreign `TERM_PROGRAM`, unless explicitly overridden in `PtyConfig::env`.
    for (key, value) in [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "Termoth"),
    ] {
        if !has_explicit_env(key) {
            cmd.env(key, value);
        }
    }
    if !has_explicit_env("TERM_PROGRAM") && !has_explicit_env("TERM_PROGRAM_VERSION") {
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    }

    // Apply explicit overrides so caller-provided values are honored; shell integration wraps
    // `ZDOTDIR`/`XDG_DATA_DIRS` on top and restores the caller's exact value on shell startup.
    for (key, value) in &config.env {
        cmd.env(key, value);
    }

    if let Some(plan) = launch_plan {
        for key in &plan.env_remove {
            cmd.env_remove(key);
        }
        for (key, value) in &plan.env_set {
            cmd.env(key, value);
        }
    }

    cmd
}

fn run_reader_loop(mut reader: PtyReaderStream, shared: Arc<SessionShared>, chunk_capacity: usize) {
    let mut exit_guard = ReaderExitGuard {
        shared: Arc::clone(&shared),
        read_error: None,
    };
    let mut buf = vec![0u8; chunk_capacity];

    #[cfg(windows)]
    let mut startup_dsr = ConPtyStartupDsrFilter::new();

    loop {
        if shared.reader_stop.load(Ordering::Acquire) {
            break;
        }
        shared.queue.wait_while_paused();
        if shared.reader_stop.load(Ordering::Acquire) {
            break;
        }

        let read_result: io::Result<Option<usize>> = match &mut reader {
            #[cfg(unix)]
            PtyReaderStream::Unix(unix_reader) => {
                unix_reader.read_interruptible(&mut buf, &shared.reader_stop)
            }
            PtyReaderStream::Generic(generic) => generic.read(&mut buf).map(Some),
        };

        match read_result {
            Ok(None | Some(0)) => break,
            Ok(Some(n)) => {
                #[cfg(windows)]
                let chunk = {
                    let (filtered, should_reply) = startup_dsr.process(&buf[..n]);
                    if should_reply {
                        reply_windows_startup_cpr(&shared);
                    }
                    filtered
                };
                #[cfg(not(windows))]
                let chunk = buf[..n].to_vec();

                if !chunk.is_empty() {
                    shared.queue.push(chunk);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if is_eof_io_error(&err) => break,
            Err(err) => {
                exit_guard.read_error = Some(err.to_string());
                break;
            }
        }
    }

    #[cfg(windows)]
    {
        let trailing = startup_dsr.finish();
        if !trailing.is_empty() {
            shared.queue.push(trailing);
        }
    }

    drop(reader);
    drop(exit_guard);
}

fn is_eof_io_error(err: &io::Error) -> bool {
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(libc::EIO | libc::ENXIO)) {
        return true;
    }

    matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof
    )
}

/// [`Child::try_wait`], which on Windows takes a child that exited with code 259 (`STILL_ACTIVE`)
/// for a running one.
fn poll_child(child: &mut dyn Child) -> io::Result<Option<portable_pty::ExitStatus>> {
    match child.try_wait() {
        #[cfg(windows)]
        Ok(None) if ProcessExit::of(child).is_ok_and(|exit| exit.has_ended()) => {
            child.wait().map(Some)
        }
        polled => polled,
    }
}

/// Gives Windows the end of output that a Unix PTY has when its child ends. The pseudo console
/// outlives its programs and keeps the output pipe open until it is closed; closing it lets the
/// reader take what is left and then reach EOF.
#[cfg(windows)]
fn end_output_at_exit(exit: ProcessExit, shared: &Arc<SessionShared>) -> io::Result<()> {
    let shared = Arc::clone(shared);
    thread::Builder::new()
        .name("termoth-pty-exit".to_owned())
        .spawn(move || {
            if let Err(err) = exit.wait() {
                tracing::warn!(error = %err, "the end of a shell will not be noticed");
                return;
            }
            if shared.close_started.load(Ordering::Acquire) {
                return;
            }
            // In the order of `close_with_grace`, and with no lock held: closing the console can
            // block until the reader has drained it.
            let job = lock_unpoisoned(&shared.job).take();
            drop(job);
            let master = lock_unpoisoned(&shared.master).take();
            drop(master);
        })
        .map(drop)
}

#[cfg(windows)]
struct ConPtyStartupDsrFilter {
    done: bool,
    bytes_scanned: usize,
    pending: Vec<u8>,
}

#[cfg(windows)]
impl ConPtyStartupDsrFilter {
    fn new() -> Self {
        Self {
            done: false,
            bytes_scanned: 0,
            pending: Vec::with_capacity(CONPTY_STARTUP_DSR_QUERY.len() - 1),
        }
    }

    /// Scans up to the first `CONPTY_STARTUP_SCAN_LIMIT` bytes of ConPTY startup output for
    /// `\x1b[6n` (even when split across consecutive `read()` calls), strips the first match,
    /// and reports whether the one-shot `\x1b[1;1R` reply should be dispatched.
    fn process(&mut self, incoming: &[u8]) -> (Vec<u8>, bool) {
        if self.done {
            return (incoming.to_vec(), false);
        }

        let remaining = CONPTY_STARTUP_SCAN_LIMIT.saturating_sub(self.bytes_scanned);
        if remaining == 0 {
            self.done = true;
            let mut out = std::mem::take(&mut self.pending);
            out.extend_from_slice(incoming);
            return (out, false);
        }

        let scan_len = incoming.len().min(remaining);
        let (to_scan, tail_after_limit) = incoming.split_at(scan_len);
        self.bytes_scanned = self.bytes_scanned.saturating_add(scan_len);

        let mut combined = Vec::with_capacity(self.pending.len() + scan_len);
        combined.extend_from_slice(&self.pending);
        self.pending.clear();
        combined.extend_from_slice(to_scan);

        if let Some(pos) = find_subslice(&combined, CONPTY_STARTUP_DSR_QUERY) {
            self.done = true;
            combined.drain(pos..pos + CONPTY_STARTUP_DSR_QUERY.len());
            combined.extend_from_slice(tail_after_limit);
            return (combined, true);
        }

        if self.bytes_scanned >= CONPTY_STARTUP_SCAN_LIMIT {
            self.done = true;
            combined.extend_from_slice(tail_after_limit);
            return (combined, false);
        }

        let hold = trailing_dsr_prefix_len(&combined);
        if hold > 0 {
            let split_at = combined.len().saturating_sub(hold);
            self.pending.extend_from_slice(&combined[split_at..]);
            combined.truncate(split_at);
        }
        (combined, false)
    }

    fn finish(&mut self) -> Vec<u8> {
        self.done = true;
        std::mem::take(&mut self.pending)
    }
}

#[cfg(windows)]
fn trailing_dsr_prefix_len(buf: &[u8]) -> usize {
    for len in (1..CONPTY_STARTUP_DSR_QUERY.len()).rev() {
        if buf.ends_with(&CONPTY_STARTUP_DSR_QUERY[..len]) {
            return len;
        }
    }
    0
}

#[cfg(windows)]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(windows)]
fn reply_windows_startup_cpr(shared: &Arc<SessionShared>) {
    if shared.is_closing_or_writer_closed() {
        return;
    }
    // Dispatch the one-shot 6-byte CPR reply off the reader thread so output draining never
    // stalls behind a contended or blocked ConPTY input pipe (preventing ClosePseudoConsole
    // deadlocks).
    let reply_shared = Arc::clone(shared);
    let _ = thread::Builder::new()
        .name("termoth-pty-cpr".to_owned())
        .spawn(move || {
            if reply_shared.is_closing_or_writer_closed() {
                return;
            }
            let mut writer_guard = lock_unpoisoned(&reply_shared.writer);
            if reply_shared.is_closing_or_writer_closed() {
                let stale = writer_guard.take();
                drop(writer_guard);
                drop(stale);
                return;
            }
            if let Some(writer) = writer_guard.as_mut() {
                let _ = writer.write_all(CONPTY_STARTUP_DSR_REPLY);
                let _ = writer.flush();
            }
        });
}
