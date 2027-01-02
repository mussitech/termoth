//! Which terminals run an agent, what is known of what it is doing, and which bar a pane shows.
//!
//! Nothing is guessed. Only the process name makes a terminal an agent's, never its title, and
//! only the agent's own report (OSC 7501, kept by the daemon) says it is working or idle. The
//! pane status does not: it is also what a shell marks, what a task inside the agent says and what
//! a terminal starts with. A report outlives the program that sent it, so it counts only from when
//! the agent process in the terminal started.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use termoth_protocol::{AgentActivity, AgentReport, PaneId, PaneWait};
use termoth_ui::{SessionBadgeKind, detect_session_badge};

use crate::attention::{WaitReason, Waiting};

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
    /// `since_ms` is when the turn began, in Unix milliseconds.
    Working {
        since_ms: u64,
    },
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
    /// When the turn or the wait began, or for an ended turn when it was said, in Unix
    /// milliseconds.
    at_ms: u64,
}

/// The agent of each terminal that runs one.
#[derive(Debug, Default)]
pub struct AgentPanes {
    panes: HashMap<PaneId, AgentPane>,
    /// Kept apart, so a report that arrives before the first process sample is not lost.
    reports: HashMap<PaneId, Report>,
    /// When each terminal's wait began.
    waits: HashMap<PaneId, u64>,
}

impl AgentPanes {
    /// Takes one process sample. A terminal the sample says nothing about keeps what it had, so
    /// that a missed look does not move its rows twice.
    /// `started_ms` is the start of the agent's process, in Unix milliseconds.
    pub fn observe(
        &mut self,
        pane: PaneId,
        process: Option<&str>,
        started_ms: Option<u64>,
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
                    started_ms,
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
    pub fn set_reports(&mut self, reports: &[AgentReport]) {
        self.reports = reports
            .iter()
            .map(|report| {
                let (reported, at_ms) = match report.activity {
                    AgentActivity::Idle { at_ms } => (Reported::Idle, at_ms),
                    AgentActivity::Waiting { at_ms } => (Reported::Waiting, at_ms),
                    AgentActivity::Working { since_ms } => {
                        (Reported::Working { since_ms }, since_ms)
                    }
                };
                (report.pane_id, Report { reported, at_ms })
            })
            .collect();
    }

    /// Replaces the starts of the waits with the daemon's latest answer.
    pub fn set_waits(&mut self, waits: &[PaneWait]) {
        self.waits = waits
            .iter()
            .map(|wait| (wait.pane_id, wait.since_ms))
            .collect();
    }

    /// The pane status no longer needs the person: unless the agent itself still does, the start
    /// kept is of a wait that is over, and must not name the next one.
    pub fn end_wait(&mut self, pane: PaneId) {
        let own = self.reports.get(&pane).map(|report| report.reported);
        if own != Some(Reported::Waiting) {
            self.waits.remove(&pane);
        }
    }

    /// A new connection may be to a daemon that cannot say.
    pub fn forget_reports(&mut self) {
        self.reports.clear();
        self.waits.clear();
    }

    /// Whether any terminal runs an agent, so whether reports are worth asking for.
    #[must_use]
    pub fn any(&self) -> bool {
        !self.panes.is_empty()
    }

    pub fn forget(&mut self, pane: PaneId) {
        self.panes.remove(&pane);
        self.reports.remove(&pane);
        self.waits.remove(&pane);
    }

    #[must_use]
    pub fn kind(&self, pane: PaneId) -> Option<SessionBadgeKind> {
        self.panes.get(&pane).map(|entry| entry.kind)
    }

    /// What the agent now in the terminal reported: nothing from before its process started.
    #[must_use]
    pub fn reported(&self, pane: PaneId) -> Option<Reported> {
        self.report(pane).map(|report| report.reported)
    }

    /// When the terminal's wait began, by the daemon's clock, so the same in every window. It only
    /// tells one wait from another, so it counts also while the agent's start is not known.
    #[must_use]
    pub fn waiting_at(&self, pane: PaneId) -> Option<u64> {
        self.waits.get(&pane).copied()
    }

    fn report(&self, pane: PaneId) -> Option<&Report> {
        let started_ms = self.panes.get(&pane)?.started_ms?;
        self.reports
            .get(&pane)
            .filter(|report| report.at_ms >= started_ms)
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

        agents.set_reports(&[AgentReport {
            pane_id: PANE,
            activity: AgentActivity::Working { since_ms: 5_000 },
        }]);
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
        let said = |at_ms| AgentReport {
            pane_id: PANE,
            activity: AgentActivity::Waiting { at_ms },
        };
        // The first report may come before the sample that sees the agent.
        agents.set_reports(&[said(100_110)]);
        assert_eq!(agents.reported(PANE), None);
        agents.observe(PANE, Some("claude"), Some(99_000), now);
        assert_eq!(agents.reported(PANE), Some(Reported::Waiting));
        // That process ended and another started in the same second as its last report.
        agents.observe(PANE, Some("claude"), Some(100_147), now);
        agents.set_reports(&[said(100_110)]);
        assert_eq!(agents.reported(PANE), None);
        // The new one's own report, right after it started.
        agents.set_reports(&[said(100_150)]);
        assert_eq!(agents.reported(PANE), Some(Reported::Waiting));
    }
}
