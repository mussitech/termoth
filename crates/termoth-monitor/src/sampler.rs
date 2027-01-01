use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sysinfo::{
    CpuRefreshKind, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System,
    UpdateKind,
};
use termoth_pty::process_lineage_reader;

use crate::aggregate::{
    ProcessRecord, aggregate_with_current_names, normalize_targets, sanitize_percent,
};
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

/// Reusable cross-platform resource sampler backed by a single [`sysinfo::System`] instance.
///
/// Refreshes strictly CPU usage, host RAM totals, and per-process CPU/RSS/name/parent metadata.
/// Command-line arguments (`cmd`) and environment variables (`environ`) are never queried so
/// secrets passed to other host processes are never read.
pub struct ResourceSampler {
    system: System,
    app_pid: u32,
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
            app_pid,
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
        let mut refresh = ProcessRefreshKind::new().with_cpu().with_memory();
        // See `current_name`. sysinfo reads this path on every refresh and only keeps it, except where
        // macOS refuses a process's arguments: there keeping it costs one more `proc_pidpath` call.
        if cfg!(target_os = "macos") {
            refresh = refresh.with_exe(UpdateKind::Always);
        }
        self.system
            .refresh_processes_specifics(ProcessesToUpdate::All, refresh);

        let processes = self.system.processes();
        let mut records = Vec::with_capacity(processes.len());
        for (pid, process) in processes {
            records.push(ProcessRecord {
                pid: pid.as_u32(),
                parent_pid: process.parent().map(Pid::as_u32),
                name: process.name().to_string_lossy().into_owned(),
                start_time: process.start_time(),
                cpu_percent: process.cpu_usage(),
                rss_bytes: process.memory(),
            });
        }

        let lineage = process_lineage_reader();
        let aggregated = aggregate_with_current_names(
            &records,
            self.app_pid,
            daemon_pid,
            targets,
            |pid| self.current_name(pid),
            |pid| lineage(pid).map(|process| process.started_at_ms),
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

    /// The name of `pid` now. `sysinfo` sets a name when it first sees a pid and keeps it through
    /// `exec`. Both sources here name a symlink by the path given to `exec`, not by its target.
    #[cfg(target_os = "macos")]
    fn current_name(&self, pid: u32) -> Option<String> {
        let exe = self.system.process(Pid::from_u32(pid))?.exe()?;
        Some(exe.file_name()?.to_string_lossy().into_owned())
    }

    #[cfg(target_os = "linux")]
    fn current_name(&self, pid: u32) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()
    }

    /// Windows has no `exec`: a process keeps its image for life.
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn current_name(&self, _pid: u32) -> Option<String> {
        None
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
