use crate::error::PtyError;
use crate::queue::{BoundedOutputQueue, PtyRead, lock_unpoisoned, wait_unpoisoned};
use crate::shell::default_shell;
#[cfg(unix)]
use crate::sys;
#[cfg(windows)]
use crate::sys::win::WindowsJobObject;
use crate::types::{
    BackpressureStats, ExitStatus, PtyConfig, PtySize, PtyState, is_scrubbed_nested_agent_env_key,
};
use portable_pty::{Child, CommandBuilder, MasterPty, native_pty_system};
use std::fmt;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FORCE_KILL_REAP_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(windows)]
const CONPTY_STARTUP_DSR_QUERY: &[u8] = b"\x1b[6n";
#[cfg(windows)]
const CONPTY_STARTUP_DSR_REPLY: &[u8] = b"\x1b[1;1R";

struct StateInner {
    current: PtyState,
    exit_status: Option<ExitStatus>,
    reaped: bool,
}

struct SessionShared {
    state: Mutex<StateInner>,
    reaped_cv: Condvar,
    close_started: AtomicBool,
    soft_close_sent: AtomicBool,
    grace_period_ms: u64,
    pid: Option<u32>,
    queue: Arc<BoundedOutputQueue>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    #[cfg(windows)]
    job: Mutex<Option<WindowsJobObject>>,
    reader_handle: Mutex<Option<JoinHandle<()>>>,
}

impl SessionShared {
    fn current_state(&self) -> PtyState {
        lock_unpoisoned(&self.state).current.clone()
    }

    fn set_state(&self, next: PtyState) {
        lock_unpoisoned(&self.state).current = next;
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

        let polled = {
            let mut child_guard = lock_unpoisoned(&self.child);
            match child_guard.as_mut() {
                Some(child) => child.try_wait().map_err(PtyError::WaitFailed)?,
                None => None,
            }
        };

        if let Some(raw_status) = polled {
            let status = ExitStatus::from(raw_status);
            let mut state = lock_unpoisoned(&self.state);
            state.exit_status = Some(status.clone());
            if !state.reaped && !state.current.is_closing_or_closed() {
                state.current = PtyState::Exited(status.clone());
            }
            return Ok(Some(status));
        }

        Ok(None)
    }

    fn wait_timeout(&self, timeout: Duration) -> Result<Option<ExitStatus>, PtyError> {
        if let Some(status) = self.try_wait_child()? {
            return Ok(Some(status));
        }

        let deadline = Instant::now().checked_add(timeout);
        let mut poll_step = Duration::from_millis(2);

        loop {
            let Some(remaining) = deadline.map(|dl| dl.saturating_duration_since(Instant::now()))
            else {
                return Ok(None);
            };
            if remaining.is_zero() {
                return self.try_wait_child();
            }

            let wait_slice = remaining.min(poll_step);
            let _ = self.queue.wait_for_eof_notification(wait_slice);

            if let Some(status) = self.try_wait_child()? {
                return Ok(Some(status));
            }

            poll_step = (poll_step * 2).min(Duration::from_millis(15));
        }
    }

    /// Initiates a non-blocking soft close: unblocks backpressure into drain mode, sends a
    /// soft termination signal, and closes the input writer handle.
    fn request_soft_close(&self) {
        if self.close_started.load(Ordering::Acquire) {
            return;
        }
        if self.soft_close_sent.swap(true, Ordering::AcqRel) {
            return;
        }

        {
            let mut state = lock_unpoisoned(&self.state);
            if matches!(state.current, PtyState::Spawning | PtyState::Running) {
                state.current = PtyState::SoftClosing;
            }
        }

        self.queue.enter_drain_mode();
        self.send_soft_termination_and_drop_writer();
    }

    fn send_soft_termination_and_drop_writer(&self) {
        #[cfg(windows)]
        {
            let mut writer_opt = lock_unpoisoned(&self.writer).take();
            if let Some(writer) = writer_opt.as_mut() {
                // Send Ctrl+C (ETX) before closing the ConPTY input pipe so interactive
                // shells/tools receive a graceful interrupt signal.
                let _ = writer.write_all(&[0x03]);
                let _ = writer.flush();
            }
            drop(writer_opt);
        }

        #[cfg(unix)]
        {
            let writer_opt = lock_unpoisoned(&self.writer).take();
            drop(writer_opt);

            let fg_pgid = {
                let master_guard = lock_unpoisoned(&self.master);
                master_guard
                    .as_ref()
                    .and_then(|master| master.process_group_leader())
            };
            sys::send_sigterm(fg_pgid, self.pid);
        }

        #[cfg(not(any(unix, windows)))]
        {
            let writer_opt = lock_unpoisoned(&self.writer).take();
            drop(writer_opt);
        }
    }

    fn force_kill_child(&self) {
        #[cfg(unix)]
        {
            let fg_pgid = {
                let master_guard = lock_unpoisoned(&self.master);
                master_guard
                    .as_ref()
                    .and_then(|master| master.process_group_leader())
            };
            sys::send_sigkill(fg_pgid, self.pid);
        }

        #[cfg(windows)]
        {
            let job_guard = lock_unpoisoned(&self.job);
            if let Some(job) = job_guard.as_ref() {
                job.terminate(1);
            }
        }

        let mut child_guard = lock_unpoisoned(&self.child);
        if let Some(child) = child_guard.as_mut() {
            let _ = child.kill();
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

        // Always lift backpressure pause immediately so the dedicated reader thread keeps
        // draining the OS output pipe concurrently with child shutdown and ConPTY closure.
        self.queue.enter_drain_mode();

        let mut final_status = self.try_wait_child().ok().flatten();

        if final_status.is_none() {
            self.set_state(PtyState::SoftClosing);
            if !self.soft_close_sent.swap(true, Ordering::AcqRel) {
                self.send_soft_termination_and_drop_writer();
            } else {
                let writer_opt = lock_unpoisoned(&self.writer).take();
                drop(writer_opt);
            }

            self.set_state(PtyState::Draining);
            final_status = self.wait_timeout(grace).ok().flatten();

            if final_status.is_none() {
                self.set_state(PtyState::Killed);
                self.force_kill_child();
                final_status = self.wait_timeout(FORCE_KILL_REAP_TIMEOUT).ok().flatten();
            }
        } else {
            self.set_state(PtyState::Draining);
            let writer_opt = lock_unpoisoned(&self.writer).take();
            drop(writer_opt);
        }

        let status = final_status.unwrap_or_else(|| {
            if cfg!(unix) {
                ExitStatus::signaled("SIGKILL")
            } else {
                ExitStatus::exited(1)
            }
        });
        {
            let mut state = lock_unpoisoned(&self.state);
            state.current = PtyState::Exited(status.clone());
            state.exit_status = Some(status.clone());
        }

        // CRITICAL ConPTY & POSIX teardown order:
        // Drop the master PTY handle OUTSIDE any lock WHILE the reader thread is still running
        // and draining output. On Windows ConPTY, `ClosePseudoConsole` blocks until the output
        // pipe drains; joining the reader thread before dropping `master` would deadlock.
        let master = lock_unpoisoned(&self.master).take();
        drop(master);

        let child = lock_unpoisoned(&self.child).take();
        drop(child);

        #[cfg(windows)]
        {
            let job = lock_unpoisoned(&self.job).take();
            drop(job);
        }

        let reader_handle = lock_unpoisoned(&self.reader_handle).take();
        if let Some(handle) = reader_handle {
            let _ = handle.join();
        }

        {
            let mut state = lock_unpoisoned(&self.state);
            state.current = PtyState::Reaped;
            state.reaped = true;
            self.reaped_cv.notify_all();
        }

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
        if self.shared.close_started.load(Ordering::Acquire) {
            return Err(PtyError::Closed);
        }
        let mut writer_guard = lock_unpoisoned(&self.shared.writer);
        let Some(writer) = writer_guard.as_mut() else {
            return Err(PtyError::Closed);
        };
        writer.write_all(data)?;
        writer.flush()?;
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
        self.shared.close_started.load(Ordering::Acquire)
            || lock_unpoisoned(&self.shared.writer).is_none()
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

        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| PtyError::OpenFailed(err.to_string()))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|err| PtyError::OpenFailed(err.to_string()))?;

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
            grace_period_ms: config.grace_period_ms,
            pid,
            queue,
            writer: Mutex::new(Some(writer)),
            master: Mutex::new(Some(pair.master)),
            child: Mutex::new(Some(child)),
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

fn build_command(program: &str, config: &PtyConfig) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(program);
    cmd.args(&config.args);

    if let Some(cwd) = &config.cwd {
        cmd.cwd(cwd);
    }

    if config.clear_inherited_claude_env {
        // Scrub leaked nested agent session variables from the inherited environment.
        for (key, _) in std::env::vars_os() {
            if let Some(key_str) = key.to_str()
                && is_scrubbed_nested_agent_env_key(key_str)
            {
                cmd.env_remove(&key);
            }
        }
        // Explicitly remove well-known keys that may also originate from Windows registry
        // base environments populated by `portable-pty`.
        for known in [
            "CLAUDECODE",
            "CLAUDE_CODE_CHILD_SESSION",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_CODE_SSE_PORT",
        ] {
            cmd.env_remove(known);
        }
    }

    let explicit_term = config
        .env
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("TERM"));
    if !explicit_term && cmd.get_env("TERM").is_none() {
        cmd.env("TERM", "xterm-256color");
    }

    // Apply explicit overrides last so caller-provided values are always honored.
    for (key, value) in &config.env {
        cmd.env(key, value);
    }

    cmd
}

fn run_reader_loop(
    mut reader: Box<dyn Read + Send>,
    shared: Arc<SessionShared>,
    chunk_capacity: usize,
) {
    let mut buf = vec![0u8; chunk_capacity];
    let mut read_error: Option<String> = None;

    #[cfg(windows)]
    let mut startup_cpr_handled = false;
    #[cfg(windows)]
    let mut startup_bytes_seen: usize = 0;

    loop {
        shared.queue.wait_while_paused();

        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                #[cfg(windows)]
                let chunk = {
                    let mut chunk = buf[..n].to_vec();
                    if !startup_cpr_handled && startup_bytes_seen < 1024 {
                        if let Some(pos) = find_subslice(&chunk, CONPTY_STARTUP_DSR_QUERY) {
                            startup_cpr_handled = true;
                            reply_windows_startup_cpr(&shared);
                            chunk.drain(pos..pos + CONPTY_STARTUP_DSR_QUERY.len());
                        }
                        startup_bytes_seen = startup_bytes_seen.saturating_add(n);
                    }
                    chunk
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
                read_error = Some(err.to_string());
                break;
            }
        }
    }

    shared.queue.mark_eof(read_error);
}

fn is_eof_io_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof
    ) {
        return true;
    }

    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(libc::EIO | libc::ENXIO)) {
        return true;
    }

    false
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
fn reply_windows_startup_cpr(shared: &SessionShared) {
    if shared.close_started.load(Ordering::Acquire) {
        return;
    }
    let mut writer_guard = lock_unpoisoned(&shared.writer);
    if let Some(writer) = writer_guard.as_mut() {
        let _ = writer.write_all(CONPTY_STARTUP_DSR_REPLY);
        let _ = writer.flush();
    }
}
