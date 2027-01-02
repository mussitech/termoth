//! Closing open questions between agents: what is sent, and what the confirmation and the result
//! say.

use std::collections::BTreeMap;
use std::fmt;

use termoth_daemon::MTHOP_DISMISS_UNCONFIRMED;
use termoth_protocol::{
    MthopDismissOutcome, MthopDismissRefusal, MthopDismissRequest, PendingAskSource,
    PendingAskSummary,
};

use crate::chrome::asks_hub::format_age;
use crate::chrome::daemon_restart::{ConfirmationText, ListedName, ListedQuote, PressGuard};
use crate::chrome::peer_actions::{DialogFocus, ForgetAge};
use crate::control_plane_state::ResolutionFeedbackKind;
use crate::runtime::{DismissRun, DismissStop};

const DISMISS_DIALOG_ID: &str = "dismiss-questions";

/// The ages the action for old questions offers, in the order shown.
const AGES: [ForgetAge; 3] = [ForgetAge::Day, ForgetAge::Week, ForgetAge::Month];

/// How much of a question tells it from another of the same two.
const EXCERPT_CHARS: usize = 90;

/// How much of a question its tooltip holds: what fits the smallest window.
const TOOLTIP_CHARS: usize = 1_000;

/// The first `max` characters of `line`, marked when that is not all of it.
fn cut(line: &str, max: usize) -> String {
    let mut start: String = line.chars().take(max).collect();
    if start.len() < line.len() {
        start.push('…');
    }
    start
}

/// A question as the person saw it. Every text is already sanitised.
#[derive(Clone, PartialEq, Eq)]
pub struct DismissTarget {
    /// Who asks, or the whole title when it does not name two.
    pub name: String,
    pub asked: Option<String>,
    /// The start of the question, on one line.
    pub excerpt: String,
    /// The question for the excerpt's tooltip, on one line.
    pub whole: String,
    pub request: MthopDismissRequest,
}

impl DismissTarget {
    #[must_use]
    pub fn new(
        ask: &PendingAskSummary,
        name: String,
        asked: Option<String>,
        question: &str,
    ) -> Self {
        let line = question.split_whitespace().collect::<Vec<_>>().join(" ");
        Self {
            name,
            asked,
            excerpt: cut(&line, EXCERPT_CHARS),
            whole: cut(&line, TOOLTIP_CHARS),
            request: MthopDismissRequest {
                ask_id: ask.ask_id.clone(),
                title: ask.title.clone(),
                created_at_ms: ask.created_at_ms,
            },
        }
    }
}

impl fmt::Debug for DismissTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DismissTarget")
            .field("name_len", &self.name.len())
            .field("request", &self.request)
            .finish()
    }
}

/// The questions between agents of `asks`. Nothing from another source is ever one.
#[must_use]
pub fn dismiss_targets(
    asks: &[PendingAskSummary],
    target: impl Fn(&PendingAskSummary) -> DismissTarget,
) -> Vec<DismissTarget> {
    asks.iter()
        .filter(|ask| ask.source == PendingAskSource::MthopMessage)
        .map(target)
        .collect()
}

/// Whether the action for old questions has any to take.
#[must_use]
pub fn has_old_questions(asks: &[PendingAskSummary], now_ms: u64) -> bool {
    asks.iter().any(|ask| {
        ask.source == PendingAskSource::MthopMessage
            && ForgetAge::Day.takes(ask.created_at_ms, now_ms)
    })
}

/// Keyboard focus starts on Cancel. The questions, and the time their age is judged at, are fixed
/// when it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DismissDialog {
    targets: Vec<DismissTarget>,
    /// `None` for one row's own action, which takes it whatever its age.
    pub age: Option<ForgetAge>,
    opened_at_ms: u64,
    /// The opening of the asks list it belongs to.
    pub opened_in: u64,
    pub focus: DialogFocus,
    pub presses: PressGuard,
}

impl DismissDialog {
    /// About one row's question. `None` when `ask_id` is not among `targets`.
    #[must_use]
    pub fn one(
        mut targets: Vec<DismissTarget>,
        ask_id: &str,
        opened_at_ms: u64,
        opened_in: u64,
        presses: PressGuard,
    ) -> Option<Self> {
        targets.retain(|target| target.request.ask_id == ask_id);
        (!targets.is_empty()).then_some(Self {
            targets,
            age: None,
            opened_at_ms,
            opened_in,
            focus: DialogFocus::Cancel,
            presses,
        })
    }

    /// About the old ones, starting at 7 days when any is that old. `None` when none is older
    /// than a day.
    #[must_use]
    pub fn old(
        targets: Vec<DismissTarget>,
        opened_at_ms: u64,
        opened_in: u64,
        presses: PressGuard,
    ) -> Option<Self> {
        let mut dialog = Self {
            targets,
            age: Some(ForgetAge::Week),
            opened_at_ms,
            opened_in,
            focus: DialogFocus::Cancel,
            presses,
        };
        let choices = dialog.choices();
        if !choices.iter().any(|(age, _)| *age == ForgetAge::Week) {
            dialog.age = Some(choices.first()?.0);
        }
        Some(dialog)
    }

    /// Whether every question it can list is still one of `asks`.
    #[must_use]
    pub fn all_pending(&self, asks: &[PendingAskSummary]) -> bool {
        self.targets.iter().all(|target| {
            asks.iter().any(|ask| {
                ask.ask_id == target.request.ask_id
                    && ask.created_at_ms == target.request.created_at_ms
            })
        })
    }

    /// The ages that take any question, each with how many.
    #[must_use]
    pub fn choices(&self) -> Vec<(ForgetAge, usize)> {
        AGES.into_iter()
            .map(|age| (age, self.taken(Some(age)).count()))
            .filter(|(_, count)| *count > 0)
            .collect()
    }

    fn taken(&self, age: Option<ForgetAge>) -> impl Iterator<Item = &DismissTarget> {
        self.targets.iter().filter(move |target| {
            age.is_none_or(|age| age.takes(target.request.created_at_ms, self.opened_at_ms))
        })
    }

    /// What the dialog counts, shows and sends.
    #[must_use]
    pub fn picked(&self) -> Vec<DismissTarget> {
        self.taken(self.age).cloned().collect()
    }

    /// Changes the age. The action is never left focused over a different set of questions.
    pub fn set_age(&mut self, age: ForgetAge) {
        self.age = Some(age);
        if self.focus == DialogFocus::Confirm {
            self.focus = DialogFocus::Cancel;
        }
    }

    /// One offered age to the right or left; the ends stay.
    pub fn step_age(&mut self, right: bool) {
        let choices = self.choices();
        let Some(at) = choices.iter().position(|(age, _)| Some(*age) == self.age) else {
            return;
        };
        let next = if right { at + 1 } else { at.saturating_sub(1) };
        if let Some((age, _)) = choices.get(next) {
            self.set_age(*age);
        }
    }

    #[must_use]
    pub fn confirmation(&self) -> ConfirmationText {
        self.confirmation_of(self.picked())
    }

    /// What the age that takes the most questions says, whichever is selected.
    #[must_use]
    pub fn longest_confirmation(&self) -> Option<ConfirmationText> {
        let (age, _) = self.choices().into_iter().max_by_key(|(_, count)| *count)?;
        Some(self.confirmation_of(self.taken(Some(age)).cloned().collect()))
    }

    fn confirmation_of(&self, picked: Vec<DismissTarget>) -> ConfirmationText {
        let total = picked.len();
        let (title, body, confirm) = if total == 1 {
            (
                "Dismiss this question?".to_owned(),
                "It leaves your list here. It is not withdrawn from the agent that received it, \
                 and that agent can still answer. mthop stops waiting for the reply and tells the \
                 agent that asked.",
                "Dismiss".to_owned(),
            )
        } else {
            (
                format!("Dismiss {total} questions?"),
                "They leave your list here. They are not withdrawn from the agents that received \
                 them, and those agents can still answer. mthop stops waiting for the replies and \
                 tells the agents that asked.",
                format!("Dismiss {total}"),
            )
        };
        // One question is told from another of the same two by what it says.
        let names = picked
            .into_iter()
            .map(|target| ListedName {
                note: format_age(self.opened_at_ms, target.request.created_at_ms).map(|age| {
                    if age == "now" {
                        "just now".into()
                    } else {
                        format!("{age} ago").into()
                    }
                }),
                name: target.name.into(),
                asked: target.asked.map(|asked| ("asks".into(), asked.into())),
                quote: (!target.excerpt.is_empty()).then(|| ListedQuote {
                    key: target.request.ask_id.into(),
                    text: format!("“{}”", target.excerpt).into(),
                    whole: target.whole.into(),
                }),
            })
            .collect();
        ConfirmationText {
            id: DISMISS_DIALOG_ID,
            title: title.into(),
            body: body.into(),
            names,
            after: None,
            confirm: confirm.into(),
            confirm_enabled: total > 0,
            destructive: true,
            roomy: true,
        }
    }
}

/// How a dismissal ended.
#[derive(Clone, PartialEq, Eq)]
pub struct DismissReport {
    /// Id and time of each question the daemon reports as closed, and no other.
    pub closed: Vec<(String, u64)>,
    /// Why each of the others stays, by id.
    pub notes: BTreeMap<String, String>,
    pub kind: ResolutionFeedbackKind,
    pub line: String,
}

impl fmt::Debug for DismissReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DismissReport")
            .field("closed_len", &self.closed.len())
            .field("notes_len", &self.notes.len())
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// What to tell the person about `sent`. `clean` sanitises the daemon's own text.
#[must_use]
pub fn dismiss_report(
    sent: &[DismissTarget],
    run: &DismissRun,
    clean: impl Fn(&str) -> String,
) -> DismissReport {
    // A reason is put inside a sentence of the app's, which has its own punctuation.
    let reason = |raw: &str| clean(raw).trim_end_matches('.').to_owned();
    let stopped = run.stopped.as_ref().map(|stop| match stop {
        DismissStop::NotConnected => (false, "the daemon is not connected".to_owned()),
        DismissStop::OldDaemon => (false, "the running daemon is too old".to_owned()),
        DismissStop::NotInstalled => (false, "mthop is not installed".to_owned()),
        DismissStop::TooOld => (false, "run `mthop update`, then try again".to_owned()),
        DismissStop::Busy => (false, "another dismissal is running".to_owned()),
        DismissStop::Failed(raw) => (false, reason(raw)),
        DismissStop::Unknown => (true, "the daemon gave no answer".to_owned()),
    });
    let mut closed = Vec::new();
    let mut notes = BTreeMap::new();
    let mut unconfirmed = false;
    // Rows that no longer exist take their note with them, so the summary counts the reasons.
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
    for target in sent {
        let id = &target.request.ask_id;
        let outcome = run
            .results
            .iter()
            .find(|result| result.ask_id == *id)
            .map(|result| &result.outcome);
        let (unknown, why) = match outcome {
            Some(MthopDismissOutcome::Closed) => {
                closed.push((id.clone(), target.request.created_at_ms));
                continue;
            }
            Some(MthopDismissOutcome::Refused(why)) => {
                let why = match why {
                    MthopDismissRefusal::Gone => "mthop no longer lists it",
                    MthopDismissRefusal::Answered => "it was answered",
                    MthopDismissRefusal::AlreadyClosed => "it was already closed",
                    MthopDismissRefusal::Changed => "it changed since you saw it",
                };
                (false, why.to_owned())
            }
            // The bus was read again unless it says so: what is still open there was not closed.
            Some(MthopDismissOutcome::Failed(raw)) => {
                (raw == MTHOP_DISMISS_UNCONFIRMED, reason(raw))
            }
            None => stopped
                .clone()
                .unwrap_or_else(|| (true, "the daemon gave no answer".to_owned())),
        };
        unconfirmed |= unknown;
        let not = if unknown {
            "Not confirmed"
        } else {
            "Not dismissed"
        };
        notes.insert(id.clone(), format!("{not}: {why}"));
        *reasons.entry(why).or_default() += 1;
    }
    let done = match closed.len() {
        1 => "Dismissed 1 question".to_owned(),
        n => format!("Dismissed {n} questions"),
    };
    let left = notes.len();
    let (kind, line) = if left == 0 {
        (ResolutionFeedbackKind::Applied, done)
    } else {
        let kind = if unconfirmed {
            ResolutionFeedbackKind::Failed
        } else {
            ResolutionFeedbackKind::NotApplied
        };
        let line = match (&stopped, closed.is_empty()) {
            (Some((false, why)), true) => format!("Nothing was dismissed: {why}"),
            (Some((true, _)), true) => "Result unknown: check the list".to_owned(),
            (None, true) if !unconfirmed => {
                format!("Nothing was dismissed: {}", counted(&reasons, left))
            }
            (None, true) => format!(
                "Nothing confirmed as dismissed: {}",
                counted(&reasons, left)
            ),
            (_, false) if unconfirmed => format!("{done}, {left} not confirmed"),
            (_, false) => format!("{done}, {left} not dismissed"),
        };
        (kind, line)
    };
    DismissReport {
        closed,
        notes,
        kind,
        line,
    }
}

/// The reasons of `left` questions, each with how many when there is more than one.
fn counted(reasons: &BTreeMap<String, usize>, left: usize) -> String {
    if left == 1 {
        return reasons.keys().cloned().collect();
    }
    let each: Vec<String> = reasons
        .iter()
        .map(|(why, count)| format!("{why} ({count})"))
        .collect();
    each.join(", ")
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use termoth_protocol::{ApprovalRiskLevel, PendingAskPriority};

    use super::*;

    #[test]
    fn only_questions_between_agents_that_the_dialog_showed_are_sent() {
        const DAY_MS: u64 = 86_400_000;
        let now = 100 * DAY_MS;
        let ask = |id: &str, source, age_days: u64| PendingAskSummary {
            ask_id: id.to_owned(),
            priority: PendingAskPriority::P2Reply,
            source,
            pane_id: None,
            approval_id: None,
            payload_sha256: None,
            title: format!("{id}-title"),
            detail: String::new(),
            risk_level: ApprovalRiskLevel::Normal,
            created_at_ms: now - age_days * DAY_MS,
        };
        use PendingAskSource::{DecisionFile, HookApproval, MthopMessage, SystemAlert};
        let mut asks = vec![
            ask("approval", HookApproval, 90),
            ask("new", MthopMessage, 0),
            ask("old", MthopMessage, 9),
            ask("decision", DecisionFile, 90),
            ask("system", SystemAlert, 90),
        ];
        let targets = dismiss_targets(&asks, |ask| {
            DismissTarget::new(ask, ask.ask_id.clone(), None, "")
        });
        let presses = PressGuard::new(Instant::now());
        let ids = |dialog: Option<DismissDialog>| -> Vec<String> {
            let picked = dialog.map(|dialog| dialog.picked()).unwrap_or_default();
            picked
                .into_iter()
                .map(|target| target.request.ask_id)
                .collect()
        };
        let old = DismissDialog::old(targets.clone(), now, 0, presses.clone());
        // One that is old by the time the person confirms was not on the list they saw.
        asks.push(ask("late", MthopMessage, 30));
        assert_eq!(ids(old), ["old"]);
        let one = |id| DismissDialog::one(targets.clone(), id, now, 0, presses.clone());
        assert_eq!(ids(one("new")), ["new"]);
        for id in ["approval", "decision", "system", "late"] {
            assert!(one(id).is_none(), "{id}");
        }
    }
}
