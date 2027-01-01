//! What the person can do with an `mthop` peer: go to its pane, or forget a closed session.

use std::fmt;

use gpui::Task;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use termoth_protocol::{MthopForgetOutcome, MthopForgetRefusal, MthopForgetRequest};

use crate::chrome::daemon_restart::{ConfirmationText, ListedName, PressGuard};
use crate::runtime::MthopForgetReply;

/// The longest name the daemon forgets.
const MAX_NAME_LEN: usize = 64;

/// Names `mthop` keeps for itself.
const RESERVED_NAMES: [&str; 5] = ["cli", "mthop", "all", "user", "@user"];

/// Whether the daemon forgets a session of this name. A copy of the daemon's rule, which it does
/// not export (`mthop_forget::is_forgettable_name`); the daemon has the last word.
#[must_use]
pub fn is_forgettable_name(name: &str) -> bool {
    name.len() <= MAX_NAME_LEN
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !RESERVED_NAMES
            .iter()
            .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

const FORGET_DIALOG_ID: &str = "forget-sessions";

/// The names the notice's tooltip lists before it counts the rest.
const SUMMARY_NAMES: usize = 10;

/// A closed session as the person saw it. `name` is already sanitised.
#[derive(Clone, PartialEq, Eq)]
pub struct ForgetTarget {
    pub name: String,
    pub request: MthopForgetRequest,
}

impl fmt::Debug for ForgetTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForgetTarget")
            .field("name_len", &self.name.len())
            .field("request", &self.request)
            .finish()
    }
}

const DAY_MS: u64 = 86_400_000;

/// How long a closed session must have gone unused for the group action to take it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ForgetAge {
    Day,
    #[default]
    Week,
    Month,
    Any,
}

impl ForgetAge {
    /// In the order shown.
    pub const ALL: [Self; 4] = [Self::Day, Self::Week, Self::Month, Self::Any];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Day => "1 day",
            Self::Week => "7 days",
            Self::Month => "30 days",
            Self::Any => "Any time",
        }
    }

    /// As saved in `workspace-ui.json`.
    const fn key(self) -> &'static str {
        match self {
            Self::Day => "1d",
            Self::Week => "7d",
            Self::Month => "30d",
            Self::Any => "any",
        }
    }

    const fn limit_ms(self) -> Option<u64> {
        match self {
            Self::Day => Some(DAY_MS),
            Self::Week => Some(7 * DAY_MS),
            Self::Month => Some(30 * DAY_MS),
            Self::Any => None,
        }
    }

    /// Whether a session was last used more than this long before `now_ms`. An unknown last use
    /// (zero), or one after `now_ms`, is only taken by [`Self::Any`].
    #[must_use]
    pub fn takes(self, last_used_at_ms: u64, now_ms: u64) -> bool {
        self.limit_ms().is_none_or(|limit| {
            last_used_at_ms > 0 && now_ms.saturating_sub(last_used_at_ms) > limit
        })
    }

    /// The sessions of `sessions` this age takes, in the same order.
    #[must_use]
    pub fn pick(self, sessions: &[ForgetTarget], now_ms: u64) -> Vec<ForgetTarget> {
        sessions
            .iter()
            .filter(|session| self.takes(session.request.last_used_at_ms, now_ms))
            .cloned()
            .collect()
    }

    /// The choice one step to the right or left; the ends stay.
    #[must_use]
    pub fn step(self, right: bool) -> Self {
        let at = Self::ALL.iter().position(|age| *age == self).unwrap_or(0);
        let next = if right { at + 1 } else { at.saturating_sub(1) };
        Self::ALL.get(next).copied().unwrap_or(self)
    }

    /// The list's button, over the `matching` sessions.
    #[must_use]
    pub fn button_label(self, matching: usize) -> String {
        match (matching, self) {
            (0, _) => "Forget closed…".to_owned(),
            (n, Self::Any) => format!("Forget {n} closed…"),
            (n, age) => format!("Forget {n} closed over {}…", age.key()),
        }
    }
}

impl Serialize for ForgetAge {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.key())
    }
}

/// A value that is not a known choice falls back to the default instead of failing the file.
impl<'de> Deserialize<'de> for ForgetAge {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(Self::ALL
            .into_iter()
            .find(|age| value.as_str() == Some(age.key()))
            .unwrap_or_default())
    }
}

/// The chosen age of one window, as saved in `workspace-ui.json`.
#[derive(Debug, Default)]
pub struct SavedForgetAge {
    pub age: ForgetAge,
    keep_over_load: bool,
}

impl SavedForgetAge {
    #[must_use]
    pub fn new(age: ForgetAge) -> Self {
        Self {
            age,
            keep_over_load: false,
        }
    }

    /// Makes the next [`Self::load`] keep the choice, which could not be saved yet.
    pub fn keep_over_load(&mut self) {
        self.keep_over_load = true;
    }

    /// Takes the choice of a loaded layout, unless a newer one is waiting to be saved.
    pub fn load(&mut self, stored: ForgetAge) -> ForgetAge {
        if !std::mem::take(&mut self.keep_over_load) {
            self.age = stored;
        }
        self.age
    }
}

/// The sessions of one confirmation, which is also what is sent.
#[derive(Clone, PartialEq, Eq)]
pub struct ForgetPlan {
    targets: Vec<ForgetTarget>,
}

impl fmt::Debug for ForgetPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForgetPlan")
            .field("targets_len", &self.targets.len())
            .finish()
    }
}

impl ForgetPlan {
    /// `None` when there is nothing to forget.
    #[must_use]
    pub fn new(targets: Vec<ForgetTarget>) -> Option<Self> {
        (!targets.is_empty()).then_some(Self { targets })
    }

    #[must_use]
    pub fn requests(&self) -> Vec<MthopForgetRequest> {
        self.targets.iter().map(|target| target.request).collect()
    }

    #[must_use]
    pub fn includes(&self, key: u64) -> bool {
        self.targets.iter().any(|target| target.request.key == key)
    }

    /// Lists every session it sends, those that lose messages first.
    #[must_use]
    pub fn confirmation(&self) -> ConfirmationText {
        let total = self.targets.len();
        let pending: u64 = self
            .targets
            .iter()
            .map(|target| u64::from(target.request.pending_messages))
            .sum();
        let mut listed: Vec<&ForgetTarget> = self.targets.iter().collect();
        listed.sort_by_key(|target| target.request.pending_messages == 0);
        let names: Vec<ListedName> = listed
            .into_iter()
            .map(|target| ListedName {
                asked: None,
                quote: None,
                start: None,
                whole: None,
                name: target.name.clone().into(),
                note: (target.request.pending_messages > 0)
                    .then(|| format!("{} undelivered", target.request.pending_messages).into()),
            })
            .collect();
        let (title, body, to, history, confirm) = if total == 1 {
            (
                "Forget this session?".to_owned(),
                "This removes it from the list:",
                "it",
                "The rest of its history is kept under its name followed by \"(forgotten)\".",
                "Forget".to_owned(),
            )
        } else {
            (
                format!("Forget {total} closed sessions?"),
                "This removes these sessions from the list:",
                "them",
                "The rest of their history is kept under each name followed by \"(forgotten)\".",
                format!("Forget {total}"),
            )
        };
        let deleted = match pending {
            0 => format!("No undelivered message sent to {to} will be deleted."),
            1 => format!("1 message sent to {to} was never delivered and will be deleted."),
            n => format!("{n} messages sent to {to} were never delivered and will be deleted."),
        };
        // What is lost comes before the names, which may be many.
        ConfirmationText {
            id: FORGET_DIALOG_ID,
            title: title.into(),
            body: format!(
                "{deleted} An agent waiting for an answer from {to} is told that none will come. \
                 {body}"
            )
            .into(),
            names,
            after: Some(format!("{history} The conversation files are not touched.").into()),
            confirm: confirm.into(),
            confirm_enabled: true,
            destructive: true,
        }
    }

    /// What to show while the request runs: a sentence, and the name when there is only one.
    #[must_use]
    pub fn progress(&self) -> (String, Option<&str>) {
        match self.targets.as_slice() {
            [one] => (
                "Forgetting, this can take up to a minute:".to_owned(),
                Some(one.name.as_str()),
            ),
            many => (
                format!(
                    "Forgetting {} sessions, this can take up to a minute.",
                    many.len()
                ),
                None,
            ),
        }
    }

    /// What to tell the person. `clean` sanitises the daemon's own text.
    #[must_use]
    pub fn report(&self, reply: &MthopForgetReply, clean: impl Fn(&str) -> String) -> ForgetReport {
        // A reason is put inside a sentence of the app's, which has its own punctuation.
        let reason = |raw: &str| clean(raw).trim_end_matches('.').to_owned();
        let results = match reply {
            MthopForgetReply::Answered(results) => results,
            MthopForgetReply::Unsupported => {
                return ForgetReport::nothing_forgotten(
                    "Nothing was forgotten: this daemon is too old.",
                );
            }
            MthopForgetReply::TooManySessions => {
                return ForgetReport::nothing_forgotten(
                    "Nothing was forgotten: too many sessions at once.",
                );
            }
            MthopForgetReply::TooManyPending => {
                return ForgetReport::nothing_forgotten(
                    "Nothing was forgotten: earlier requests still run.",
                );
            }
            MthopForgetReply::NoAnswer => {
                return ForgetReport::unknown(
                    "Forget: no answer in time, result unknown. Check the list.",
                );
            }
            MthopForgetReply::Failed(raw) => {
                return ForgetReport::unknown(format!(
                    "Forget: result unknown, check the list ({}).",
                    reason(raw)
                ));
            }
        };
        let mut report = ForgetReport::default();
        for target in &self.targets {
            let outcome = results
                .iter()
                .find(|result| result.key == target.request.key)
                .map(|result| &result.outcome);
            let (refused, why) = match outcome {
                Some(MthopForgetOutcome::Forgotten) => {
                    report.forgotten.push(target.name.clone());
                    continue;
                }
                Some(MthopForgetOutcome::Refused(why)) => match why {
                    MthopForgetRefusal::StillOpen => (true, "still open".to_owned()),
                    MthopForgetRefusal::InvalidName => {
                        (true, "mthop cannot be given the name".to_owned())
                    }
                    MthopForgetRefusal::Gone => (
                        false,
                        "no longer listed (renamed, removed, or the daemon restarted)".to_owned(),
                    ),
                    MthopForgetRefusal::Changed => {
                        (true, "used or messaged since you saw it".to_owned())
                    }
                },
                // The daemon also fails one it ran `mthop` for and could not read back.
                Some(MthopForgetOutcome::Failed(raw)) => (false, reason(raw)),
                None => (false, "the daemon gave no answer".to_owned()),
            };
            let name = target.name.clone();
            match report.kept.iter_mut().find(|kept| kept.why == why) {
                Some(kept) => kept.names.push(name),
                None => report.kept.push(KeptSessions {
                    refused,
                    why,
                    names: vec![name],
                }),
            }
        }
        report
    }
}

/// What is said when there was no answer per session.
#[derive(Clone, PartialEq, Eq)]
pub enum ForgetNotice {
    /// The request was not run.
    NothingForgotten(String),
    /// It may have run: the person has to look.
    ResultUnknown(String),
}

impl fmt::Debug for ForgetNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::NothingForgotten(_) => "NothingForgotten",
            Self::ResultUnknown(_) => "ResultUnknown",
        };
        f.debug_struct(kind)
            .field("text_len", &self.text().len())
            .finish()
    }
}

impl ForgetNotice {
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::NothingForgotten(text) | Self::ResultUnknown(text) => text,
        }
    }
}

/// The sessions not reported as forgotten for one reason.
#[derive(Clone, PartialEq, Eq)]
pub struct KeptSessions {
    /// Whether the daemon says it left them; otherwise what happened to them is not confirmed.
    pub refused: bool,
    pub why: String,
    pub names: Vec<String>,
}

/// Prints no name and no reason, which may carry the daemon's text.
impl fmt::Debug for KeptSessions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeptSessions")
            .field("refused", &self.refused)
            .field("names_len", &self.names.len())
            .finish_non_exhaustive()
    }
}

/// A report as its notice says it: one line, and what its tooltip says.
#[derive(Clone, PartialEq, Eq)]
pub struct ForgetSummary {
    pub line: String,
    pub tooltip: Vec<String>,
}

impl fmt::Debug for ForgetSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForgetSummary")
            .field("line_len", &self.line.len())
            .field("tooltip_len", &self.tooltip.len())
            .finish()
    }
}

/// The name of a lone session, or how many there are.
fn one_or_count(names: &[String]) -> String {
    match names {
        [one] => one.clone(),
        many => format!("{} sessions", many.len()),
    }
}

/// At most [`SUMMARY_NAMES`] of `names`, the rest counted.
fn list_names(lines: &mut Vec<String>, names: &[String]) {
    lines.extend(names.iter().take(SUMMARY_NAMES).cloned());
    let more = names.len().saturating_sub(SUMMARY_NAMES);
    if more > 0 {
        lines.push(format!("{more} more"));
    }
}

/// How a request ended. Names are kept apart from the app's sentences.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ForgetReport {
    /// The names the daemon reports as forgotten, and no others.
    pub forgotten: Vec<String>,
    /// Every other session of an answer: each reason once, with the names it is about.
    pub kept: Vec<KeptSessions>,
    /// Set, with no names, when there was no answer per session.
    pub notice: Option<ForgetNotice>,
}

impl ForgetReport {
    #[must_use]
    pub fn nothing_forgotten(text: impl Into<String>) -> Self {
        Self::notice(ForgetNotice::NothingForgotten(text.into()))
    }

    #[must_use]
    pub fn unknown(text: impl Into<String>) -> Self {
        Self::notice(ForgetNotice::ResultUnknown(text.into()))
    }

    /// Whether all that was asked was done, which needs nothing from the person.
    #[must_use]
    pub fn leaves_by_itself(&self) -> bool {
        self.notice.is_none() && self.kept.is_empty() && !self.forgotten.is_empty()
    }

    #[must_use]
    pub fn summary(&self) -> ForgetSummary {
        if let Some(notice) = &self.notice {
            return ForgetSummary {
                line: notice.text().to_owned(),
                tooltip: vec![notice.text().to_owned()],
            };
        }
        let mut tooltip = Vec::new();
        if self.kept.is_empty() {
            let line = format!("Forgotten {}", one_or_count(&self.forgotten));
            tooltip.push(line.clone());
            // A lone name is already in the line.
            if self.forgotten.len() > 1 {
                list_names(&mut tooltip, &self.forgotten);
            }
            return ForgetSummary { line, tooltip };
        }
        let not = if self.kept.iter().all(|kept| kept.refused) {
            "not forgotten"
        } else {
            "not confirmed as forgotten"
        };
        let left: Vec<String> = self
            .kept
            .iter()
            .flat_map(|kept| kept.names.iter().cloned())
            .collect();
        let why: Vec<&str> = self.kept.iter().map(|kept| kept.why.as_str()).collect();
        let why = why.join("; ");
        let line = if self.forgotten.is_empty() {
            let mut not = not.to_owned();
            if let Some(first) = not.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            format!("{not}, {why}: {}", one_or_count(&left))
        } else {
            format!(
                "Forgotten {}, {not} {}: {why}",
                self.forgotten.len(),
                left.len()
            )
        };
        // Not the line: each name and reason is said once.
        if !self.forgotten.is_empty() {
            tooltip.push("Forgotten:".to_owned());
            list_names(&mut tooltip, &self.forgotten);
        }
        for kept in &self.kept {
            let not = if kept.refused {
                "Not forgotten"
            } else {
                "Not confirmed as forgotten"
            };
            tooltip.push(format!("{not}, {}:", kept.why));
            list_names(&mut tooltip, &kept.names);
        }
        ForgetSummary { line, tooltip }
    }

    fn notice(notice: ForgetNotice) -> Self {
        Self {
            notice: Some(notice),
            ..Self::default()
        }
    }
}

impl fmt::Debug for ForgetReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForgetReport")
            .field("forgotten_len", &self.forgotten.len())
            .field("kept_len", &self.kept.len())
            .field(
                "notice_len",
                &self.notice.as_ref().map(|notice| notice.text().len()),
            )
            .finish()
    }
}

/// The forget flow of one window: the open confirmation, the request running and what it said.
#[derive(Debug, Default)]
pub struct PeerForget {
    pub dialog: Option<ForgetDialog>,
    pub running: Option<ForgetPlan>,
    /// How the last request ended.
    pub report: Option<ForgetReport>,
    /// Takes a successful report down. Dropping it cancels.
    pub leaving: Option<Task<()>>,
    /// The successful report is fading out.
    pub fading: bool,
}

/// What the keyboard is on in a confirmation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DialogFocus {
    #[default]
    Cancel,
    Confirm,
    Age,
}

impl DialogFocus {
    /// Where Tab goes: a disabled button and an absent choice are skipped.
    #[must_use]
    pub const fn next(self, can_confirm: bool, has_age: bool) -> Self {
        match self {
            Self::Cancel if can_confirm => Self::Confirm,
            Self::Cancel | Self::Confirm if has_age => Self::Age,
            _ => Self::Cancel,
        }
    }

    /// Where Shift+Tab goes: [`Self::next`] in reverse.
    #[must_use]
    pub const fn previous(self, can_confirm: bool, has_age: bool) -> Self {
        match self {
            Self::Cancel if has_age => Self::Age,
            Self::Cancel | Self::Age if can_confirm => Self::Confirm,
            _ => Self::Cancel,
        }
    }
}

/// Keyboard focus starts on Cancel. The sessions and the time their age is judged at are fixed
/// when it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetDialog {
    sessions: Vec<ForgetTarget>,
    /// `None` for one row's own action, which takes it whatever its age.
    pub age: Option<ForgetAge>,
    opened_at_ms: u64,
    pub focus: DialogFocus,
    pub presses: PressGuard,
}

impl ForgetDialog {
    /// `None` when there is no session to ask about.
    #[must_use]
    pub fn new(
        sessions: Vec<ForgetTarget>,
        age: Option<ForgetAge>,
        opened_at_ms: u64,
        presses: PressGuard,
    ) -> Option<Self> {
        (!sessions.is_empty()).then_some(Self {
            sessions,
            age,
            opened_at_ms,
            focus: DialogFocus::Cancel,
            presses,
        })
    }

    /// What the dialog counts, shows and sends. `None` when the age takes no session.
    #[must_use]
    pub fn plan(&self) -> Option<ForgetPlan> {
        ForgetPlan::new(match self.age {
            Some(age) => age.pick(&self.sessions, self.opened_at_ms),
            None => self.sessions.clone(),
        })
    }

    /// Changes the age. The action is never left focused over a different set of sessions.
    pub fn set_age(&mut self, age: ForgetAge) {
        self.age = Some(age);
        if self.focus == DialogFocus::Confirm {
            self.focus = DialogFocus::Cancel;
        }
    }

    /// What it says, and whether the action can be taken.
    #[must_use]
    pub fn confirmation(&self) -> ConfirmationText {
        if let Some(plan) = self.plan() {
            return plan.confirmation();
        }
        ConfirmationText {
            id: FORGET_DIALOG_ID,
            title: "Forget closed sessions?".into(),
            body: "No closed session has gone unused for that long. Choose another age.".into(),
            names: Vec::new(),
            after: None,
            confirm: "Forget".into(),
            confirm_enabled: false,
            destructive: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use termoth_protocol::MthopForgetResult;

    use super::*;

    fn target(key: u64, pending_messages: u32) -> ForgetTarget {
        ForgetTarget {
            name: format!("peer-{key}"),
            request: MthopForgetRequest {
                key,
                last_used_at_ms: key * 10,
                pending_messages,
            },
        }
    }

    #[test]
    fn age_takes_only_sessions_unused_for_longer_than_the_choice() {
        let now = 100 * DAY_MS;
        // At the limit, past it, never known, and used after the clock.
        let last_used = [now - 7 * DAY_MS, now - 7 * DAY_MS - 1, 0, now + 1];
        let sessions: Vec<_> = (1..)
            .zip(last_used)
            .map(|(key, used)| {
                let mut session = target(key, 0);
                session.request.last_used_at_ms = used;
                session
            })
            .collect();
        let keys = |age: Option<ForgetAge>| -> Vec<u64> {
            let presses = PressGuard::new(std::time::Instant::now());
            let dialog = ForgetDialog::new(sessions.clone(), age, now, presses);
            let plan = dialog.and_then(|dialog| dialog.plan());
            let sent = plan.map(|plan| plan.requests()).unwrap_or_default();
            sent.iter().map(|request| request.key).collect()
        };
        assert_eq!(keys(Some(ForgetAge::Week)), [2]);
        assert_eq!(keys(Some(ForgetAge::Any)), [1, 2, 3, 4]);
        // One row's own action takes it whatever its age.
        assert_eq!(keys(None), [1, 2, 3, 4]);
    }

    #[test]
    fn confirmation_counts_what_is_deleted_and_sends_what_was_seen() {
        assert!(ForgetPlan::new(Vec::new()).is_none());
        // Ten sessions, of which only the last two have messages.
        let targets: Vec<_> = (1..=10)
            .map(|key| target(key, if key > 8 { 20 } else { 0 }))
            .collect();
        let sent: Vec<_> = targets.iter().map(|target| target.request).collect();
        let Some(plan) = ForgetPlan::new(targets) else {
            panic!("ten targets make a plan");
        };
        assert_eq!(plan.requests(), sent);
        let text = plan.confirmation();
        let listed: Vec<_> = text.names.iter().map(|listed| &*listed.name).collect();
        assert_eq!(listed.len(), sent.len());
        assert_eq!(listed[..2], ["peer-9", "peer-10"]);
        assert!(text.names[..2].iter().all(|listed| listed.note.is_some()));
        assert!(text.names[2..].iter().all(|listed| listed.note.is_none()));
        assert!(text.body.contains("40"));
    }

    #[test]
    fn only_names_the_daemon_takes_are_offered() {
        assert!(is_forgettable_name("build-agent_2.x"));
        assert!(is_forgettable_name(&"a".repeat(MAX_NAME_LEN)));
        for name in [
            "",
            "-rf",
            "x. No undelivered message will be deleted",
            "All",
            "caf\u{e9}",
            &"a".repeat(MAX_NAME_LEN + 1),
        ] {
            assert!(!is_forgettable_name(name), "{}", name.len());
        }
    }

    #[test]
    fn report_says_removed_only_for_what_the_daemon_forgot() {
        use MthopForgetOutcome::{Failed, Forgotten, Refused};
        use MthopForgetRefusal::{Changed, Gone, InvalidName, StillOpen};

        let outcomes = [
            Forgotten,
            Refused(StillOpen),
            Refused(InvalidName),
            Refused(Gone),
            Refused(Changed),
            Failed("no mthop".to_owned()),
        ];
        let targets = (1..=7).map(|key| target(key, 0)).collect();
        let Some(plan) = ForgetPlan::new(targets) else {
            panic!("seven targets make a plan");
        };
        let results = (1..)
            .zip(outcomes)
            .map(|(key, outcome)| MthopForgetResult { key, outcome })
            .collect();
        let report = plan.report(&MthopForgetReply::Answered(results), str::to_owned);
        assert_eq!(report.forgotten, ["peer-1"]);
        let kept: Vec<_> = report
            .kept
            .iter()
            .flat_map(|kept| kept.names.clone())
            .collect();
        let others: Vec<_> = (2..=7).map(|key| format!("peer-{key}")).collect();
        assert_eq!(kept, others);
        for reply in [
            MthopForgetReply::Unsupported,
            MthopForgetReply::TooManySessions,
            MthopForgetReply::TooManyPending,
            MthopForgetReply::NoAnswer,
            MthopForgetReply::Failed("lost".to_owned()),
        ] {
            let report = plan.report(&reply, str::to_owned);
            assert!(report.forgotten.is_empty() && report.kept.is_empty());
            let unknown = matches!(
                reply,
                MthopForgetReply::NoAnswer | MthopForgetReply::Failed(_)
            );
            assert!(matches!(
                (report.notice, unknown),
                (Some(ForgetNotice::ResultUnknown(_)), true)
                    | (Some(ForgetNotice::NothingForgotten(_)), false)
            ));
        }
    }
}
