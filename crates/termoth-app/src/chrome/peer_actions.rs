//! What the person can do with an `mthop` peer: go to its pane, or forget a closed session.

use std::fmt;

use termoth_protocol::{MthopForgetOutcome, MthopForgetRefusal, MthopForgetRequest};

use crate::chrome::daemon_restart::ConfirmationText;
use crate::runtime::MthopForgetReply;

/// The longest name `mthop` takes; a longer one is cut in what the person reads.
const MAX_NAME_CHARS: usize = 64;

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
    pub fn new(mut targets: Vec<ForgetTarget>) -> Option<Self> {
        for target in &mut targets {
            if target.name.chars().count() > MAX_NAME_CHARS {
                target.name = target.name.chars().take(MAX_NAME_CHARS - 1).collect();
                target.name.push('…');
            }
        }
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

    #[must_use]
    pub fn confirmation(&self) -> ConfirmationText {
        let pending: u64 = self
            .targets
            .iter()
            .map(|target| u64::from(target.request.pending_messages))
            .sum();
        let (title, removed, history, confirm) = match self.targets.as_slice() {
            [one] => (
                format!("Forget \"{}\"?", one.name),
                "This removes the session from the list.".to_owned(),
                format!(
                    "The rest of its history is kept as \"{} (forgotten)\".",
                    one.name
                ),
                "Forget".to_owned(),
            ),
            many => {
                let mut names: Vec<&str> = many
                    .iter()
                    .take(MAX_NAMES_SHOWN)
                    .map(|target| target.name.as_str())
                    .collect();
                let more = format!("and {} more", many.len() - names.len());
                if many.len() > names.len() {
                    names.push(&more);
                }
                (
                    format!("Forget {} closed sessions?", many.len()),
                    format!(
                        "This removes these sessions from the list: {}.",
                        names.join(", ")
                    ),
                    "The rest of their history is kept as \"<name> (forgotten)\".".to_owned(),
                    format!("Forget {}", many.len()),
                )
            }
        };
        let to = if self.targets.len() == 1 {
            "it"
        } else {
            "them"
        };
        let deleted = match pending {
            0 => format!("No undelivered message sent to {to} will be deleted."),
            1 => format!("1 message sent to {to} was never delivered and will be deleted."),
            n => format!("{n} messages sent to {to} were never delivered and will be deleted."),
        };
        ConfirmationText {
            id: "forget-sessions",
            title: title.into(),
            body: format!("{removed} {deleted} {history} The conversation files are not touched.")
                .into(),
            confirm: confirm.into(),
        }
    }

    #[must_use]
    pub fn progress(&self) -> String {
        let what = match self.targets.as_slice() {
            [one] => one.name.clone(),
            many => format!("{} sessions", many.len()),
        };
        format!("Forgetting {what}… this can take up to a minute.")
    }

    /// What to tell the person, one line each. `clean` sanitises the daemon's own text.
    #[must_use]
    pub fn report(&self, reply: &MthopForgetReply, clean: impl Fn(&str) -> String) -> Vec<String> {
        let results = match reply {
            MthopForgetReply::Answered(results) => results,
            MthopForgetReply::Unsupported => {
                return vec![
                    "Nothing was forgotten: this daemon is too old to forget sessions.".to_owned(),
                ];
            }
            MthopForgetReply::TooManySessions => {
                return vec!["Nothing was forgotten: too many sessions in one request.".to_owned()];
            }
            MthopForgetReply::TooManyPending => {
                return vec![
                    "Nothing was forgotten: earlier forget requests are still running.".to_owned(),
                ];
            }
            MthopForgetReply::NoAnswer => {
                return vec![
                    "Forget sessions: the daemon did not answer in time, so the result is \
                     unknown. Check the list."
                        .to_owned(),
                ];
            }
            MthopForgetReply::Failed(reason) => {
                return vec![format!(
                    "Forget sessions: the result is unknown ({}). Check the list.",
                    clean(reason)
                )];
            }
        };
        self.targets
            .iter()
            .map(|target| {
                let outcome = results
                    .iter()
                    .find(|result| result.key == target.request.key)
                    .map(|result| &result.outcome);
                let line = match outcome {
                    Some(MthopForgetOutcome::Forgotten) => "forgotten.".to_owned(),
                    Some(MthopForgetOutcome::Refused(why)) => match why {
                        MthopForgetRefusal::StillOpen => {
                            "not forgotten, it is still open.".to_owned()
                        }
                        MthopForgetRefusal::InvalidName => {
                            "not forgotten, its name cannot be given to mthop.".to_owned()
                        }
                        MthopForgetRefusal::Gone => "not confirmed, it is no longer listed under \
                                                     this name (renamed, removed, or the daemon \
                                                     restarted)."
                            .to_owned(),
                        MthopForgetRefusal::Changed => {
                            "not forgotten, it was used or got more messages since you saw it."
                                .to_owned()
                        }
                    },
                    // The daemon also fails one it ran `mthop` for and could not read back.
                    Some(MthopForgetOutcome::Failed(reason)) => {
                        format!("not confirmed as forgotten: {}.", clean(reason))
                    }
                    None => "the daemon gave no answer for it.".to_owned(),
                };
                format!("{}: {line}", target.name)
            })
            .collect()
    }
}

/// The forget flow of one window: the open confirmation, the request running and what it said.
#[derive(Default)]
pub struct PeerForget {
    pub dialog: Option<ForgetDialog>,
    pub running: Option<ForgetPlan>,
    /// How the last request ended, one line each.
    pub report: Vec<String>,
}

impl fmt::Debug for PeerForget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerForget")
            .field("dialog", &self.dialog)
            .field("running", &self.running)
            .field("report_len", &self.report.len())
            .finish()
    }
}

/// Keyboard focus starts on Cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetDialog {
    pub plan: ForgetPlan,
    pub confirm_focused: bool,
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
        let targets = vec![target(1, 2), target(2, 3)];
        let sent: Vec<_> = targets.iter().map(|target| target.request).collect();
        let Some(plan) = ForgetPlan::new(targets) else {
            panic!("two targets make a plan");
        };
        assert_eq!(plan.requests(), sent);
        let body = plan.confirmation().body;
        assert!(body.contains("peer-1, peer-2") && body.contains("5 messages"));
        assert!(body.contains("conversation files are not touched"));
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
        let lines = plan.report(&MthopForgetReply::Answered(results), str::to_owned);
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[0], "peer-1: forgotten.");
        assert!(
            lines[1..]
                .iter()
                .all(|line| !line.ends_with(": forgotten."))
        );
        assert!(lines[5].contains("no mthop") && lines[6].starts_with("peer-7:"));
        for reply in [
            MthopForgetReply::Unsupported,
            MthopForgetReply::TooManySessions,
            MthopForgetReply::TooManyPending,
            MthopForgetReply::NoAnswer,
            MthopForgetReply::Failed("lost".to_owned()),
        ] {
            let lines = plan.report(&reply, str::to_owned);
            assert!(lines.len() == 1 && !lines[0].contains(": forgotten"));
            let unknown = matches!(
                reply,
                MthopForgetReply::NoAnswer | MthopForgetReply::Failed(_)
            );
            assert_eq!(lines[0].contains("unknown"), unknown);
        }
    }
}
