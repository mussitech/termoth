//! Which pane each `mthop` session runs in, found by walking up from its process.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::Semaphore;

use termoth_adapters::MthopSession;
use termoth_protocol::{
    MAX_MTHOP_PEERS, MthopPeerLocated, MthopPeerLocation, MthopPeerSummary, PaneId, PanePidInfo,
};
use termoth_pty::{ProcessLineage, process_exists, process_lineage_reader};

use crate::approval_policy::Caller;
use crate::control_plane::MAX_BLOCKING_IO_CONCURRENCY;

const MAX_ANCESTORS: usize = 32;
/// Start times and the bus clock are read differently and differ by up to about a second.
const CLOCK_TOLERANCE_MS: u64 = 2_000;
/// Processes read for one request; a session that needs more is `Outside`.
const MAX_LOOKUPS: usize = 1_024;

/// Finds the pane of each session, and remembers which process each session was first seen with.
#[derive(Debug)]
pub(crate) struct PeerLocator {
    /// Session key to the `(pid, start time)` first seen for it; one entry per bus row.
    first_seen: StdMutex<HashMap<u64, (u32, u64)>>,
    slots: Arc<Semaphore>,
}

impl PeerLocator {
    pub(crate) fn new() -> Self {
        Self {
            first_seen: StdMutex::new(HashMap::new()),
            slots: Arc::new(Semaphore::new(MAX_BLOCKING_IO_CONCURRENCY)),
        }
    }

    /// Reads processes off the async threads. `None` when that work could not run.
    pub(crate) async fn locate(
        self: &Arc<Self>,
        peers: Vec<MthopPeerSummary>,
        sessions: Vec<MthopSession>,
        panes: impl FnOnce() -> Vec<PanePidInfo>,
    ) -> Option<Vec<MthopPeerLocated>> {
        let permit = Arc::clone(&self.slots).acquire_owned().await.ok()?;
        let panes = panes();
        let locator = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let lineage = process_lineage_reader();
            locator.locate_blocking(peers, &sessions, &panes, std::process::id(), lineage)
        })
        .await
        .ok()
    }

    fn locate_blocking(
        &self,
        peers: Vec<MthopPeerSummary>,
        sessions: &[MthopSession],
        panes: &[PanePidInfo],
        daemon_pid: u32,
        read: impl Fn(u32) -> Option<ProcessLineage>,
    ) -> Vec<MthopPeerLocated> {
        let shells = shells_of(panes);
        // A launcher runs one session at a time, so a pid on two live rows is stale on one.
        let mut rows: HashMap<u32, usize> = HashMap::new();
        for pid in sessions.iter().filter_map(|session| session.pid) {
            *rows.entry(pid).or_default() += 1;
        }
        let mut cache: HashMap<u32, Option<ProcessLineage>> = HashMap::new();
        let mut lineage = |pid: u32| {
            if let Some(&known) = cache.get(&pid) {
                return known;
            }
            if cache.len() >= MAX_LOOKUPS {
                return None;
            }
            let found = read(pid);
            cache.insert(pid, found);
            found
        };
        let mut first_seen = self
            .first_seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // An empty list is also what an unreadable bus gives, so it forgets nothing.
        if !sessions.is_empty() {
            let keys: HashSet<u64> = sessions.iter().map(|session| session.key).collect();
            first_seen.retain(|key, _| keys.contains(key));
        }
        peers
            .into_iter()
            .zip(sessions)
            .take(MAX_MTHOP_PEERS)
            .map(|(peer, session)| {
                let location = match session.pid {
                    None => MthopPeerLocation::Closed,
                    Some(pid) => {
                        // shortcut: a rename changes the key and starts over; remember by a
                        // stable session id once the bus has one.
                        let same_process = lineage(pid).is_some_and(|info| {
                            let seen = first_seen
                                .entry(session.key)
                                .or_insert((pid, info.started_at_ms));
                            if seen.0 != pid {
                                *seen = (pid, info.started_at_ms);
                            }
                            // A clock step moves the start times Linux gives.
                            seen.1.abs_diff(info.started_at_ms) <= CLOCK_TOLERANCE_MS
                        });
                        Some(pid)
                            .filter(|pid| same_process && rows.get(pid) == Some(&1))
                            .and_then(|pid| {
                                pane_of(
                                    pid,
                                    peer.last_used_at_ms,
                                    &shells,
                                    daemon_pid,
                                    &mut lineage,
                                )
                            })
                            .map_or(MthopPeerLocation::Outside, MthopPeerLocation::InPane)
                    }
                };
                MthopPeerLocated {
                    key: session.key,
                    peer,
                    location,
                }
            })
            .collect()
    }
}

/// Where the process on the other end of a connection accepted at `connected_at_ms` stands. It
/// is outside every terminal only when its ancestry was read up to the top without meeting a
/// pane's shell.
pub(crate) fn caller_of(
    pid: Option<u32>,
    connected_at_ms: u64,
    panes: &[PanePidInfo],
    daemon_pid: u32,
) -> Caller {
    match pid {
        None => Caller::Unknown,
        // The app running its own daemon.
        Some(pid) if pid == daemon_pid => Caller::Outside,
        Some(pid) => ancestry(
            pid,
            connected_at_ms,
            &shells_of(panes),
            daemon_pid,
            process_lineage_reader(),
            process_exists,
        ),
    }
}

/// Each pane's shell. A pid two panes claim belongs to neither for sure.
fn shells_of(panes: &[PanePidInfo]) -> HashMap<u32, Option<PaneId>> {
    let mut shells: HashMap<u32, Option<PaneId>> = HashMap::new();
    for pane in panes {
        if let Some(pid) = pane.shell_pid {
            shells
                .entry(pid)
                .and_modify(|claim| *claim = None)
                .or_insert(Some(pane.pane_id));
        }
    }
    shells
}

/// The pane whose shell is `pid` or one of its ancestors. `pid` and `used_at_ms` are what the bus
/// declares; only the ancestry is read from the OS. The result may be used to focus a pane; it
/// never proves who the session is.
fn pane_of(
    pid: u32,
    used_at_ms: u64,
    shells: &HashMap<u32, Option<PaneId>>,
    daemon_pid: u32,
    lineage: impl FnMut(u32) -> Option<ProcessLineage>,
) -> Option<PaneId> {
    let exists = process_exists;
    match ancestry(pid, used_at_ms, shells, daemon_pid, lineage, exists) {
        Caller::InPane(pane) => Some(pane),
        Caller::Outside | Caller::Unknown => None,
    }
}

/// Walks from `pid` towards the top. A process id is reused once its owner exits, so the process
/// must have started before `used_at_ms`, each parent no later than its child, and the shell must
/// be this daemon's own child. A parent that no longer exists, or whose id went to a younger
/// process, is the top of the tree: Windows keeps the id of a parent that exited. Any other doubt,
/// such as a process the OS will not tell about, is [`Caller::Unknown`].
fn ancestry(
    pid: u32,
    used_at_ms: u64,
    shells: &HashMap<u32, Option<PaneId>>,
    daemon_pid: u32,
    mut lineage: impl FnMut(u32) -> Option<ProcessLineage>,
    exists: impl Fn(u32) -> bool,
) -> Caller {
    let mut current = pid;
    let Some(mut info) = lineage(pid) else {
        return Caller::Unknown;
    };
    if info.started_at_ms > used_at_ms.saturating_add(CLOCK_TOLERANCE_MS) {
        return Caller::Unknown;
    }
    let mut seen = HashSet::new();
    while seen.len() < MAX_ANCESTORS && seen.insert(current) {
        if let Some(&claim) = shells.get(&current) {
            return claim
                .filter(|_| info.parent_pid == daemon_pid)
                .map_or(Caller::Unknown, Caller::InPane);
        }
        if info.parent_pid <= 1 {
            return Caller::Outside;
        }
        let Some(parent) = lineage(info.parent_pid) else {
            return if exists(info.parent_pid) {
                Caller::Unknown
            } else {
                Caller::Outside
            };
        };
        if parent.started_at_ms > info.started_at_ms {
            return Caller::Outside;
        }
        current = info.parent_pid;
        info = parent;
    }
    Caller::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use termoth_protocol::MthopPeerStatus;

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

    #[test]
    fn a_parent_that_is_gone_is_the_top_and_one_not_told_about_is_a_doubt() {
        // Pid 30 under pid 40, which nothing is told about.
        let find = |alive: bool| {
            let read = |pid| {
                (pid == 30).then_some(ProcessLineage {
                    parent_pid: 40,
                    started_at_ms: 5_000,
                })
            };
            ancestry(30, 6_000, &HashMap::new(), 10, read, |_| alive)
        };
        assert_eq!(find(false), Caller::Outside);
        assert_eq!(find(true), Caller::Unknown);
    }

    /// The test runner's own chain, which may pass through processes of another user.
    // Unix only: a Windows runner service may have an ancestor that refuses to be told about.
    #[cfg(unix)]
    #[test]
    fn a_real_process_of_this_user_is_identified() {
        let now = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis()),
        )
        .unwrap_or(u64::MAX);
        let caller = caller_of(Some(std::process::id()), now, &[], 0);
        assert_eq!(caller, Caller::Outside);
    }

    #[test]
    fn a_session_whose_process_changed_or_is_shared_is_outside() {
        const DAEMON: u32 = 10;
        let locator = PeerLocator::new();
        let panes = [PanePidInfo {
            pane_id: PaneId(7),
            shell_pid: Some(20),
        }];
        // Sessions `(key, pid)`, all used at 9_000; pid 30 started at `started`.
        let locate = |rows: &[(u64, u32)], started: u64| {
            let peers = rows.iter().map(|_| MthopPeerSummary {
                name: String::new(),
                agent: None,
                status: MthopPeerStatus::Online,
                pending_messages: 0,
                needs_reply_count: 0,
                last_used_at_ms: 9_000,
            });
            let sessions: Vec<_> = rows
                .iter()
                .map(|&(key, pid)| MthopSession {
                    key,
                    pid: Some(pid),
                })
                .collect();
            locator
                .locate_blocking(peers.collect(), &sessions, &panes, DAEMON, |pid| {
                    let (parent_pid, started_at_ms) = match pid {
                        30 => (20, started),
                        20 => (DAEMON, 1_000),
                        _ => return None,
                    };
                    Some(ProcessLineage {
                        parent_pid,
                        started_at_ms,
                    })
                })
                .into_iter()
                .map(|located| located.location)
                .collect::<Vec<_>>()
        };
        let in_pane = MthopPeerLocation::InPane(PaneId(7));
        assert_eq!(locate(&[(1, 30)], 2_000), [in_pane]);
        // The launcher died and its pid went to another process, while the row stayed in use.
        assert_eq!(locate(&[(1, 30)], 8_000), [MthopPeerLocation::Outside]);
        assert_eq!(
            locate(&[(2, 30), (3, 30)], 2_000),
            [MthopPeerLocation::Outside; 2]
        );
    }
}
