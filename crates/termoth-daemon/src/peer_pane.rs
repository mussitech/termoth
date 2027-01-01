//! Which pane each `mthop` session runs in, found by walking up from its process.

use std::collections::{HashMap, HashSet};

use termoth_adapters::MthopSession;
use termoth_protocol::{
    MAX_MTHOP_PEERS, MthopPeerLocated, MthopPeerLocation, MthopPeerSummary, PaneId, PanePidInfo,
};
use termoth_pty::{ProcessLineage, process_lineage};

const MAX_ANCESTORS: usize = 32;
/// Start times and the bus clock are read differently and differ by up to about a second.
const CLOCK_TOLERANCE_MS: u64 = 2_000;

pub(crate) fn locate_peers(
    peers: Vec<MthopPeerSummary>,
    sessions: &[MthopSession],
    panes: &[PanePidInfo],
) -> Vec<MthopPeerLocated> {
    // A pid two panes claim belongs to neither for sure.
    let mut shells: HashMap<u32, Option<PaneId>> = HashMap::new();
    for pane in panes {
        if let Some(pid) = pane.shell_pid {
            shells
                .entry(pid)
                .and_modify(|claim| *claim = None)
                .or_insert(Some(pane.pane_id));
        }
    }
    let daemon_pid = std::process::id();
    peers
        .into_iter()
        .zip(sessions)
        .take(MAX_MTHOP_PEERS)
        .map(|(peer, session)| {
            let location = match session.pid {
                None => MthopPeerLocation::Closed,
                Some(pid) => pane_of(
                    pid,
                    peer.last_used_at_ms,
                    &shells,
                    daemon_pid,
                    process_lineage,
                )
                .map_or(MthopPeerLocation::Outside, MthopPeerLocation::InPane),
            };
            MthopPeerLocated {
                key: session.key,
                peer,
                location,
            }
        })
        .collect()
}

/// The pane whose shell is `pid` or one of its ancestors. A process id is reused once its owner
/// exits, so every step must prove itself: the session's process started before the bus last used
/// it, each parent started no later than its child, and the shell is this daemon's own child.
fn pane_of(
    pid: u32,
    used_at_ms: u64,
    shells: &HashMap<u32, Option<PaneId>>,
    daemon_pid: u32,
    lineage: impl Fn(u32) -> Option<ProcessLineage>,
) -> Option<PaneId> {
    let mut current = pid;
    let mut info = lineage(pid)?;
    if info.started_at_ms > used_at_ms.saturating_add(CLOCK_TOLERANCE_MS) {
        return None;
    }
    let mut seen = HashSet::new();
    while seen.len() < MAX_ANCESTORS && seen.insert(current) {
        if let Some(&claim) = shells.get(&current) {
            return claim.filter(|_| info.parent_pid == daemon_pid);
        }
        if info.parent_pid <= 1 {
            return None;
        }
        let parent = lineage(info.parent_pid)?;
        if parent.started_at_ms > info.started_at_ms {
            return None;
        }
        current = info.parent_pid;
        info = parent;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reused_pid_or_a_parent_cycle_never_names_a_pane() {
        const DAEMON: u32 = 10;
        let pane = PaneId(7);
        let shells = HashMap::from([(20, Some(pane))]);
        // `(pid, parent, started)` rows; the session is pid 30.
        let find = |rows: &[(u32, u32, u64)], used_at_ms| {
            pane_of(30, used_at_ms, &shells, DAEMON, |pid| {
                rows.iter()
                    .find(|row| row.0 == pid)
                    .map(|&(_, parent_pid, started_at_ms)| ProcessLineage {
                        parent_pid,
                        started_at_ms,
                    })
            })
        };
        let sound = [(30, 20, 5_000), (20, DAEMON, 4_000)];
        assert_eq!(find(&sound, 6_000), Some(pane));
        // The session's pid went to a process started after the bus last used the row.
        assert_eq!(find(&sound, 1_000), None);
        // The parent's pid went to a process younger than the child.
        assert_eq!(find(&[(30, 20, 5_000), (20, DAEMON, 5_001)], 6_000), None);
        // The pane shell's pid went to a process this daemon did not start.
        assert_eq!(find(&[(30, 20, 5_000), (20, 99, 4_000)], 6_000), None);
        assert_eq!(find(&[(30, 31, 5_000), (31, 30, 5_000)], 6_000), None);
    }
}
