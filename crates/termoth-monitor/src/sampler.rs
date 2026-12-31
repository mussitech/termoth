use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sysinfo::{
    CpuRefreshKind, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System,
};

use crate::aggregate::{ProcessRecord, aggregate_process_tree, sanitize_percent};
use crate::{PaneTarget, SystemMonitorSnapshot};

/// Default polling interval for [`MonitorService`] background telemetry collection.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Minimum permitted polling interval to prevent accidental tight-loop CPU spin.
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(100);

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
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            ProcessRefreshKind::new().with_cpu().with_memory(),
        );

        let processes = self.system.processes();
        let mut records = Vec::with_capacity(processes.len());
        for (pid, process) in processes {
            records.push(ProcessRecord {
                pid: pid.as_u32(),
                parent_pid: process.parent().map(Pid::as_u32),
                name: process.name().to_string_lossy().into_owned(),
                cpu_percent: process.cpu_usage(),
                rss_bytes: process.memory(),
            });
        }

        let aggregated = aggregate_process_tree(&records, self.app_pid, daemon_pid, targets);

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

    /// Spawns a background monitor thread polling at `poll_interval` (clamped to >= 100 ms).
    pub fn spawn_with_interval(poll_interval: Duration) -> io::Result<Self> {
        let effective_interval = poll_interval.max(MIN_POLL_INTERVAL);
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
    /// If the target set changed, wakes the background worker to produce an updated snapshot.
    pub fn update_targets(&self, daemon_pid: Option<u32>, targets: Vec<PaneTarget>) {
        let changed = {
            let mut guard = self
                .shared
                .targets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.daemon_pid != daemon_pid || guard.targets != targets {
                guard.daemon_pid = daemon_pid;
                guard.targets = targets;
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
    let mut next_sample_at = Instant::now();

    loop {
        if shared.stopped.load(Ordering::Acquire) || snapshot_tx.is_closed() {
            break;
        }

        let now = Instant::now();
        let triggered_by_flag = shared.refresh_requested.swap(false, Ordering::AcqRel);
        let current_generation = {
            let guard = shared
                .targets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.generation
        };
        let targets_changed = current_generation != last_generation;

        if triggered_by_flag || targets_changed || now >= next_sample_at {
            let (daemon_pid, targets) = {
                let guard = shared
                    .targets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                last_generation = guard.generation;
                (guard.daemon_pid, guard.targets.clone())
            };

            let snapshot = sampler.sample(daemon_pid, &targets);
            match snapshot_tx.try_send(snapshot) {
                Ok(()) | Err(async_channel::TrySendError::Full(_)) => {}
                Err(async_channel::TrySendError::Closed(_)) => break,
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

            next_sample_at = Instant::now() + poll_interval;
            continue;
        }

        let wait_duration = next_sample_at.saturating_duration_since(now);
        match signal_rx.recv_timeout(wait_duration) {
            Ok(MonitorSignal::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(MonitorSignal::TargetsUpdated | MonitorSignal::RefreshNow)
            | Err(RecvTimeoutError::Timeout) => {}
        }
    }
}
