//! Which waits become system notifications, and what they say.
//!
//! A notification shows on a locked screen and the system stores it, so it names the agent and the
//! workspace and nothing else: never a command, a question, a path or any terminal text.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use gpui::{SharedString, SystemNotification};
use termoth_protocol::{PaneId, PendingAskSummary};
use termoth_ui::SessionBadgeKind;

use crate::control_plane_state::is_ask_resolvable;

/// Notifications of their own in [`RATE_WINDOW`]; later waits share one.
const OWN_PER_WINDOW: usize = 3;
const RATE_WINDOW: Duration = Duration::from_secs(60);
/// A wait that comes back sooner than this, as after a reconnect, is the same one.
const FORGET_AFTER: Duration = Duration::from_secs(10);

const TAG_SUMMARY: &str = "termoth.more";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WaitKey {
    Approval(u64),
    Answer(PaneId),
}

/// One thing that waits for the person now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub key: WaitKey,
    pub pane: Option<PaneId>,
    pub agent: Option<SessionBadgeKind>,
    /// Already passed through the filter for text on screen.
    pub workspace: String,
}

/// The waits of now: one for each approval, and one for each terminal in `answering`, whose agent
/// waits for an answer. Only an ask's ids are read, never its text.
pub fn waits(
    asks: &[PendingAskSummary],
    answering: &[PaneId],
    mut describe: impl FnMut(Option<PaneId>) -> (Option<SessionBadgeKind>, String),
) -> Vec<Wait> {
    let approvals = asks
        .iter()
        .filter(|ask| is_ask_resolvable(ask))
        .filter_map(|ask| Some((WaitKey::Approval(ask.approval_id?.0), ask.pane_id)));
    let answers = answering
        .iter()
        .map(|&pane| (WaitKey::Answer(pane), Some(pane)));
    approvals
        .chain(answers)
        .map(|(key, pane)| {
            let (agent, workspace) = describe(pane);
            Wait {
                key,
                pane,
                agent,
                workspace,
            }
        })
        .collect()
}

#[derive(Debug)]
pub enum Notice {
    Show(SystemNotification),
    Dismiss(SharedString),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Posted {
    No,
    Own,
    Joined,
}

#[derive(Debug)]
struct Known {
    pane: Option<PaneId>,
    posted: Posted,
    gone_at: Option<Instant>,
}

/// The waits already seen, so that none is told twice.
#[derive(Debug, Default)]
pub struct Notifier {
    known: HashMap<WaitKey, Known>,
    sent: VecDeque<Instant>,
    summary_shown: bool,
}

impl Notifier {
    /// Takes every wait of now. A new one is told only when `may_send`; one seen otherwise is
    /// never told later.
    pub fn update(&mut self, now: Instant, waits: &[Wait], may_send: bool) -> Vec<Notice> {
        let mut notices = Vec::new();
        self.known.retain(|_, known| {
            known
                .gone_at
                .is_none_or(|gone| now.duration_since(gone) < FORGET_AFTER)
        });
        while self
            .sent
            .front()
            .is_some_and(|&sent| now.duration_since(sent) >= RATE_WINDOW)
        {
            self.sent.pop_front();
        }
        let present: HashSet<WaitKey> = waits.iter().map(|wait| wait.key).collect();
        for (&key, known) in &mut self.known {
            if known.gone_at.is_none() && !present.contains(&key) {
                known.gone_at = Some(now);
                withdraw(key, known, &mut notices);
            }
        }
        // An approval says more than the wait it causes in its own terminal.
        let approving: HashSet<PaneId> = waits
            .iter()
            .filter(|wait| matches!(wait.key, WaitKey::Approval(_)))
            .filter_map(|wait| wait.pane)
            .collect();
        for wait in waits {
            let covered = matches!(wait.key, WaitKey::Answer(pane) if approving.contains(&pane));
            if let Some(known) = self.known.get_mut(&wait.key) {
                known.gone_at = None;
                if covered {
                    withdraw(wait.key, known, &mut notices);
                }
                continue;
            }
            let posted = if covered || !may_send {
                Posted::No
            } else if self.sent.len() < OWN_PER_WINDOW {
                self.sent.push_back(now);
                notices.push(Notice::Show(one(wait)));
                Posted::Own
            } else {
                if !self.summary_shown {
                    self.summary_shown = true;
                    notices.push(Notice::Show(summary()));
                }
                Posted::Joined
            };
            let known = Known {
                pane: wait.pane,
                posted,
                gone_at: None,
            };
            self.known.insert(wait.key, known);
        }
        if self.summary_shown && !self.known.values().any(|k| k.posted == Posted::Joined) {
            self.summary_shown = false;
            notices.push(Notice::Dismiss(TAG_SUMMARY.into()));
        }
        notices
    }

    /// Forgets everything and takes back what is shown, for a setting turned off.
    pub fn clear(&mut self) -> Vec<Notice> {
        let notices = self.update(Instant::now(), &[], false);
        self.known.clear();
        notices
    }
}

fn withdraw(key: WaitKey, known: &mut Known, notices: &mut Vec<Notice>) {
    if known.posted == Posted::Own {
        notices.push(Notice::Dismiss(tag(key, known.pane)));
    }
    known.posted = Posted::No;
}

fn tag(key: WaitKey, pane: Option<PaneId>) -> SharedString {
    let pane = pane.map_or(0, |pane| pane.0);
    match key {
        WaitKey::Approval(id) => format!("termoth.approval.{id}.{pane}").into(),
        WaitKey::Answer(_) => format!("termoth.wait.{pane}").into(),
    }
}

/// The terminal a clicked notification is about; `None` for the shared one.
#[must_use]
pub fn pane_of_tag(tag: &str) -> Option<PaneId> {
    let pane = tag.rsplit('.').next()?.parse().ok()?;
    (pane != 0).then_some(PaneId(pane))
}

fn one(wait: &Wait) -> SystemNotification {
    let agent = match wait.agent {
        Some(SessionBadgeKind::Claude) => "Claude",
        Some(SessionBadgeKind::Antigravity) => "Antigravity",
        Some(SessionBadgeKind::Codex) => "Codex",
        _ => "An agent",
    };
    let title = match wait.key {
        WaitKey::Approval(_) => format!("{agent} needs your approval"),
        WaitKey::Answer(_) => format!("{agent} is waiting for you"),
    };
    // Some Linux notification services read the body as markup.
    let body = if cfg!(target_os = "linux") {
        wait.workspace.replace(['<', '>', '&'], " ")
    } else {
        wait.workspace.clone()
    };
    notification(tag(wait.key, wait.pane), title.into(), body.into())
}

fn summary() -> SystemNotification {
    notification(
        TAG_SUMMARY.into(),
        "More agents need you".into(),
        "Open Termoth to see them.".into(),
    )
}

fn notification(tag: SharedString, title: SharedString, body: SharedString) -> SystemNotification {
    SystemNotification {
        tag,
        title,
        body,
        // No button: a notification never approves or denies anything.
        actions: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termoth_protocol::{ApprovalId, ApprovalRiskLevel, PendingAskPriority, PendingAskSource};

    #[test]
    fn a_notification_never_holds_the_command() {
        let command = "deploy --password hunter2 /srv/private";
        let ask = PendingAskSummary {
            ask_id: "approval-7".to_owned(),
            priority: PendingAskPriority::P0Critical,
            source: PendingAskSource::HookApproval,
            pane_id: Some(PaneId(3)),
            approval_id: Some(ApprovalId(7)),
            payload_sha256: Some([1; 32]),
            title: command.to_owned(),
            detail: command.to_owned(),
            risk_level: ApprovalRiskLevel::Critical,
            created_at_ms: 1,
        };
        let waits = waits(&[ask], &[PaneId(4)], |_| (None, "api".to_owned()));
        let notices = Notifier::default().update(Instant::now(), &waits, true);
        assert_eq!(notices.len(), 2);
        for notice in notices {
            let text = format!("{notice:?}");
            for word in command.split_whitespace() {
                assert!(!text.contains(word), "{text}");
            }
        }
    }
}
