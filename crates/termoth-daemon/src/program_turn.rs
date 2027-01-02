//! What the program in a terminal says about its own turn, over OSC 7501.
//!
//! Only its own reports make a turn: never a title, a shell mark or the status a terminal starts
//! with. The terminal's wait for the person is kept apart, as a task inside the program makes one
//! too: it begins when neither the program nor a task was waiting, and keeps that start until
//! neither does.
//! A shell mark drops nothing either, as a program may print one of its own: a client tells a
//! report that outlived its program by when that program started.
//! The answer is read when asked, so a client that attaches late learns when the turn began
//! instead of taking the news for a change.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

use termoth_protocol::AgentActivity;
use termoth_vt::{ProgramStatusState, SemanticEventKind, VtEffect};

/// How long an ended turn still reads as running, so that a pause between two steps neither
/// flickers nor restarts the time.
const HOLD: Duration = Duration::from_millis(1500);

// shortcut: a task past this many waiting at once is known only by the pane status it leaves, which
// the next report replaces; raise it if a program runs that many.
const MAX_WAITING_TASKS: usize = 16;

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
    /// The tasks that are blocked or failed, by a hash of their id, which has no length limit here.
    tasks: Vec<u64>,
    /// Since when the terminal waits for the person, by its own reports or the pane status.
    wait_ms: Option<u64>,
    /// The foreground process group that wait began in.
    wait_group: Option<u32>,
    /// The terminal's foreground process group when that report came.
    group: Option<u32>,
}

impl ProgramTurn {
    pub(crate) fn observe(
        &mut self,
        effects: &[VtEffect],
        now: Instant,
        now_ms: u64,
        foreground_group: Option<u32>,
    ) {
        for effect in effects {
            match effect {
                VtEffect::ProgramStatus { state, id, .. } => {
                    // Another job reports: nothing said before is about it.
                    if self.group != foreground_group {
                        *self = Self {
                            group: foreground_group,
                            ..Self::default()
                        };
                    }
                    // A record with an id is one task inside the program, not its turn.
                    if id.is_empty() {
                        self.report(*state, now, now_ms);
                    } else {
                        self.task_report(*state, id);
                    }
                }
                // The shell's prompt tells that a task's program is gone, also where the
                // foreground job does not, as with an agent over ssh.
                VtEffect::SemanticPrompt {
                    kind: SemanticEventKind::PromptStart,
                    ..
                } => self.tasks.clear(),
                _ => continue,
            }
            // Here, as it may wait again before the pane status is looked at.
            if self.waiting_ms.is_none() && self.tasks.is_empty() {
                self.wait_ms = None;
            }
        }
    }

    fn task_report(&mut self, state: ProgramStatusState, id: &str) {
        let mut hasher = DefaultHasher::new();
        id.hash(&mut hasher);
        let task = hasher.finish();
        if !waits_on_the_person(state) {
            self.tasks.retain(|&waiting| waiting != task);
        } else if self.tasks.len() < MAX_WAITING_TASKS && !self.tasks.contains(&task) {
            self.tasks.push(task);
        }
    }

    fn report(&mut self, state: ProgramStatusState, now: Instant, now_ms: u64) {
        self.heard_ms = Some(now_ms);
        self.waiting_ms = waits_on_the_person(state).then(|| self.waiting_ms.unwrap_or(now_ms));
        // A turn that is over, an interrupted one included, leaves no task behind.
        if matches!(state, ProgramStatusState::Idle | ProgramStatusState::Done) {
            self.tasks.clear();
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

    /// Takes the pane status after the effects, so that every wait has a start. What another
    /// foreground job left waiting, as an agent that was killed does, is not this job's wait.
    // shortcut: no foreground group on Windows, so a killed agent's wait stands there until the
    // next agent's own report, and a killed task's until the shell's prompt mark or, as cmd.exe
    // marks none, the next agent's own Idle or Done.
    pub(crate) fn pane_status(
        &mut self,
        needs_you: bool,
        now_ms: u64,
        foreground_group: Option<u32>,
    ) {
        let reported = self.waiting_ms.is_some() || !self.tasks.is_empty();
        if !needs_you && !reported {
            self.wait_ms = None;
            return;
        }
        if self.wait_group != foreground_group {
            self.wait_group = foreground_group;
            self.wait_ms = None;
        }
        let waits = needs_you || (reported && self.group == foreground_group);
        self.wait_ms = waits.then(|| self.wait_ms.unwrap_or(now_ms));
    }

    /// When the terminal's wait for the person began, in Unix milliseconds.
    pub(crate) fn wait_since(&self) -> Option<u64> {
        self.wait_ms
    }

    fn running_since(&self, now: Instant) -> Option<u64> {
        self.since_ms.filter(|_| {
            self.ended
                .is_none_or(|ended| now.saturating_duration_since(ended) < HOLD)
        })
    }

    /// `None` when the program has not said.
    pub(crate) fn activity(&self, now: Instant) -> Option<AgentActivity> {
        if let Some(at_ms) = self.waiting_ms {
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

fn waits_on_the_person(state: ProgramStatusState) -> bool {
    matches!(
        state,
        ProgramStatusState::Blocked | ProgramStatusState::Error
    )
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
            turn.observe(&[report(state, id)], at(secs), secs * 1000, Some(group));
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

        // The terminal's wait, by the pane status each report leaves.
        let pane = |turn: &mut ProgramTurn, needs_you, secs: u64, group| {
            turn.pane_status(needs_you, secs * 1000, Some(group));
            turn.wait_since()
        };
        say(&mut turn, ProgramStatusState::Blocked, "", 80, 2);
        assert_eq!(pane(&mut turn, true, 80, 2), Some(80_000));
        // A task that goes on working ends neither the program's own wait nor its start.
        say(&mut turn, ProgramStatusState::Working, "task", 81, 2);
        assert_eq!(pane(&mut turn, false, 81, 2), Some(80_000));
        say(&mut turn, ProgramStatusState::Blocked, "", 82, 2);
        assert_eq!(pane(&mut turn, true, 82, 2), Some(80_000));
        say(&mut turn, ProgramStatusState::Blocked, "task", 83, 2);
        assert_eq!(pane(&mut turn, true, 83, 2), Some(80_000));

        // Only a task waits: the terminal does, and the program's turn goes on as it was.
        say(&mut turn, ProgramStatusState::Done, "task", 89, 2);
        say(&mut turn, ProgramStatusState::Working, "", 90, 2);
        assert_eq!(pane(&mut turn, false, 90, 2), None);
        say(&mut turn, ProgramStatusState::Blocked, "task", 91, 2);
        assert_eq!(pane(&mut turn, true, 91, 2), Some(91_000));
        let working = Some(AgentActivity::Working { since_ms: 90_000 });
        assert_eq!(turn.activity(at(91)), working);

        // What a killed program left waiting gives the next one no start.
        say(&mut turn, ProgramStatusState::Blocked, "", 100, 2);
        assert_eq!(pane(&mut turn, true, 100, 2), Some(91_000));
        assert_eq!(pane(&mut turn, true, 110, 3), Some(110_000));

        // Two tasks wait, before the first report of the program itself: one that goes on ends
        // neither the other's wait nor its start.
        say(&mut turn, ProgramStatusState::Blocked, "a", 120, 4);
        assert_eq!(pane(&mut turn, true, 120, 4), Some(120_000));
        say(&mut turn, ProgramStatusState::Blocked, "b", 121, 4);
        say(&mut turn, ProgramStatusState::Working, "a", 122, 4);
        say(&mut turn, ProgramStatusState::Working, "", 123, 4);
        assert_eq!(pane(&mut turn, false, 123, 4), Some(120_000));
        say(&mut turn, ProgramStatusState::Done, "b", 124, 4);
        assert_eq!(pane(&mut turn, false, 124, 4), None);

        // The agent is interrupted while a task waits: its own Idle ends that wait too.
        say(&mut turn, ProgramStatusState::Blocked, "a", 130, 4);
        assert_eq!(pane(&mut turn, true, 130, 4), Some(130_000));
        say(&mut turn, ProgramStatusState::Idle, "", 131, 4);
        assert_eq!(pane(&mut turn, false, 131, 4), None);
    }
}
