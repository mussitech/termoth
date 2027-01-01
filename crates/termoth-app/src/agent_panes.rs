//! Which terminals run an agent, what is known of what it is doing, and which bar a pane shows.
//!
//! Nothing is guessed. Only the process name makes a terminal an agent's, never its title. The
//! daemon's `Working` is also what a terminal starts with and what a shell marks for any command,
//! and its `Idle` is what the app starts with, so either counts only when the terminal was seen to
//! change into it with the agent already running: then only the agent itself (OSC 7501) says so.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use termoth_protocol::{PaneId, PaneStatus};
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
    Working { since: Instant },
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
        (Some(WaitReason::Attention), _) => Some(AgentState::WaitingForYou),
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
    /// A process sample has seen the agent, so status changes from here on can be its own.
    seen: bool,
    expected_until: Option<Instant>,
    reported: Option<Reported>,
}

/// The agent of each terminal that runs one.
#[derive(Debug, Default)]
pub struct AgentPanes {
    panes: HashMap<PaneId, AgentPane>,
}

impl AgentPanes {
    /// Takes one process sample. A terminal the sample says nothing about keeps what it had, so
    /// that a missed look does not move its rows twice.
    pub fn observe(&mut self, pane: PaneId, process: Option<&str>, now: Instant) {
        let Some(process) = process else {
            return;
        };
        if let Some(kind) = agent_of(process) {
            let entry = self.panes.entry(pane).or_insert(AgentPane {
                kind,
                seen: true,
                expected_until: None,
                reported: None,
            });
            entry.kind = kind;
            entry.seen = true;
            entry.expected_until = None;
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
                seen: false,
                expected_until: Some(now + AGENT_START_GRACE),
                reported: None,
            },
        );
    }

    /// Takes a live status change, and answers what it says the agent is doing.
    pub fn note_status(
        &mut self,
        pane: PaneId,
        before: PaneStatus,
        after: PaneStatus,
        now: Instant,
    ) -> Option<Reported> {
        let entry = self.panes.get_mut(&pane).filter(|entry| entry.seen)?;
        if before != after {
            entry.reported = match after {
                PaneStatus::Working => Some(Reported::Working { since: now }),
                PaneStatus::Idle => Some(Reported::Idle),
                PaneStatus::NeedsYou | PaneStatus::Stuck | PaneStatus::Exited { .. } => None,
            };
        }
        entry.reported
    }

    /// A new connection replays statuses that say nothing about when or who.
    pub fn forget_reports(&mut self) {
        for entry in self.panes.values_mut() {
            entry.seen = false;
            entry.reported = None;
        }
    }

    pub fn forget(&mut self, pane: PaneId) {
        self.panes.remove(&pane);
    }

    #[must_use]
    pub fn kind(&self, pane: PaneId) -> Option<SessionBadgeKind> {
        self.panes.get(&pane).map(|entry| entry.kind)
    }

    #[must_use]
    pub fn reported(&self, pane: PaneId) -> Option<Reported> {
        self.panes.get(&pane).and_then(|entry| entry.reported)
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
            agents.observe(PANE, Some(process), now);
            assert_eq!(agents.kind(PANE), None, "{process}");
        }
        agents.observe(PANE, Some("claude"), now);
        agents.observe(PANE, None, now);
        assert_eq!(agents.kind(PANE), Some(SessionBadgeKind::Claude));
        agents.observe(PANE, Some("zsh"), now);
        assert_eq!(agents.kind(PANE), None);
    }

    #[test]
    fn a_wait_wins_and_an_unreported_state_stays_unknown() {
        let mut agents = AgentPanes::default();
        let now = Instant::now();
        agents.observe(PANE, Some("codex"), now);
        // The status a terminal already had when the agent was found proves nothing.
        agents.note_status(PANE, PaneStatus::Working, PaneStatus::Working, now);
        assert_eq!(agent_state(None, agents.reported(PANE)), None);

        agents.note_status(PANE, PaneStatus::Idle, PaneStatus::Working, now);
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
    fn a_pane_has_one_bar() {
        assert_eq!(pane_bar(true, true, true), PaneBar::Resume);
        assert_eq!(pane_bar(true, false, true), PaneBar::Agent);
        assert_eq!(pane_bar(false, false, false), PaneBar::None);
    }
}
