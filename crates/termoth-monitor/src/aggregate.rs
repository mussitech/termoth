use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};

use crate::{PaneResourceUsage, PaneTarget};

/// Hard cap on nodes visited per pane process subtree to bound CPU/memory on pathological trees.
pub const MAX_SUBTREE_NODES: usize = 1024;

/// Hard cap on traversal depth per pane process subtree.
pub const MAX_TREE_DEPTH: usize = 64;

/// Maximum number of Unicode scalar values retained in a sanitized process display name.
pub const MAX_PROCESS_NAME_CHARS: usize = 64;

/// Lightweight OS process record consumed by [`aggregate_process_tree`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRecord {
    pub pid: u32,
    pub parent_pid: Option<u32>,
    pub name: String,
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

/// Strips a leading login-shell `-` prefix, removes control characters, trims surrounding
/// whitespace, and caps length to [`MAX_PROCESS_NAME_CHARS`] Unicode scalar values.
#[must_use]
pub fn sanitize_process_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_login_prefix = trimmed.strip_prefix('-').unwrap_or(trimmed);
    let mut cleaned = String::new();
    let mut char_count = 0usize;
    for ch in without_login_prefix.chars() {
        if ch.is_control() {
            continue;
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

/// Returns `true` if `sanitized_name` identifies a generic shell or terminal wrapper rather than
/// a user-facing foreground command.
#[must_use]
pub(crate) fn is_shell_or_wrapper(sanitized_name: &str) -> bool {
    let lower = sanitized_name.to_ascii_lowercase();
    let base = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(
        base,
        "zsh"
            | "bash"
            | "sh"
            | "dash"
            | "fish"
            | "nu"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "login"
            | "conhost"
            | "openconsole"
            | "script"
    )
}

#[must_use]
pub(crate) fn sanitize_non_negative_f32(value: f32) -> f32 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

#[must_use]
pub(crate) fn sanitize_percent(value: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, max)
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
    let (daemon_rss_bytes, daemon_cpu_percent) = daemon_pid.map_or((0, 0.0), lookup_single);

    // Traverse targets in deterministic `pane_id` order so duplicate-PID deduplication is
    // independent of caller slice ordering.
    let mut ordered_targets: Vec<PaneTarget> = targets.to_vec();
    ordered_targets.sort_by_key(|target| target.pane_id);

    let mut claimed_pids: HashSet<u32> = HashSet::new();
    let mut panes: Vec<PaneResourceUsage> = Vec::with_capacity(ordered_targets.len());

    for target in ordered_targets {
        let mut process_count = 0usize;
        let mut rss_bytes = 0u64;
        let mut cpu_percent = 0.0f32;
        let mut root_name: Option<String> = None;
        let mut best_foreground: Option<(usize, u64, u32, String)> = None;

        if let Some(root_pid) = target.shell_pid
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
                cpu_percent = sanitize_non_negative_f32(
                    cpu_percent + sanitize_non_negative_f32(rec.cpu_percent),
                );

                if let Some(name) = sanitize_process_name(&rec.name) {
                    if depth == 0 && root_name.is_none() {
                        root_name = Some(name.clone());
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

                if depth < MAX_TREE_DEPTH
                    && enqueued_nodes < MAX_SUBTREE_NODES
                    && let Some(children) = children_by_parent.get(&pid)
                {
                    for &child_pid in children {
                        if enqueued_nodes >= MAX_SUBTREE_NODES {
                            break;
                        }
                        if child_pid == app_pid || Some(child_pid) == daemon_pid {
                            continue;
                        }
                        if claimed_pids.insert(child_pid) {
                            enqueued_nodes += 1;
                            queue.push_back((child_pid, depth + 1));
                        }
                    }
                }
            }
        }

        let foreground_process = best_foreground.map(|(_, _, _, name)| name).or(root_name);

        panes.push(PaneResourceUsage {
            pane_id: target.pane_id,
            shell_pid: target.shell_pid,
            foreground_process,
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
