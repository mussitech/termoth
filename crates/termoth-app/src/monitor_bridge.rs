use std::collections::HashMap;
use std::fmt;
use std::io;
use std::time::{Duration, Instant};

use termoth_monitor::{
    DEFAULT_POLL_INTERVAL, MAX_TRACKED_PANES, MonitorService, PaneResourceUsage, PaneTarget,
    SystemMonitorSnapshot,
};
use termoth_protocol::{PaneId, PanePidInfo};

/// Warning threshold percentage for CPU or RAM pressure coloring (`#d9b36a`).
pub const PRESSURE_WARNING_PERCENT: f32 = 75.0;

/// Critical threshold percentage for CPU or RAM pressure coloring (`#e0736b`).
pub const PRESSURE_CRITICAL_PERCENT: f32 = 90.0;

/// Visual pressure tier applied to footer telemetry pills and modal resource bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelemetrySeverity {
    /// Below warning threshold (`#8b918a` neutral / `#8fcf7d` bar).
    Normal,
    /// Above 75% (`#d9b36a` warm amber).
    Warning,
    /// Above 90% (`#e0736b` muted coral).
    Critical,
}

/// Classifies a single utilization percentage into a [`TelemetrySeverity`] tier.
///
/// Non-finite (`NaN`/`inf`) or negative values clamp safely to [`TelemetrySeverity::Normal`].
#[must_use]
pub fn classify_percent_severity(percent: f32) -> TelemetrySeverity {
    if !percent.is_finite() || percent <= PRESSURE_WARNING_PERCENT {
        TelemetrySeverity::Normal
    } else if percent > PRESSURE_CRITICAL_PERCENT {
        TelemetrySeverity::Critical
    } else {
        TelemetrySeverity::Warning
    }
}

/// Classifies combined host CPU and RAM utilization into the highest-severity tier.
#[must_use]
pub fn classify_pressure(cpu_percent: f32, memory_percent: f32) -> TelemetrySeverity {
    let cpu = if cpu_percent.is_finite() {
        cpu_percent
    } else {
        0.0
    };
    let mem = if memory_percent.is_finite() {
        memory_percent
    } else {
        0.0
    };
    classify_percent_severity(cpu.max(mem))
}

/// Pure in-memory UI mirror of the latest [`SystemMonitorSnapshot`] with O(1) per-pane lookups.
#[derive(Debug, Default, Clone)]
pub struct MonitorState {
    latest: Option<SystemMonitorSnapshot>,
    applied_at: Option<Instant>,
    by_pane: HashMap<PaneId, PaneResourceUsage>,
}

impl MonitorState {
    /// Applies a fresh [`SystemMonitorSnapshot`], rebuilding the bounded per-pane index.
    pub fn apply_snapshot(&mut self, mut snapshot: SystemMonitorSnapshot) {
        if snapshot.panes.len() > MAX_TRACKED_PANES {
            snapshot.panes.truncate(MAX_TRACKED_PANES);
        }
        self.by_pane.clear();
        self.by_pane.reserve(snapshot.panes.len());
        for usage in &snapshot.panes {
            self.by_pane.insert(usage.pane_id, usage.clone());
        }
        self.latest = Some(snapshot);
        self.applied_at = Some(Instant::now());
    }

    /// Time since the latest snapshot arrived, if one did.
    #[must_use]
    pub fn sample_age(&self) -> Option<Duration> {
        self.applied_at.map(|at| at.elapsed())
    }

    /// Returns the most recent telemetry snapshot, if at least one sample has arrived.
    #[must_use]
    pub const fn snapshot(&self) -> Option<&SystemMonitorSnapshot> {
        self.latest.as_ref()
    }

    /// Returns O(1) aggregated resource usage for `pane_id`, if tracked in the latest snapshot.
    #[must_use]
    pub fn pane_usage(&self, pane_id: PaneId) -> Option<&PaneResourceUsage> {
        self.by_pane.get(&pane_id)
    }

    /// Returns the sanitized foreground process name currently running in `pane_id`, if known.
    #[must_use]
    pub fn foreground_process(&self, pane_id: PaneId) -> Option<&str> {
        self.by_pane
            .get(&pane_id)
            .and_then(|usage| usage.foreground_process.as_deref())
    }

    /// Returns all tracked pane usages sorted deterministically by CPU% descending, then RSS
    /// descending, then `pane_id` ascending.
    #[must_use]
    pub fn sorted_panes(&self) -> Vec<&PaneResourceUsage> {
        let Some(snapshot) = self.latest.as_ref() else {
            return Vec::new();
        };
        let mut panes: Vec<&PaneResourceUsage> = snapshot.panes.iter().collect();
        panes.sort_by(|a, b| {
            let cpu_a = if a.cpu_percent.is_finite() {
                a.cpu_percent
            } else {
                0.0
            };
            let cpu_b = if b.cpu_percent.is_finite() {
                b.cpu_percent
            } else {
                0.0
            };
            cpu_b
                .total_cmp(&cpu_a)
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
                .then_with(|| a.pane_id.cmp(&b.pane_id))
        });
        panes
    }

    /// Returns the overall host pressure tier for the latest snapshot.
    #[must_use]
    pub fn host_severity(&self) -> TelemetrySeverity {
        let Some(snap) = self.latest.as_ref() else {
            return TelemetrySeverity::Normal;
        };
        classify_pressure(snap.host_cpu_percent, snap.host_memory_percent())
    }
}

/// Non-blocking bridge owning [`MonitorService`] off the GPUI UI thread.
pub struct MonitorBridge {
    service: MonitorService,
}

impl fmt::Debug for MonitorBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MonitorBridge")
            .field("service", &self.service)
            .finish()
    }
}

impl MonitorBridge {
    /// Spawns the background `termoth-monitor` sampler at the default 2-second cadence and returns
    /// the bounded asynchronous snapshot receiver for GPUI's foreground executor.
    pub fn start() -> io::Result<(Self, async_channel::Receiver<SystemMonitorSnapshot>)> {
        Self::start_with_interval(DEFAULT_POLL_INTERVAL)
    }

    /// Spawns the background `termoth-monitor` sampler with an explicit poll interval.
    pub fn start_with_interval(
        interval: Duration,
    ) -> io::Result<(Self, async_channel::Receiver<SystemMonitorSnapshot>)> {
        let service = MonitorService::spawn_with_interval(interval)?;
        let rx = service.snapshots().clone();
        Ok((Self { service }, rx))
    }

    /// Updates the tracked daemon PID and pane shell PIDs without blocking the UI thread.
    pub fn update_pane_pids(&self, daemon_pid: u32, panes: &[PanePidInfo]) {
        let targets: Vec<PaneTarget> = panes
            .iter()
            .take(MAX_TRACKED_PANES)
            .copied()
            .map(PaneTarget::from)
            .collect();
        self.service.update_targets(Some(daemon_pid), targets);
    }

    /// Clears tracked pane targets when disconnected from the daemon.
    pub fn clear_targets(&self) {
        self.service.update_targets(None, Vec::new());
    }

    /// Requests an immediate off-schedule telemetry refresh without blocking.
    pub fn refresh_now(&self) {
        self.service.refresh_now();
    }
}
