#![forbid(unsafe_code)]

//! Cross-platform real-time host CPU/RAM, Termoth process, and per-pane process-tree telemetry.
//!
//! Security and performance invariants:
//! - Pure-Rust (`#![forbid(unsafe_code)]`).
//! - Never queries process command lines (`argv`) or environment variables (`environ`) so secrets
//!   owned by unrelated host processes are never read.
//! - Subtree traversal is iterative with visited tracking, cross-pane deduplication, and strict
//!   node/depth bounds ([`MAX_SUBTREE_NODES`], [`MAX_TREE_DEPTH`]) so PID cycles cannot hang.

mod aggregate;
mod sampler;

use termoth_protocol::{PaneId, PanePidInfo};

use crate::aggregate::{sanitize_non_negative_f32, sanitize_percent};

pub use aggregate::{
    MAX_PROCESS_NAME_CHARS, MAX_SUBTREE_NODES, MAX_TRACKED_PANES, MAX_TREE_DEPTH, ProcessRecord,
    ProcessTreeAggregate, aggregate_process_tree, sanitize_process_name,
};
pub use sampler::{
    DEFAULT_POLL_INTERVAL, MonitorService, ResourceSampler, SNAPSHOT_CHANNEL_CAPACITY,
};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;
const TIB: u64 = 1024 * 1024 * 1024 * 1024;

/// Target daemon-managed pane tracked by the system monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaneTarget {
    pub pane_id: PaneId,
    pub shell_pid: Option<u32>,
}

impl From<PanePidInfo> for PaneTarget {
    fn from(info: PanePidInfo) -> Self {
        Self {
            pane_id: info.pane_id,
            shell_pid: info.shell_pid,
        }
    }
}

/// Aggregated CPU, resident memory, and foreground process telemetry for a single pane subtree.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneResourceUsage {
    pub pane_id: PaneId,
    pub shell_pid: Option<u32>,
    pub foreground_process: Option<String>,
    /// Start of the coding agent's process in this pane, in Unix milliseconds. `None` without an
    /// agent, or when the OS does not say.
    pub agent_started_at_ms: Option<u64>,
    /// A process of the tree may print what comes from another machine, container or session, or
    /// is unknown.
    pub shows_another_place: bool,
    pub process_count: usize,
    pub cpu_percent: f32,
    pub rss_bytes: u64,
}

/// Point-in-time host, Termoth core (`app` + `daemon`), and per-pane telemetry snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemMonitorSnapshot {
    pub host_cpu_percent: f32,
    pub host_memory_used_bytes: u64,
    pub host_memory_total_bytes: u64,
    pub cpu_core_count: usize,
    pub app_pid: u32,
    pub app_rss_bytes: u64,
    pub app_cpu_percent: f32,
    pub daemon_pid: Option<u32>,
    pub daemon_rss_bytes: u64,
    pub daemon_cpu_percent: f32,
    pub panes: Vec<PaneResourceUsage>,
}

impl SystemMonitorSnapshot {
    /// Returns combined resident memory (RSS) of the desktop app and daemon processes without
    /// double-counting when the daemon runs in-process (`daemon_pid == Some(app_pid)`).
    #[must_use]
    pub fn termoth_core_rss_bytes(&self) -> u64 {
        if self.daemon_pid == Some(self.app_pid) {
            self.app_rss_bytes
        } else {
            self.app_rss_bytes.saturating_add(self.daemon_rss_bytes)
        }
    }

    /// Returns combined resident memory (RSS) across all tracked pane process subtrees.
    #[must_use]
    pub fn panes_rss_bytes(&self) -> u64 {
        self.panes
            .iter()
            .fold(0u64, |acc, pane| acc.saturating_add(pane.rss_bytes))
    }

    /// Returns total resident memory (RSS) across Termoth core processes and all tracked panes.
    #[must_use]
    pub fn total_termoth_rss_bytes(&self) -> u64 {
        self.termoth_core_rss_bytes()
            .saturating_add(self.panes_rss_bytes())
    }

    /// Returns host memory utilization as a finite percentage in `0.0..=100.0`.
    #[must_use]
    pub fn host_memory_percent(&self) -> f32 {
        if self.host_memory_total_bytes == 0 {
            return 0.0;
        }
        let pct =
            (self.host_memory_used_bytes as f64 / self.host_memory_total_bytes as f64) * 100.0;
        sanitize_percent(pct as f32, 100.0)
    }
}

/// Formats a byte count into a compact human-readable IEC label (e.g. `512K`, `114M`, `1.8G`).
#[must_use]
pub fn format_bytes_compact(bytes: u64) -> String {
    if bytes >= TIB {
        let tib = bytes as f64 / TIB as f64;
        if tib >= 100.0 {
            format!("{tib:.0}T")
        } else {
            format!("{tib:.1}T")
        }
    } else if bytes >= GIB {
        let gib = bytes as f64 / GIB as f64;
        if gib >= 999.95 {
            "1.0T".to_owned()
        } else if gib >= 100.0 {
            format!("{gib:.0}G")
        } else {
            format!("{gib:.1}G")
        }
    } else if bytes >= MIB {
        let mib = (bytes as f64 / MIB as f64).round() as u64;
        if mib >= 1024 {
            "1.0G".to_owned()
        } else {
            format!("{mib}M")
        }
    } else if bytes >= KIB {
        let kib = (bytes as f64 / KIB as f64).round() as u64;
        if kib >= 1024 {
            "1M".to_owned()
        } else {
            format!("{kib}K")
        }
    } else {
        format!("{bytes}B")
    }
}

/// Formats a CPU percentage into a compact integer percentage label (e.g. `12%`).
#[must_use]
pub fn format_cpu_compact(cpu: f32) -> String {
    let clamped = sanitize_non_negative_f32(cpu);
    let rounded = clamped.round() as u64;
    format!("{rounded}%")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_process_tree_extracts_foreground_and_sums_subtree() {
        let mib = 1024 * 1024;
        let records = vec![
            ProcessRecord {
                pid: 10,
                parent_pid: Some(1),
                name: "termoth-app".to_owned(),
                start_time: 0,
                cpu_percent: 4.5,
                rss_bytes: 120 * mib,
            },
            ProcessRecord {
                pid: 20,
                parent_pid: Some(1),
                name: "termothd".to_owned(),
                start_time: 0,
                cpu_percent: 1.5,
                rss_bytes: 30 * mib,
            },
            ProcessRecord {
                pid: 100,
                parent_pid: Some(20),
                name: "-zsh".to_owned(),
                start_time: 0,
                cpu_percent: 0.5,
                rss_bytes: 10 * mib,
            },
            ProcessRecord {
                pid: 101,
                parent_pid: Some(100),
                name: "node".to_owned(),
                start_time: 0,
                cpu_percent: 3.0,
                rss_bytes: 80 * mib,
            },
            ProcessRecord {
                pid: 102,
                parent_pid: Some(101),
                name: "claude".to_owned(),
                start_time: 0,
                cpu_percent: 12.5,
                rss_bytes: 200 * mib,
            },
            ProcessRecord {
                pid: 200,
                parent_pid: Some(20),
                name: "-bash".to_owned(),
                start_time: 0,
                cpu_percent: 0.25,
                rss_bytes: 8 * mib,
            },
        ];

        let targets = vec![
            PaneTarget {
                pane_id: PaneId(2),
                shell_pid: Some(200),
            },
            PaneTarget {
                pane_id: PaneId(1),
                shell_pid: Some(100),
            },
            // Duplicate shell PID must not double-count PaneId(1)'s subtree.
            PaneTarget {
                pane_id: PaneId(3),
                shell_pid: Some(100),
            },
        ];

        let agg = aggregate_process_tree(&records, 10, Some(20), &targets);
        assert_eq!(agg.app_rss_bytes, 120 * mib);
        assert_eq!(agg.daemon_rss_bytes, 30 * mib);
        assert_eq!(agg.panes.len(), 3);

        let Some(p1) = agg.panes.first() else {
            panic!("expected first pane");
        };
        assert_eq!(p1.pane_id, PaneId(1));
        assert_eq!(p1.foreground_process.as_deref(), Some("claude"));
        assert_eq!(p1.process_count, 3);
        assert_eq!(p1.rss_bytes, 290 * mib);
        assert!((p1.cpu_percent - 16.0).abs() < 0.01);

        let Some(p2) = agg.panes.get(1) else {
            panic!("expected second pane");
        };
        assert_eq!(p2.pane_id, PaneId(2));
        assert_eq!(p2.foreground_process.as_deref(), Some("bash"));
        assert_eq!(p2.process_count, 1);
        assert_eq!(p2.rss_bytes, 8 * mib);

        let Some(p3) = agg.panes.get(2) else {
            panic!("expected third pane");
        };
        assert_eq!(p3.pane_id, PaneId(3));
        assert_eq!(p3.process_count, 0);
        assert_eq!(p3.rss_bytes, 0);
    }

    #[test]
    fn agent_names_the_pane_over_what_it_spawns_until_it_exits() {
        let record = |pid: u32, parent: u32, name: &str| ProcessRecord {
            pid,
            parent_pid: Some(parent),
            name: name.to_owned(),
            start_time: 0,
            cpu_percent: 1.0,
            rss_bytes: 10,
        };
        let mut records = vec![
            record(100, 1, "-zsh"),
            record(101, 100, "node"),
            record(102, 101, "agy"),
            record(103, 102, "caffeinate"),
        ];
        let targets = [PaneTarget {
            pane_id: PaneId(1),
            shell_pid: Some(100),
        }];
        let pane = |records: &[ProcessRecord]| {
            aggregate_process_tree(records, 10, None, &targets)
                .panes
                .into_iter()
                .next()
                .map(|p| (p.foreground_process, p.process_count, p.rss_bytes))
        };
        let elsewhere = |records: &[ProcessRecord]| {
            let panes = aggregate_process_tree(records, 10, None, &targets).panes;
            panes.iter().any(|pane| pane.shows_another_place)
        };

        // Paths an `ssh` prints anywhere in the tree belong to another machine.
        assert!(!elsewhere(&records));
        records.push(record(104, 103, "ssh"));
        assert!(elsewhere(&records));
        records.pop();
        // `mosh` starts as `perl`, and the name first seen stays.
        let renamed = aggregate::aggregate_with_current_names(
            &records,
            10,
            None,
            &targets,
            |pid| (pid == 101).then(|| "mosh-client".to_owned()),
            |_| None,
        );
        assert!(renamed.panes.iter().any(|pane| pane.shows_another_place));
        // What lies below the deepest process looked at is unknown.
        let last = 100 + MAX_TREE_DEPTH as u32;
        let mut deep = vec![record(100, 1, "zsh")];
        deep.extend((101..=last).map(|pid| record(pid, pid - 1, "node")));
        assert!(!elsewhere(&deep));
        deep.push(record(last + 1, last, "node"));
        assert!(elsewhere(&deep));

        assert_eq!(pane(&records), Some((Some("agy".to_owned()), 4, 40)));
        records.truncate(1);
        assert_eq!(pane(&records), Some((Some("zsh".to_owned()), 1, 10)));
    }

    /// A child shell that execs must be renamed: `sysinfo` alone keeps the name `sh` for good.
    #[cfg(unix)]
    #[test]
    fn sampler_names_a_shell_after_what_it_execs() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("termoth-monitor-exec-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let agent = dir.join("agy");
        std::os::unix::fs::symlink("/bin/cat", &agent)?;
        // Dropping `stdin` ends the child on every path: first the shell, then the `cat` it becomes.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "read go; exec \"$0\""])
            .arg(&agent)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;

        let mut sampler = ResourceSampler::new();
        let targets = [PaneTarget {
            pane_id: PaneId(1),
            shell_pid: Some(child.id()),
        }];
        let mut name = || {
            sampler
                .sample(None, &targets)
                .panes
                .into_iter()
                .next()
                .and_then(|pane| pane.foreground_process)
        };
        let before = name();
        stdin.write_all(b"go\n")?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut after = name();
        while after.as_deref() != Some("agy") && Instant::now() < deadline {
            std::thread::yield_now();
            after = name();
        }
        drop(stdin);
        child.wait()?;
        std::fs::remove_dir_all(&dir)?;

        // macOS `/bin/sh` is itself a launcher for another shell.
        assert!(
            before
                .as_deref()
                .is_some_and(termoth_protocol::is_shell_or_wrapper),
            "{before:?}"
        );
        assert_eq!(after.as_deref(), Some("agy"));
        Ok(())
    }

    #[test]
    fn aggregate_process_tree_is_immune_to_pid_cycles_and_control_chars() {
        assert_eq!(sanitize_process_name("\x1b-zsh").as_deref(), Some("zsh"));
        assert_eq!(
            sanitize_process_name("ag\u{202E}ent\u{200B}\u{2028}").as_deref(),
            Some("agent")
        );

        let records = vec![
            ProcessRecord {
                pid: 20,
                parent_pid: Some(301),
                name: "termothd".to_owned(),
                start_time: 0,
                cpu_percent: 1.0,
                rss_bytes: 5000,
            },
            ProcessRecord {
                pid: 300,
                parent_pid: Some(302),
                name: "\x1b-zsh".to_owned(),
                start_time: 0,
                cpu_percent: 1.0,
                rss_bytes: 1000,
            },
            ProcessRecord {
                pid: 301,
                parent_pid: Some(300),
                name: "worker\x00\x1b\n".to_owned(),
                start_time: 0,
                cpu_percent: 2.0,
                rss_bytes: 2000,
            },
            ProcessRecord {
                pid: 302,
                parent_pid: Some(301),
                name: "ag\u{202E}ent\u{200B}\u{2028}\t\x07".to_owned(),
                start_time: 0,
                cpu_percent: 3.0,
                rss_bytes: 3000,
            },
        ];

        let targets = vec![
            PaneTarget {
                pane_id: PaneId(9),
                shell_pid: Some(300),
            },
            // Recycled root_pid colliding with daemon_pid must be excluded from pane aggregation.
            PaneTarget {
                pane_id: PaneId(10),
                shell_pid: Some(20),
            },
        ];

        let agg = aggregate_process_tree(&records, 10, Some(20), &targets);
        let Some(pane) = agg.panes.first() else {
            panic!("expected pane entry");
        };
        // Cycle 300 -> 301 -> 302 -> 300 terminates cleanly and never absorbs daemon_pid (20).
        assert_eq!(pane.pane_id, PaneId(9));
        assert_eq!(pane.process_count, 3);
        assert_eq!(pane.rss_bytes, 6000);
        assert_eq!(pane.foreground_process.as_deref(), Some("agent"));

        let Some(colliding) = agg.panes.get(1) else {
            panic!("expected colliding pane entry");
        };
        assert_eq!(colliding.pane_id, PaneId(10));
        assert_eq!(colliding.process_count, 0);
        assert_eq!(colliding.rss_bytes, 0);
        assert_eq!(colliding.foreground_process, None);

        // In-process embedded daemon (daemon_pid == Some(app_pid)) never double-counts RSS/CPU.
        let embedded = aggregate_process_tree(&records, 20, Some(20), &[]);
        assert_eq!(embedded.app_rss_bytes, 5000);
        assert_eq!(embedded.daemon_rss_bytes, 0);
        assert_eq!(embedded.daemon_cpu_percent, 0.0);

        // Tracked pane list is strictly bounded to MAX_TRACKED_PANES.
        let excess_targets: Vec<PaneTarget> = (0..(MAX_TRACKED_PANES + 16) as u64)
            .map(|id| PaneTarget {
                pane_id: PaneId(id),
                shell_pid: None,
            })
            .collect();
        let bounded = aggregate_process_tree(&records, 10, Some(20), &excess_targets);
        assert_eq!(bounded.panes.len(), MAX_TRACKED_PANES);
    }

    #[test]
    fn live_resource_sampler_returns_finite_metrics_and_app_rss() {
        let mut sampler = ResourceSampler::new();
        let snap = sampler.sample(None, &[]);

        assert_eq!(snap.app_pid, std::process::id());
        assert!(snap.app_rss_bytes > 0);
        assert!(snap.host_memory_total_bytes > 0);
        assert!(snap.host_cpu_percent.is_finite());
        assert!((0.0..=100.0).contains(&snap.host_cpu_percent));
        assert!(snap.host_memory_percent().is_finite());
        assert!((0.0..=100.0).contains(&snap.host_memory_percent()));
        assert!(snap.app_cpu_percent.is_finite() && snap.app_cpu_percent >= 0.0);
        assert_eq!(snap.termoth_core_rss_bytes(), snap.app_rss_bytes);
        assert_eq!(snap.total_termoth_rss_bytes(), snap.app_rss_bytes);
    }
}
