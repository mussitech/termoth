//! What the program in a terminal says about its own turn, over OSC 7501.
//!
//! Only its own reports make a turn: never a title, a shell mark or the status a terminal starts
//! with. A wait also gets its start from the pane status, whatever set that, a task inside the
//! program included.
//! A shell mark drops nothing either, as a program may print one of its own: a client tells a
//! report that outlived its program by when that program started.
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
    /// When the turn began, in Unix milliseconds.
    since_ms: Option<u64>,
    /// Monotonic, as it only measures [`HOLD`].
    ended: Option<Instant>,
    /// The latest report, in Unix milliseconds.
    heard_ms: Option<u64>,
    /// Since when it is blocked on the person, or failed. A client tells one wait from the next
    /// by it, so a repeated report keeps it.
    waiting_ms: Option<u64>,
    /// Since when the pane status says it needs the person.
    needs_ms: Option<u64>,
    /// The terminal's foreground process group when that report came.
    group: Option<u32>,
}

impl ProgramTurn {
    pub(crate) fn observe(
        &mut self,
        effects: &[VtEffect],
        now: Instant,
        now_ms: u64,
        foreground_group: impl Fn() -> Option<u32>,
    ) {
        for effect in effects {
            // A record with an id is one task inside the program, not its turn.
            if let VtEffect::ProgramStatus { state, id, .. } = effect
                && id.is_empty()
            {
                // Another job reports: nothing said before is about it.
                let group = foreground_group();
                if self.group != group {
                    *self = Self {
                        group,
                        ..Self::default()
                    };
                }
                self.report(*state, now, now_ms);
            }
        }
    }

    fn report(&mut self, state: ProgramStatusState, now: Instant, now_ms: u64) {
        self.heard_ms = Some(now_ms);
        let waits = matches!(
            state,
            ProgramStatusState::Blocked | ProgramStatusState::Error
        );
        self.waiting_ms = waits.then(|| self.waiting_ms.unwrap_or(now_ms));
        // Also where it waits again before the pane status is looked at.
        if !waits {
            self.needs_ms = None;
        }
        match state {
            ProgramStatusState::Working => {
                self.since_ms = self.running_since(now).or(Some(now_ms));
                self.ended = None;
            }
            // Asking the person neither starts a turn nor ends one.
            ProgramStatusState::Blocked => {
                self.since_ms = self.running_since(now);
                self.ended = None;
            }
            ProgramStatusState::Idle | ProgramStatusState::Done | ProgramStatusState::Error => {
                self.ended.get_or_insert(now);
            }
            ProgramStatusState::Clear => *self = Self::default(),
        }
    }

    /// Takes the pane status after the effects, so that every wait has a start.
    pub(crate) fn pane_status(&mut self, needs_you: bool, now_ms: u64) {
        self.needs_ms = needs_you.then(|| self.needs_ms.unwrap_or(now_ms));
    }

    fn running_since(&self, now: Instant) -> Option<u64> {
        self.since_ms.filter(|_| {
            self.ended
                .is_none_or(|ended| now.saturating_duration_since(ended) < HOLD)
        })
    }

    /// `None` when the program has not said.
    pub(crate) fn activity(&self, now: Instant) -> Option<AgentActivity> {
        if let Some(at_ms) = self.needs_ms.or(self.waiting_ms) {
            return Some(AgentActivity::Waiting { at_ms });
        }
        match self.running_since(now) {
            Some(since_ms) => Some(AgentActivity::Working { since_ms }),
            None => self
                .ended
                .and(self.heard_ms)
                .map(|at_ms| AgentActivity::Idle { at_ms }),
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

        let say = |turn: &mut ProgramTurn, state, id, secs, group| {
            turn.observe(&[report(state, id)], at(secs), secs * 1000, || Some(group));
        };

        say(&mut turn, ProgramStatusState::Idle, "", 0, 1);
        let idle = |secs: u64| Some(AgentActivity::Idle { at_ms: secs * 1000 });
        assert_eq!(turn.activity(at(0)), idle(0));

        say(&mut turn, ProgramStatusState::Working, "", 10, 1);
        say(&mut turn, ProgramStatusState::Blocked, "", 20, 1);
        assert_eq!(
            turn.activity(at(20)),
            Some(AgentActivity::Waiting { at_ms: 20_000 })
        );
        // The same wait said again keeps its start, and the next one has its own.
        say(&mut turn, ProgramStatusState::Blocked, "", 25, 1);
        assert_eq!(
            turn.activity(at(25)),
            Some(AgentActivity::Waiting { at_ms: 20_000 })
        );
        say(&mut turn, ProgramStatusState::Working, "", 26, 1);
        say(&mut turn, ProgramStatusState::Blocked, "", 27, 1);
        assert_eq!(
            turn.activity(at(27)),
            Some(AgentActivity::Waiting { at_ms: 27_000 })
        );
        say(&mut turn, ProgramStatusState::Working, "", 30, 1);
        say(&mut turn, ProgramStatusState::Blocked, "task", 30, 1);
        say(&mut turn, ProgramStatusState::Done, "", 40, 1);
        let running = Some(AgentActivity::Working { since_ms: 10_000 });
        assert_eq!(turn.activity(at(40)), running);
        assert_eq!(turn.activity(at(42)), idle(40));

        say(&mut turn, ProgramStatusState::Working, "", 50, 1);
        say(&mut turn, ProgramStatusState::Working, "", 60, 2);
        let another = Some(AgentActivity::Working { since_ms: 60_000 });
        assert_eq!(turn.activity(at(60)), another);

        say(&mut turn, ProgramStatusState::Clear, "", 70, 2);
        assert_eq!(turn.activity(at(70)), None);

        // Only a task says it is blocked: the pane status gives the wait its start.
        let waiting = |secs: u64| Some(AgentActivity::Waiting { at_ms: secs * 1000 });
        turn.pane_status(true, 80_000);
        turn.pane_status(true, 85_000);
        assert_eq!(turn.activity(at(85)), waiting(80));
        turn.pane_status(false, 86_000);
        turn.pane_status(true, 90_000);
        assert_eq!(turn.activity(at(90)), waiting(90));
    }
}
