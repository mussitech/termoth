//! What the person can do with an `mthop` peer: go to its pane, or forget a closed session.

use std::fmt;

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

/// Names listed in a confirmation before the rest are only counted.
const MAX_NAMES_SHOWN: usize = 8;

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

    /// Lists the sessions that lose messages first.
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
            .take(MAX_NAMES_SHOWN)
            .map(|target| ListedName {
                name: target.name.clone().into(),
                note: (target.request.pending_messages > 0)
                    .then(|| format!("{} undelivered", target.request.pending_messages).into()),
            })
            .collect();
        let more =
            (total > names.len()).then(|| format!("and {} more", total - names.len()).into());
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
        ConfirmationText {
            id: "forget-sessions",
            title: title.into(),
            body: body.into(),
            names,
            more,
            after: Some(
                format!(
                    "{deleted} An agent waiting for an answer from {to} is told that none will \
                     come. {history} The conversation files are not touched."
                )
                .into(),
            ),
            confirm: confirm.into(),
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
                    "Nothing was forgotten: this daemon is too old to forget sessions.",
                );
            }
            MthopForgetReply::TooManySessions => {
                return ForgetReport::nothing_forgotten(
                    "Nothing was forgotten: too many sessions in one request.",
                );
            }
            MthopForgetReply::TooManyPending => {
                return ForgetReport::nothing_forgotten(
                    "Nothing was forgotten: earlier forget requests are still running.",
                );
            }
            MthopForgetReply::NoAnswer => {
                return ForgetReport::unknown(
                    "Forget sessions: the daemon did not answer in time, so the result is \
                     unknown. Check the list.",
                );
            }
            MthopForgetReply::Failed(raw) => {
                return ForgetReport::unknown(format!(
                    "Forget sessions: the result is unknown ({}). Check the list.",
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
            let sentence = match outcome {
                Some(MthopForgetOutcome::Forgotten) => {
                    report.forgotten.push(target.name.clone());
                    continue;
                }
                Some(MthopForgetOutcome::Refused(why)) => match why {
                    MthopForgetRefusal::StillOpen => "Not forgotten, still open:".to_owned(),
                    MthopForgetRefusal::InvalidName => {
                        "Not forgotten, mthop cannot be given this name:".to_owned()
                    }
                    MthopForgetRefusal::Gone => "Not confirmed, no longer listed under this name \
                                                 (renamed, removed, or the daemon restarted):"
                        .to_owned(),
                    MthopForgetRefusal::Changed => {
                        "Not forgotten, used or got more messages since you saw it:".to_owned()
                    }
                },
                // The daemon also fails one it ran `mthop` for and could not read back.
                Some(MthopForgetOutcome::Failed(raw)) => {
                    format!("Not confirmed as forgotten ({}):", reason(raw))
                }
                None => "The daemon gave no answer for:".to_owned(),
            };
            let name = target.name.clone();
            match report.kept.iter_mut().find(|(said, _)| *said == sentence) {
                Some((_, names)) => names.push(name),
                None => report.kept.push((sentence, vec![name])),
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

/// How a request ended. Names are kept apart from the app's sentences.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ForgetReport {
    /// The names the daemon reports as forgotten, and no others.
    pub forgotten: Vec<String>,
    /// Every other session of an answer: each sentence once, with the names it is about.
    pub kept: Vec<(String, Vec<String>)>,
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
}

/// Keyboard focus starts on Cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetDialog {
    pub plan: ForgetPlan,
    pub confirm_focused: bool,
    pub presses: PressGuard,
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
        assert_eq!(listed.len(), MAX_NAMES_SHOWN);
        assert_eq!(listed[..2], ["peer-9", "peer-10"]);
        assert!(text.names[..2].iter().all(|listed| listed.note.is_some()));
        assert!(text.names[2..].iter().all(|listed| listed.note.is_none()));
        assert!(text.more.is_some_and(|more| more.contains('2')));
        assert!(text.after.is_some_and(|after| after.contains("40")));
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
            .flat_map(|(_, names)| names.clone())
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
