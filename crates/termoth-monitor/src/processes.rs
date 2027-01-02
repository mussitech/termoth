//! The process list behind a sample: parent, name, start time, CPU and memory of each process.

#[cfg(target_os = "macos")]
pub(crate) use macos::ProcessTable;
#[cfg(not(target_os = "macos"))]
pub(crate) use other::ProcessTable;

/// `sysinfo`'s process refresh reads every process's arguments and environment here
/// (`KERN_PROCARGS2`), so macOS has its own.
#[cfg(target_os = "macos")]
mod macos {
    use std::collections::HashMap;
    use std::time::Instant;

    use sysinfo::System;
    use termoth_pty::{executable_name, process_ids, process_name, process_path, process_usage};

    use crate::ProcessRecord;

    /// What is kept of a process from one sample to the next.
    struct Seen {
        started_at_us: u64,
        /// Kept through `exec`, as on the other systems.
        first_name: String,
        /// `None` when it could not be read.
        cpu_time_ns: Option<u64>,
        /// As read in that sample: `0` when it could not be.
        rss_bytes: u64,
        read_at: Instant,
    }

    pub(crate) struct ProcessTable {
        seen: HashMap<u32, Seen>,
    }

    impl ProcessTable {
        pub(crate) fn new() -> Self {
            Self {
                seen: HashMap::new(),
            }
        }

        pub(crate) fn records(&mut self, _system: &mut System) -> Vec<ProcessRecord> {
            let pids = process_ids();
            let mut seen = HashMap::with_capacity(pids.len());
            let mut records = Vec::with_capacity(pids.len());
            for pid in pids {
                let usage = process_usage(pid);
                // Gone, most likely: with no record, a pane that starts with it counts as unknown.
                if usage.is_none() && process_path(pid).is_none() {
                    continue;
                }
                let read_at = Instant::now();
                // A refused CPU time reads as `0`.
                let cpu_time_ns = usage
                    .map(|usage| usage.cpu_time_ns)
                    .filter(|time| *time > 0);
                // Another start time means the id now names another process. A failed reading
                // does not: what is known of it stays.
                let new_start = usage.and_then(|usage| usage.started_at_us);
                let last = self
                    .seen
                    .remove(&pid)
                    .filter(|last| new_start.is_none_or(|start| start == last.started_at_us));
                let started_at_us = new_start
                    .or_else(|| last.as_ref().map(|last| last.started_at_us))
                    .unwrap_or(0);
                let cpu_percent = last
                    .as_ref()
                    .and_then(|last| {
                        let used = cpu_time_ns?.saturating_sub(last.cpu_time_ns?);
                        let elapsed = read_at.duration_since(last.read_at).as_nanos();
                        (elapsed > 0).then_some((used as f64 / elapsed as f64 * 100.0) as f32)
                    })
                    .unwrap_or(0.0);
                // A reading that failed for a moment shows the one before, never older: what
                // cannot be read any more reads `0`.
                let rss_bytes = usage.map_or(0, |usage| usage.rss_bytes);
                let shown_rss = match &last {
                    Some(last) if rss_bytes == 0 => last.rss_bytes,
                    _ => rss_bytes,
                };
                let first_name = match last {
                    Some(last) => last.first_name,
                    None => {
                        let Some(name) = process_name(pid) else {
                            continue;
                        };
                        name
                    }
                };
                records.push(ProcessRecord {
                    pid,
                    parent_pid: usage.and_then(|usage| usage.parent_pid),
                    name: first_name.clone(),
                    start_time: started_at_us / 1_000_000,
                    cpu_percent,
                    rss_bytes: shown_rss,
                });
                seen.insert(
                    pid,
                    Seen {
                        started_at_us,
                        first_name,
                        cpu_time_ns,
                        rss_bytes,
                        read_at,
                    },
                );
            }
            self.seen = seen;
            records
        }

        /// The name of `pid` now.
        pub(crate) fn current_name(&self, _system: &System, pid: u32) -> Option<String> {
            executable_name(pid)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod other {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, ThreadKind};

    use crate::ProcessRecord;

    /// `sysinfo` holds the processes itself, and reads arguments and environment only when asked.
    pub(crate) struct ProcessTable;

    impl ProcessTable {
        pub(crate) fn new() -> Self {
            Self
        }

        pub(crate) fn records(&mut self, system: &mut System) -> Vec<ProcessRecord> {
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                ProcessRefreshKind::new().with_cpu().with_memory(),
            );
            system
                .processes()
                .iter()
                // Linux lists each thread as a child of its process, with the memory of the whole
                // process and CPU time that the process total already has.
                .filter(|(_, process)| process.thread_kind() != Some(ThreadKind::Userland))
                .map(|(pid, process)| {
                    let pid = pid.as_u32();
                    let name = process.name().to_string_lossy().into_owned();
                    // `sysinfo` gives the `comm`.
                    #[cfg(target_os = "linux")]
                    let name =
                        termoth_pty::process_label_for(pid, Some(name.clone())).unwrap_or(name);
                    ProcessRecord {
                        pid,
                        parent_pid: process.parent().map(Pid::as_u32),
                        name,
                        start_time: process.start_time(),
                        cpu_percent: process.cpu_usage(),
                        rss_bytes: process.memory(),
                    }
                })
                .collect()
        }

        /// The name of `pid` now. `sysinfo` sets a name when it first sees a pid and keeps it
        /// through `exec`.
        #[cfg(target_os = "linux")]
        pub(crate) fn current_name(&self, _system: &System, pid: u32) -> Option<String> {
            termoth_pty::process_label(pid)
        }

        /// Windows has no `exec`: a process keeps its image for life.
        #[cfg(not(target_os = "linux"))]
        pub(crate) fn current_name(&self, _system: &System, _pid: u32) -> Option<String> {
            None
        }
    }
}
