use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sysinfo::{CpuRefreshKind, MemoryRefreshKind, System};
use termoth_pty::process_lineage_reader;

use crate::aggregate::{aggregate_with_current_names, normalize_targets, sanitize_percent};
use crate::processes::ProcessTable;
use crate::{PaneTarget, SystemMonitorSnapshot};

/// Default polling interval for [`MonitorService`] background telemetry collection.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Minimum permitted polling interval and minimum cooldown between consecutive samples.
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Maximum permitted polling interval (1 hour) so deadline arithmetic never overflows.
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(3600);

/// Bounded capacity for the asynchronous snapshot channel exposed by [`MonitorService`].
pub const SNAPSHOT_CHANNEL_CAPACITY: usize = 8;

/// Bounded capacity for wakeup signals sent to the [`MonitorService`] worker thread.
const COMMAND_CHANNEL_CAPACITY: usize = 32;

/// Reusable cross-platform resource sampler.
///
/// Reads host CPU and RAM, and for each process its CPU, RSS, name, parent and start time. It
/// never causes the arguments or environment of any process to be read, so secrets passed to
/// other host processes stay where they are. On macOS `sysinfo` reads only the host totals,
/// because its process refresh always reads both.
pub struct ResourceSampler {
    system: System,
    processes: ProcessTable,
    app_pid: u32,
    #[cfg(target_os = "linux")]
    start_times: StartTimes,
}

/// The first start time seen of each agent, by pid, with the raw ticks it came from. Linux gives
/// no Unix time: working one out again would move it whenever the clock is set.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct StartTimes(std::collections::HashMap<u32, (u64, u64)>);

#[cfg(target_os = "linux")]
impl StartTimes {
    fn get(&mut self, pid: u32, now_ms: impl FnOnce() -> Option<u64>) -> Option<u64> {
        let ticks = termoth_pty::process_start_ticks(pid)?;
        if let Some(&(first_ticks, started_at_ms)) = self.0.get(&pid)
            && first_ticks == ticks
        {
            return Some(started_at_ms);
        }
        let started_at_ms = now_ms()?;
        self.0.insert(pid, (ticks, started_at_ms));
        Some(started_at_ms)
    }

    fn keep(&mut self, records: &[crate::ProcessRecord]) {
        let live: std::collections::HashSet<u32> = records.iter().map(|rec| rec.pid).collect();
        self.0.retain(|pid, _| live.contains(pid));
    }
}

impl fmt::Debug for ResourceSampler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceSampler")
            .field("app_pid", &self.app_pid)
            .field("cpu_core_count", &self.system.cpus().len())
            .finish_non_exhaustive()
    }
}

impl Default for ResourceSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceSampler {
    /// Creates a reusable sampler anchored to the current process PID (`std::process::id()`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_app_pid(std::process::id())
    }

    /// Creates a reusable sampler anchored to an explicit `app_pid`.
    #[must_use]
    pub fn with_app_pid(app_pid: u32) -> Self {
        Self {
            system: System::new(),
            processes: ProcessTable::new(),
            app_pid,
            #[cfg(target_os = "linux")]
            start_times: StartTimes::default(),
        }
    }

    /// Refreshes host CPU, host RAM, and process CPU/RSS metrics and produces a
    /// [`SystemMonitorSnapshot`] aggregated across the app, daemon, and tracked pane subtrees.
    #[must_use]
    pub fn sample(
        &mut self,
        daemon_pid: Option<u32>,
        targets: &[PaneTarget],
    ) -> SystemMonitorSnapshot {
        self.system
            .refresh_cpu_specifics(CpuRefreshKind::new().with_cpu_usage());
        self.system
            .refresh_memory_specifics(MemoryRefreshKind::new().with_ram());
        let records = self.processes.records(&mut self.system);

        #[cfg(target_os = "linux")]
        self.start_times.keep(&records);
        let lineage = process_lineage_reader();
        #[cfg(target_os = "linux")]
        let started_at_ms = |pid| {
            self.start_times
                .get(pid, || lineage(pid).map(|process| process.started_at_ms))
        };
        #[cfg(not(target_os = "linux"))]
        let started_at_ms = |pid| lineage(pid).map(|process| process.started_at_ms);
        let aggregated = aggregate_with_current_names(
            &records,
            self.app_pid,
            daemon_pid,
            targets,
            |pid| self.processes.current_name(&self.system, pid),
            started_at_ms,
        );

        SystemMonitorSnapshot {
            host_cpu_percent: sanitize_percent(self.system.global_cpu_usage(), 100.0),
            host_memory_used_bytes: self.system.used_memory(),
            host_memory_total_bytes: self.system.total_memory(),
            cpu_core_count: self.system.cpus().len(),
            app_pid: self.app_pid,
            app_rss_bytes: aggregated.app_rss_bytes,
            app_cpu_percent: aggregated.app_cpu_percent,
            daemon_pid,
            daemon_rss_bytes: aggregated.daemon_rss_bytes,
            daemon_cpu_percent: aggregated.daemon_cpu_percent,
            panes: aggregated.panes,
        }
    }
}

#[derive(Default)]
struct SharedTargets {
    daemon_pid: Option<u32>,
    targets: Vec<PaneTarget>,
    generation: u64,
}

#[derive(Default)]
struct MonitorSharedState {
    targets: Mutex<SharedTargets>,
    refresh_requested: AtomicBool,
    stopped: AtomicBool,
}

enum MonitorSignal {
    TargetsUpdated,
    RefreshNow,
    Stop,
}

/// Dedicated background telemetry service polling host and pane resource usage off the UI thread.
///
/// Publishes snapshots onto a bounded [`async_channel::Receiver`] (`capacity = 8`) and accepts
/// non-blocking target updates, immediate refresh triggers, and shutdown signals. Dropping
/// [`MonitorService`] signals shutdown and detaches the worker thread without blocking.
pub struct MonitorService {
    shared: Arc<MonitorSharedState>,
    signal_tx: SyncSender<MonitorSignal>,
    snapshot_rx: async_channel::Receiver<SystemMonitorSnapshot>,
    poll_interval: Duration,
    thread_handle: Option<JoinHandle<()>>,
}

impl fmt::Debug for MonitorService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MonitorService")
            .field("poll_interval", &self.poll_interval)
            .field("stopped", &self.shared.stopped.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl MonitorService {
    /// Spawns a background monitor thread polling every [`DEFAULT_POLL_INTERVAL`] (2 seconds).
    pub fn spawn() -> io::Result<Self> {
        Self::spawn_with_interval(DEFAULT_POLL_INTERVAL)
    }

    /// Spawns a background monitor thread polling at `poll_interval` (clamped to `100ms..=3600s`).
    pub fn spawn_with_interval(poll_interval: Duration) -> io::Result<Self> {
        let effective_interval = poll_interval.clamp(MIN_POLL_INTERVAL, MAX_POLL_INTERVAL);
        let shared = Arc::new(MonitorSharedState::default());

        let (signal_tx, signal_rx) = mpsc::sync_channel(COMMAND_CHANNEL_CAPACITY);
        let (snapshot_tx, snapshot_rx) = async_channel::bounded(SNAPSHOT_CHANNEL_CAPACITY);

        let worker_shared = Arc::clone(&shared);
        let sampler = ResourceSampler::new();

        let thread_handle = thread::Builder::new()
            .name("termoth-monitor".to_owned())
            .spawn(move || {
                run_monitor_loop(
                    sampler,
                    effective_interval,
                    worker_shared,
                    signal_rx,
                    snapshot_tx,
                );
            })?;

        Ok(Self {
            shared,
            signal_tx,
            snapshot_rx,
            poll_interval: effective_interval,
            thread_handle: Some(thread_handle),
        })
    }

    /// Replaces the tracked daemon PID and pane targets without blocking.
    ///
    /// Targets are canonically sorted, deduplicated by `pane_id`, and capped to
    /// [`crate::MAX_TRACKED_PANES`]. If the normalized target set changed, wakes the background
    /// worker to produce an updated snapshot (respecting the minimum sampling cooldown).
    pub fn update_targets(&self, daemon_pid: Option<u32>, targets: Vec<PaneTarget>) {
        let normalized = normalize_targets(targets);
        let changed = {
            let mut guard = self
                .shared
                .targets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.daemon_pid != daemon_pid || guard.targets != normalized {
                guard.daemon_pid = daemon_pid;
                guard.targets = normalized;
                guard.generation = guard.generation.wrapping_add(1);
                true
            } else {
                false
            }
        };
        if changed {
            let _ = self.signal_tx.try_send(MonitorSignal::TargetsUpdated);
        }
    }

    /// Requests an immediate off-schedule telemetry refresh without blocking.
    pub fn refresh_now(&self) {
        self.shared.refresh_requested.store(true, Ordering::Release);
        let _ = self.signal_tx.try_send(MonitorSignal::RefreshNow);
    }

    /// Signals the background monitor thread to terminate without blocking.
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Release);
        let _ = self.signal_tx.try_send(MonitorSignal::Stop);
    }

    /// Returns the bounded asynchronous receiver of [`SystemMonitorSnapshot`] updates.
    #[must_use]
    pub fn snapshots(&self) -> &async_channel::Receiver<SystemMonitorSnapshot> {
        &self.snapshot_rx
    }

    /// Attempts to receive the next queued [`SystemMonitorSnapshot`] without blocking.
    #[must_use]
    pub fn try_recv(&self) -> Option<SystemMonitorSnapshot> {
        self.snapshot_rx.try_recv().ok()
    }
}

impl Drop for MonitorService {
    fn drop(&mut self) {
        self.stop();
        // Detach without joining so dropping on the UI thread never blocks on an OS process scan.
        let _ = self.thread_handle.take();
    }
}

fn run_monitor_loop(
    mut sampler: ResourceSampler,
    poll_interval: Duration,
    shared: Arc<MonitorSharedState>,
    signal_rx: Receiver<MonitorSignal>,
    snapshot_tx: async_channel::Sender<SystemMonitorSnapshot>,
) {
    let mut last_generation = 0u64;
    let mut last_sample_finished: Option<Instant> = None;
    let mut next_sample_at: Option<Instant> = Some(Instant::now());

    loop {
        if shared.stopped.load(Ordering::Acquire) || snapshot_tx.is_closed() {
            break;
        }

        let now = Instant::now();
        let has_refresh_request = shared.refresh_requested.load(Ordering::Acquire);
        let current_generation = {
            let guard = shared
                .targets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.generation
        };
        let targets_changed = current_generation != last_generation;
        let scheduled_due = next_sample_at.is_some_and(|deadline| now >= deadline);
        let wants_sample = scheduled_due || has_refresh_request || targets_changed;

        let cooldown_remaining = last_sample_finished
            .and_then(|last| last.checked_add(MIN_POLL_INTERVAL))
            .map_or(Duration::ZERO, |earliest| {
                earliest.saturating_duration_since(now)
            });

        if wants_sample && cooldown_remaining.is_zero() {
            shared.refresh_requested.store(false, Ordering::Release);
            let (daemon_pid, targets) = {
                let guard = shared
                    .targets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                last_generation = guard.generation;
                (guard.daemon_pid, guard.targets.clone())
            };

            let snapshot = sampler.sample(daemon_pid, &targets);
            // Atomically evict the oldest buffered snapshot when full so lagging UI consumers
            // always observe fresh telemetry rather than stale backlog entries.
            if snapshot_tx.force_send(snapshot).is_err() {
                break;
            }

            let mut stop_seen = false;
            for _ in 0..COMMAND_CHANNEL_CAPACITY {
                match signal_rx.try_recv() {
                    Ok(MonitorSignal::Stop) | Err(TryRecvError::Disconnected) => {
                        stop_seen = true;
                        break;
                    }
                    Ok(MonitorSignal::TargetsUpdated | MonitorSignal::RefreshNow) => {}
                    Err(TryRecvError::Empty) => break,
                }
            }
            if stop_seen || shared.stopped.load(Ordering::Acquire) {
                break;
            }

            let finished_at = Instant::now();
            last_sample_finished = Some(finished_at);
            next_sample_at = finished_at.checked_add(poll_interval);
            continue;
        }

        let wait_duration = if wants_sample {
            cooldown_remaining
        } else {
            next_sample_at.map_or(poll_interval, |deadline| {
                deadline.saturating_duration_since(now)
            })
        };
        match signal_rx.recv_timeout(wait_duration) {
            Ok(MonitorSignal::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(MonitorSignal::TargetsUpdated | MonitorSignal::RefreshNow)
            | Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    use termoth_protocol::PaneId;

    use super::*;

    /// Its memory and CPU time are already those of its process.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_thread_is_not_listed_as_a_process() -> Result<(), Box<dyn std::error::Error>> {
        let (id_sender, id) = mpsc::channel();
        let (done, wait) = mpsc::channel::<()>();
        let thread = thread::spawn(move || {
            let _ = id_sender.send(std::fs::read_link("/proc/thread-self"));
            let _ = wait.recv();
        });
        let link = id.recv()??;
        let tid: u32 = link
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("no thread id")?
            .parse()?;
        let mut sampler = ResourceSampler::new();
        let records = sampler.processes.records(&mut sampler.system);
        drop(done);
        thread.join().map_err(|_| "thread panicked")?;

        assert!(
            records
                .iter()
                .any(|record| record.pid == std::process::id())
        );
        assert!(records.iter().all(|record| record.pid != tid));
        Ok(())
    }

    /// A child shell that execs must be renamed, and its parent, memory and CPU read.
    #[test]
    fn sampler_reads_a_child_under_load_and_renames_it_after_exec()
    -> Result<(), Box<dyn std::error::Error>> {
        // Without the line, `read` fails and the shell exits instead of starting the load.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "read go && exec /usr/bin/yes"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;

        let mut sampler = ResourceSampler::new();
        let targets = [PaneTarget {
            pane_id: PaneId(1),
            shell_pid: Some(child.id()),
        }];
        let mut pane = || sampler.sample(None, &targets).panes.into_iter().next();
        let before = pane().and_then(|pane| pane.foreground_process);
        stdin.write_all(b"go\n")?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut after = pane();
        while after.as_ref().is_none_or(|pane| {
            pane.foreground_process.as_deref() != Some("yes")
                || pane.cpu_percent <= 0.0
                // macOS can report no memory for a moment right after the exec.
                || pane.rss_bytes == 0
        }) && Instant::now() < deadline
        {
            thread::yield_now();
            after = pane();
        }
        let record = sampler
            .processes
            .records(&mut sampler.system)
            .into_iter()
            .find(|record| record.pid == child.id());
        child.kill()?;
        child.wait()?;

        // macOS `/bin/sh` is itself a launcher for another shell.
        assert!(
            before
                .as_deref()
                .is_some_and(termoth_protocol::is_shell_or_wrapper),
            "{before:?}"
        );
        let after = after.ok_or("no pane")?;
        assert_eq!(after.foreground_process.as_deref(), Some("yes"));
        assert!(after.cpu_percent > 0.0 && after.rss_bytes > 0, "{after:?}");
        assert_eq!(
            record.and_then(|record| record.parent_pid),
            Some(std::process::id())
        );
        // Older `claude` installs are a link to a file named by its version.
        #[cfg(target_os = "macos")]
        assert_eq!(
            termoth_pty::name_of_executable("/a/claude/versions/2.1.5".as_ref()).as_deref(),
            Some("claude")
        );
        Ok(())
    }
}
