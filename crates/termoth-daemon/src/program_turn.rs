//! What the program in a terminal says about its own turn, over OSC 7501.
//!
//! Only its own reports count: never a title, a shell mark or the status a terminal starts with.
//! The answer is read when asked, so a client that attaches late learns when the turn began
//! instead of taking the news for a change.

use std::time::{Duration, Instant};

use termoth_protocol::AgentActivity;
use termoth_vt::{ProgramStatusState, VtEffect};

/// How long an ended turn still reads as running, so that a pause between two steps neither
/// flickers nor restarts the time.
const HOLD: Duration = Duration::from_millis(1500);

#[derive(Debug, Default)]
pub(crate) struct ProgramTurn {
    since: Option<Instant>,
    ended: Option<Instant>,
}

impl ProgramTurn {
    pub(crate) fn observe(&mut self, effects: &[VtEffect], now: Instant) {
        for effect in effects {
            match effect {
                // A record with an id is one task inside the program, not its turn.
                VtEffect::ProgramStatus { state, id, .. } if id.is_empty() => {
                    self.report(*state, now);
                }
                // Back at the shell, so whatever reported is gone.
                VtEffect::SemanticPrompt { .. } => *self = Self::default(),
                _ => {}
            }
        }
    }

    fn report(&mut self, state: ProgramStatusState, now: Instant) {
        match state {
            ProgramStatusState::Working => {
                self.since = self.running_since(now).or(Some(now));
                self.ended = None;
            }
            // Asking the person neither starts a turn nor ends one.
            ProgramStatusState::Blocked => {
                self.since = self.running_since(now);
                self.ended = None;
            }
            ProgramStatusState::Idle | ProgramStatusState::Done | ProgramStatusState::Error => {
                self.ended.get_or_insert(now);
            }
            ProgramStatusState::Clear => *self = Self::default(),
        }
    }

    fn running_since(&self, now: Instant) -> Option<Instant> {
        self.since.filter(|_| {
            self.ended
                .is_none_or(|ended| now.saturating_duration_since(ended) < HOLD)
        })
    }

    /// `None` when the program has not said.
    pub(crate) fn activity(&self, now: Instant) -> Option<AgentActivity> {
        match self.running_since(now) {
            Some(since) => Some(AgentActivity::Working {
                for_ms: u64::try_from(now.saturating_duration_since(since).as_millis())
                    .unwrap_or(u64::MAX),
            }),
            None => self.ended.map(|_| AgentActivity::Idle),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termoth_vt::ProgramStatusKind;

    fn report(state: ProgramStatusState, id: &str) -> VtEffect {
        VtEffect::ProgramStatus {
            state,
            kind: ProgramStatusKind::None,
            progress: None,
            id: id.to_owned(),
            app: String::new(),
            title: String::new(),
            message: String::new(),
        }
    }

    #[test]
    fn a_turn_keeps_its_start_until_the_program_is_done() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut turn = ProgramTurn::default();
        assert_eq!(turn.activity(at(0)), None);

        turn.observe(&[report(ProgramStatusState::Idle, "")], at(0));
        assert_eq!(turn.activity(at(0)), Some(AgentActivity::Idle));

        turn.observe(&[report(ProgramStatusState::Working, "")], at(10));
        turn.observe(&[report(ProgramStatusState::Blocked, "")], at(20));
        turn.observe(&[report(ProgramStatusState::Working, "")], at(30));
        turn.observe(&[report(ProgramStatusState::Done, "task")], at(30));
        turn.observe(&[report(ProgramStatusState::Done, "")], at(40));
        let running = Some(AgentActivity::Working { for_ms: 30_000 });
        assert_eq!(turn.activity(at(40)), running);
        assert_eq!(turn.activity(at(42)), Some(AgentActivity::Idle));

        turn.observe(&[report(ProgramStatusState::Clear, "")], at(50));
        assert_eq!(turn.activity(at(50)), None);
    }
}
