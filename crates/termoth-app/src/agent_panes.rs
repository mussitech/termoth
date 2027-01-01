//! Which terminals run an agent, what is known of what it is doing, and which bar a pane shows.
//!
//! Nothing is guessed. Only the process name makes a terminal an agent's, never its title, and
//! only the agent's own report (OSC 7501, kept by the daemon) says it is working or idle. The
//! pane status does not: it is also what a shell marks, what a task inside the agent says and what
//! a terminal starts with. A report outlives the program that sent it, so it counts only from when
//! the agent process in the terminal started.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use termoth_protocol::{AgentActivity, AgentReport, PaneId};
use termoth_ui::{SessionBadgeKind, detect_session_badge};

use crate::attention::{WaitReason, Waiting};

/// Start times of one turn that differ by less than this come from the two clocks, not a new turn.
const SINCE_JITTER: Duration = Duration::from_secs(2);

/// How long a terminal opened for a session keeps its bar while the agent starts.
const AGENT_START_GRACE: Duration = Duration::from_secs(10);

/// The agent a process or tool name stands for.
#[must_use]
pub fn agent_of(process: &str) -> Option<SessionBadgeKind> {
    Some(detect_session_badge(None, Some(process))).filter(|kind| {
        matches!(
            kind,
            SessionBadgeKind::Claude | SessionBadgeKind::Antigravity | SessionBadgeKind::Codex
        )
    })
}

/// What the agent itself reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reported {
    Working { since: Instant },
    Waiting,
    Idle,
}

/// What the bar says the agent is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentState {
    NeedsApproval,
    WaitingForYou,
    Working,
    Idle,
}

/// A wait for the person wins over what the agent reported; `None` is not known.
#[must_use]
pub fn agent_state(waiting: Option<Waiting>, reported: Option<Reported>) -> Option<AgentState> {
    match (waiting.map(|waiting| waiting.reason), reported) {
        (Some(WaitReason::Approval), _) => Some(AgentState::NeedsApproval),
        (Some(WaitReason::Attention), _) | (None, Some(Reported::Waiting)) => {
            Some(AgentState::WaitingForYou)
        }
        (None, Some(Reported::Working { .. })) => Some(AgentState::Working),
        (None, Some(Reported::Idle)) => Some(AgentState::Idle),
        (None, None) => None,
    }
}

/// The one bar above a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneBar {
    None,
    /// The split pane's title and controls.
    Title,
    Resume,
    Agent,
}

/// `split` is a terminal that is tiled or zoomed, which always has a bar.
#[must_use]
pub const fn pane_bar(split: bool, resume: bool, agent: bool) -> PaneBar {
    if resume {
        PaneBar::Resume
    } else if agent {
        PaneBar::Agent
    } else if split {
        PaneBar::Title
    } else {
        PaneBar::None
    }
}

#[derive(Debug, Clone, Copy)]
struct AgentPane {
    kind: SessionBadgeKind,
    /// When its process started, in Unix milliseconds, once a sample has said.
    started_ms: Option<u64>,
    expected_until: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct Report {
    reported: Reported,
    /// When the turn began, or for another state when it was said, in Unix milliseconds.
    at_ms: u64,
}

/// The agent of each terminal that runs one.
#[derive(Debug, Default)]
pub struct AgentPanes {
    panes: HashMap<PaneId, AgentPane>,
    /// Kept apart, so a report that arrives before the first process sample is not lost.
    reports: HashMap<PaneId, Report>,
}

impl AgentPanes {
    /// Takes one process sample. A terminal the sample says nothing about keeps what it had, so
    /// that a missed look does not move its rows twice.
    /// `started_at` is the start of the agent's process, in seconds since the Unix epoch.
    pub fn observe(
        &mut self,
        pane: PaneId,
        process: Option<&str>,
        started_at: Option<u64>,
        now: Instant,
    ) {
        let Some(process) = process else {
            return;
        };
        if let Some(kind) = agent_of(process) {
            self.panes.insert(
                pane,
                AgentPane {
                    kind,
                    started_ms: started_at.map(|secs| secs.saturating_mul(1_000)),
                    expected_until: None,
                },
            );
        } else if !self
            .panes
            .get(&pane)
            .and_then(|entry| entry.expected_until)
            .is_some_and(|until| now < until)
        {
            self.panes.remove(&pane);
        }
    }

    /// A terminal opened to run `kind` has its bar from the start, and is sized once.
    pub fn expect(&mut self, pane: PaneId, kind: SessionBadgeKind, now: Instant) {
        self.panes.insert(
            pane,
            AgentPane {
                kind,
                started_ms: None,
                expected_until: Some(now + AGENT_START_GRACE),
            },
        );
    }

    /// Replaces what the agents reported with the daemon's latest answer.
    pub fn set_reports(&mut self, reports: &[AgentReport], now: Instant, now_unix_ms: u64) {
        let next = reports
            .iter()
            .map(|report| {
                let (reported, for_ms) = match report.activity {
                    AgentActivity::Idle { for_ms } => (Reported::Idle, for_ms),
                    AgentActivity::Waiting { for_ms } => (Reported::Waiting, for_ms),
                    AgentActivity::Working { for_ms } => {
                        let since = now
                            .checked_sub(Duration::from_millis(for_ms))
                            .unwrap_or(now);
                        let since = match self.reports.get(&report.pane_id) {
                            Some(Report {
                                reported: Reported::Working { since: old },
                                ..
                            }) if since.saturating_duration_since(*old) < SINCE_JITTER
                                && old.saturating_duration_since(since) < SINCE_JITTER =>
                            {
                                *old
                            }
                            _ => since,
                        };
                        (Reported::Working { since }, for_ms)
                    }
                };
                let at_ms = now_unix_ms.saturating_sub(for_ms);
                (report.pane_id, Report { reported, at_ms })
            })
            .collect();
        self.reports = next;
    }

    /// A new connection may be to a daemon that cannot say.
    pub fn forget_reports(&mut self) {
        self.reports.clear();
    }

    /// Whether any terminal runs an agent, so whether reports are worth asking for.
    #[must_use]
    pub fn any(&self) -> bool {
        !self.panes.is_empty()
    }

    pub fn forget(&mut self, pane: PaneId) {
        self.panes.remove(&pane);
        self.reports.remove(&pane);
    }

    #[must_use]
    pub fn kind(&self, pane: PaneId) -> Option<SessionBadgeKind> {
        self.panes.get(&pane).map(|entry| entry.kind)
    }

    /// What the agent now in the terminal reported: nothing from before its process started.
    #[must_use]
    pub fn reported(&self, pane: PaneId) -> Option<Reported> {
        let started_ms = self.panes.get(&pane)?.started_ms?;
        self.reports
            .get(&pane)
            .filter(|report| report.at_ms >= started_ms)
            .map(|report| report.reported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANE: PaneId = PaneId(1);

    #[test]
    fn only_an_agent_process_gives_a_bar() {
        let mut agents = AgentPanes::default();
        let now = Instant::now();
        for process in ["zsh", "vim", "mthop"] {
            agents.observe(PANE, Some(process), None, now);
            assert_eq!(agents.kind(PANE), None, "{process}");
        }
        agents.observe(PANE, Some("claude"), Some(1), now);
        agents.observe(PANE, None, None, now);
        assert_eq!(agents.kind(PANE), Some(SessionBadgeKind::Claude));
        agents.observe(PANE, Some("zsh"), None, now);
        assert_eq!(agents.kind(PANE), None);
    }

    #[test]
    fn a_wait_wins_and_an_unreported_state_stays_unknown() {
        let mut agents = AgentPanes::default();
        let now = Instant::now();
        agents.observe(PANE, Some("codex"), Some(1), now);
        assert_eq!(agent_state(None, agents.reported(PANE)), None);

        agents.set_reports(
            &[AgentReport {
                pane_id: PANE,
                activity: AgentActivity::Working { for_ms: 0 },
            }],
            now,
            5_000,
        );
        assert_eq!(
            agent_state(None, agents.reported(PANE)),
            Some(AgentState::Working)
        );
        let approval = Waiting {
            reason: WaitReason::Approval,
            since_ms: None,
        };
        assert_eq!(
            agent_state(Some(approval), agents.reported(PANE)),
            Some(AgentState::NeedsApproval)
        );
    }

    #[test]
    fn a_report_counts_only_for_the_agent_process_it_came_from() {
        let mut agents = AgentPanes::default();
        let now = Instant::now();
        let turn = AgentReport {
            pane_id: PANE,
            activity: AgentActivity::Working { for_ms: 1_000 },
        };
        // The first report may come before the sample that sees the agent: it began at 100s.
        agents.set_reports(&[turn], now, 101_000);
        assert_eq!(agents.reported(PANE), None);
        agents.observe(PANE, Some("claude"), Some(99), now);
        assert!(matches!(
            agents.reported(PANE),
            Some(Reported::Working { .. })
        ));
        // That process ended and another took its place.
        agents.observe(PANE, Some("claude"), Some(200), now);
        assert_eq!(agents.reported(PANE), None);
    }
}
