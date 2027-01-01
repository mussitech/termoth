use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};

use termoth_protocol::{CodingAgent, is_shell_or_wrapper, shows_another_place};

use crate::{PaneResourceUsage, PaneTarget};

/// Hard cap on nodes visited per pane process subtree to bound CPU/memory on pathological trees.
pub const MAX_SUBTREE_NODES: usize = 1024;

/// Hard cap on traversal depth per pane process subtree.
pub const MAX_TREE_DEPTH: usize = 64;

/// Maximum number of Unicode scalar values retained in a sanitized process display name.
pub const MAX_PROCESS_NAME_CHARS: usize = 64;

/// Hard cap on tracked panes accepted per aggregation or target update.
pub const MAX_TRACKED_PANES: usize = 256;

/// Upper saturation bound on aggregated CPU percentage to keep display values finite and bounded.
pub(crate) const MAX_CPU_PERCENT: f64 = 99_999.0;

/// Lightweight OS process record consumed by [`aggregate_process_tree`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRecord {
    pub pid: u32,
    pub parent_pid: Option<u32>,
    pub name: String,
    /// Start of the process in seconds since the Unix epoch, `0` when unknown.
    pub start_time: u64,
    pub cpu_percent: f32,
    pub rss_bytes: u64,
}

/// Result of aggregating process-tree telemetry across the app, daemon, and tracked panes.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessTreeAggregate {
    pub app_rss_bytes: u64,
    pub app_cpu_percent: f32,
    pub daemon_rss_bytes: u64,
    pub daemon_cpu_percent: f32,
    pub panes: Vec<PaneResourceUsage>,
}

#[must_use]
fn is_forbidden_process_name_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// Removes control, Unicode Bidi, invisible/format, and line/paragraph separator characters,
/// trims surrounding whitespace, strips a leading login-shell `-` prefix, and caps length to
/// [`MAX_PROCESS_NAME_CHARS`] Unicode scalar values.
#[must_use]
pub fn sanitize_process_name(raw: &str) -> Option<String> {
    let mut cleaned = String::new();
    let mut char_count = 0usize;
    let mut started = false;

    for ch in raw.chars() {
        if is_forbidden_process_name_char(ch) {
            continue;
        }
        if !started {
            if ch.is_whitespace() {
                continue;
            }
            started = true;
            if ch == '-' {
                continue;
            }
        }
        if char_count == 0 && ch.is_whitespace() {
            continue;
        }
        if char_count >= MAX_PROCESS_NAME_CHARS {
            break;
        }
        cleaned.push(ch);
        char_count += 1;
    }

    let trimmed_len = cleaned.trim_end().len();
    cleaned.truncate(trimmed_len);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Sorts targets by `pane_id`, deduplicates by `pane_id` (preferring entries with a PID), and
/// truncates to [`MAX_TRACKED_PANES`].
#[must_use]
pub(crate) fn normalize_targets(mut targets: Vec<PaneTarget>) -> Vec<PaneTarget> {
    targets.sort_by_key(|target| (target.pane_id, target.shell_pid.is_none(), target.shell_pid));
    targets.dedup_by_key(|target| target.pane_id);
    targets.truncate(MAX_TRACKED_PANES);
    targets
}

#[must_use]
pub(crate) fn sanitize_non_negative_f32(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.min(MAX_CPU_PERCENT as f32)
    } else {
        0.0
    }
}

#[must_use]
pub(crate) fn sanitize_percent(value: f32, max: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.min(max)
    } else {
        0.0
    }
}

/// Aggregates app, daemon, and per-pane subtree resource usage from a flat slice of
/// [`ProcessRecord`]s.
///
/// Builds the parent-to-children adjacency map in O(P) time and walks each pane's `shell_pid`
/// subtree iteratively (BFS) with visited tracking, cross-pane deduplication, and strict node
/// ([`MAX_SUBTREE_NODES`]) and depth ([`MAX_TREE_DEPTH`]) bounds so PID cycles or hostile process
/// graphs can never loop indefinitely.
///
/// Returned `panes` are sorted by `rss_bytes` descending, tie-breaking by `pane_id` ascending.
#[must_use]
pub fn aggregate_process_tree(
    records: &[ProcessRecord],
    app_pid: u32,
    daemon_pid: Option<u32>,
    targets: &[PaneTarget],
) -> ProcessTreeAggregate {
    aggregate_with_current_names(records, app_pid, daemon_pid, targets, |_| None, |_| None)
}

/// [`aggregate_process_tree`] for records whose names may be stale: a process keeps the name it was
/// first seen with, even after `exec`. `current_name` is asked only inside pane trees. It names the
/// pane in place of a shell or a wrapper, and when only it is a coding agent's (a version manager's
/// shim that ran `exec`); for `shows_another_place` either name counts.
/// `started_at_ms` is asked only about the process of each pane's agent: the `start_time` of a
/// record is in whole seconds, too coarse to tell what was said before it from what it said.
pub(crate) fn aggregate_with_current_names(
    records: &[ProcessRecord],
    app_pid: u32,
    daemon_pid: Option<u32>,
    targets: &[PaneTarget],
    current_name: impl Fn(u32) -> Option<String>,
    mut started_at_ms: impl FnMut(u32) -> Option<u64>,
) -> ProcessTreeAggregate {
    let mut by_pid: HashMap<u32, usize> = HashMap::with_capacity(records.len());
    let mut children_by_parent: HashMap<u32, Vec<u32>> = HashMap::new();

    for (idx, rec) in records.iter().enumerate() {
        match by_pid.entry(rec.pid) {
            Entry::Occupied(_) => continue,
            Entry::Vacant(slot) => {
                slot.insert(idx);
            }
        }
        if let Some(parent_pid) = rec.parent_pid
            && parent_pid != rec.pid
        {
            children_by_parent
                .entry(parent_pid)
                .or_default()
                .push(rec.pid);
        }
    }

    let lookup_single = |pid: u32| -> (u64, f32) {
        by_pid
            .get(&pid)
            .and_then(|&idx| records.get(idx))
            .map_or((0, 0.0), |rec| {
                (rec.rss_bytes, sanitize_non_negative_f32(rec.cpu_percent))
            })
    };

    let (app_rss_bytes, app_cpu_percent) = lookup_single(app_pid);
    // Avoid double-counting app metrics when running an in-process embedded daemon.
    let (daemon_rss_bytes, daemon_cpu_percent) = match daemon_pid {
        Some(pid) if pid != app_pid => lookup_single(pid),
        _ => (0, 0.0),
    };

    // Normalize targets (sort + dedup + cap) so deduplication and bounds are deterministic.
    let ordered_targets = normalize_targets(targets.to_vec());

    let mut claimed_pids: HashSet<u32> = HashSet::new();
    let mut panes: Vec<PaneResourceUsage> = Vec::with_capacity(ordered_targets.len());

    for target in ordered_targets {
        let mut process_count = 0usize;
        let mut rss_bytes = 0u64;
        let mut cpu_percent_sum = 0.0f64;
        let mut elsewhere = false;
        let mut root_name: Option<String> = None;
        let mut best_foreground: Option<(usize, u64, u32, String)> = None;
        // The agent nearest the shell names the pane, whatever it spawns below itself.
        // Among equals the one started last wins: memory changes between samples.
        let mut nearest_agent: Option<(usize, u64, u32, String)> = None;

        if let Some(root_pid) = target.shell_pid
            && root_pid != app_pid
            && Some(root_pid) != daemon_pid
            && by_pid.contains_key(&root_pid)
            && claimed_pids.insert(root_pid)
        {
            let mut enqueued_nodes = 1usize;
            let mut queue: VecDeque<(u32, usize)> = VecDeque::new();
            queue.push_back((root_pid, 0));

            while let Some((pid, depth)) = queue.pop_front() {
                let Some(&rec_idx) = by_pid.get(&pid) else {
                    continue;
                };
                let Some(rec) = records.get(rec_idx) else {
                    continue;
                };

                process_count += 1;
                rss_bytes = rss_bytes.saturating_add(rec.rss_bytes);
                if rec.cpu_percent.is_finite() && rec.cpu_percent > 0.0 {
                    cpu_percent_sum =
                        (cpu_percent_sum + f64::from(rec.cpu_percent)).min(MAX_CPU_PERCENT);
                }

                let first_name = sanitize_process_name(&rec.name);
                let current = current_name(pid).and_then(|current| sanitize_process_name(&current));
                elsewhere |= first_name.as_deref().is_none_or(shows_another_place)
                    || current.as_deref().is_some_and(shows_another_place);
                let name = first_name.map(|name| match current {
                    Some(current)
                        if is_shell_or_wrapper(&name)
                            || (CodingAgent::from_process_name(&name).is_none()
                                && CodingAgent::from_process_name(&current).is_some()) =>
                    {
                        current
                    }
                    _ => name,
                });
                if let Some(name) = name {
                    if depth == 0 && root_name.is_none() {
                        root_name = Some(name.clone());
                    }
                    if CodingAgent::from_process_name(&name).is_some() {
                        let rank = (Reverse(depth), rec.start_time, rec.pid);
                        if nearest_agent
                            .as_ref()
                            .is_none_or(|(d, start, pid, _)| rank > (Reverse(*d), *start, *pid))
                        {
                            nearest_agent = Some((depth, rec.start_time, rec.pid, name.clone()));
                        }
                    }
                    if !is_shell_or_wrapper(&name) {
                        let rank = (depth, rec.rss_bytes, rec.pid);
                        let should_replace = best_foreground.as_ref().is_none_or(
                            |(best_depth, best_rss, best_pid, _)| {
                                rank > (*best_depth, *best_rss, *best_pid)
                            },
                        );
                        if should_replace {
                            best_foreground = Some((depth, rec.rss_bytes, rec.pid, name));
                        }
                    }
                }

                if let Some(children) = children_by_parent.get(&pid) {
                    for &child_pid in children {
                        if child_pid == app_pid || Some(child_pid) == daemon_pid {
                            continue;
                        }
                        if depth >= MAX_TREE_DEPTH || enqueued_nodes >= MAX_SUBTREE_NODES {
                            // Those left out are unknown.
                            elsewhere = true;
                            break;
                        }
                        if claimed_pids.insert(child_pid) {
                            enqueued_nodes += 1;
                            queue.push_back((child_pid, depth + 1));
                        }
                    }
                }
            }
        }

        let agent_started_at_ms = nearest_agent
            .as_ref()
            .and_then(|(_, _, pid, _)| started_at_ms(*pid));
        let foreground_process = nearest_agent
            .map(|(_, _, _, name)| name)
            .or_else(|| best_foreground.map(|(_, _, _, name)| name))
            .or(root_name);
        let cpu_percent = cpu_percent_sum.clamp(0.0, MAX_CPU_PERCENT) as f32;

        panes.push(PaneResourceUsage {
            pane_id: target.pane_id,
            shell_pid: target.shell_pid,
            foreground_process,
            agent_started_at_ms,
            shows_another_place: elsewhere,
            process_count,
            cpu_percent,
            rss_bytes,
        });
    }

    panes.sort_by(|a, b| {
        b.rss_bytes
            .cmp(&a.rss_bytes)
            .then_with(|| a.pane_id.cmp(&b.pane_id))
    });

    ProcessTreeAggregate {
        app_rss_bytes,
        app_cpu_percent,
        daemon_rss_bytes,
        daemon_cpu_percent,
        panes,
    }
}
