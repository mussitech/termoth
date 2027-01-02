//! Which waits become system notifications, and what they say.
//!
//! A notification shows on a locked screen and the system stores it, so it names the agent and the
//! workspace and nothing else: never a command, a question, a path or any terminal text.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{SharedString, SystemNotification};
use serde::{Deserialize, Serialize};
use termoth_protocol::{PaneId, PendingAskSummary};
use termoth_ui::SessionBadgeKind;

use crate::control_plane_state::is_ask_resolvable;

/// Notifications of their own in [`RATE_WINDOW_MS`]; later waits share one.
const OWN_PER_WINDOW: usize = 3;
const RATE_WINDOW_MS: u64 = 60_000;
/// After a new connection, a wait known from before has this long to show up again: what the
/// agents say and which process is an agent arrive after the list of asks.
const REJOIN: Duration = Duration::from_secs(10);
/// A wait that an approval covered is looked at this long after the approval ends, as the
/// agent's report of it is read again only every few seconds.
const UNCOVERED: Duration = Duration::from_secs(5);
/// How often a wait held back by the limit is tried again.
const RETRY: Duration = Duration::from_secs(1);
/// Longest what one window told keeps the others from telling it. All of them learn of a wait at
/// about the same time, so a short life is enough.
const TOLD_KEPT_MS: u64 = 10_000;
/// Characters of a workspace name a notification shows.
const MAX_BODY_CHARS: usize = 60;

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
    /// When a wait for an answer began, by the daemon's clock, where the agent said. It tells
    /// two waits of one terminal apart.
    pub began: Option<u64>,
}

/// The waits of now: one for each approval, and one for each terminal in `answering`, whose agent
/// waits for an answer, with [`Wait::began`]. Only an ask's ids are read, never its text.
pub fn waits(
    asks: &[PendingAskSummary],
    answering: &[(PaneId, Option<u64>)],
    mut describe: impl FnMut(Option<PaneId>) -> (Option<SessionBadgeKind>, String),
) -> Vec<Wait> {
    let approvals = asks
        .iter()
        .filter(|ask| is_ask_resolvable(ask))
        .filter_map(|ask| Some((WaitKey::Approval(ask.approval_id?.0), ask.pane_id, None)));
    let answers = answering
        .iter()
        .map(|&(pane, began)| (WaitKey::Answer(pane), Some(pane), began));
    approvals
        .chain(answers)
        .map(|(key, pane, began)| {
            let (agent, workspace) = describe(pane);
            Wait {
                key,
                pane,
                agent,
                workspace,
                began,
            }
        })
        .collect()
}

#[derive(Debug)]
pub enum Notice {
    Show(SystemNotification),
    Dismiss(SharedString),
}

/// A wait a window sent a notification for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    tag: String,
    began: Option<u64>,
    at: u64,
    window: u32,
}

/// What the windows sent: when, for the limit of each minute, and for which waits, so that no
/// other window sends the same.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    own: Vec<u64>,
    shared: Option<u64>,
    #[serde(default)]
    told: Vec<Told>,
}

impl Ledger {
    /// A time later than `now` means the clock was set back, and counts no more.
    fn recent(sent: u64, now: u64) -> bool {
        sent <= now && now - sent < RATE_WINDOW_MS
    }

    fn take_own(&mut self, now: u64) -> bool {
        self.own.retain(|&sent| Self::recent(sent, now));
        let free = self.own.len() < OWN_PER_WINDOW;
        if free {
            self.own.push(now);
        }
        free
    }

    fn take_shared(&mut self, now: u64) -> bool {
        let free = !self.shared.is_some_and(|sent| Self::recent(sent, now));
        if free {
            self.shared = Some(now);
        }
        free
    }

    fn fresh(at: u64, now: u64) -> bool {
        now.checked_sub(at).is_some_and(|age| age <= TOLD_KEPT_MS)
    }

    /// Whether a window other than `window` has just sent this wait.
    #[must_use]
    pub fn told_by_other(&self, tag: &str, began: Option<u64>, now: u64, window: u32) -> bool {
        self.told.iter().any(|told| {
            told.tag == tag
                && told.began == began
                && told.window != window
                && Self::fresh(told.at, now)
        })
    }

    pub fn note(&mut self, tag: &str, began: Option<u64>, now: u64, window: u32) {
        self.forget(tag, window);
        self.told.retain(|told| Self::fresh(told.at, now));
        self.told.push(Told {
            tag: tag.to_owned(),
            began,
            at: now,
            window,
        });
    }

    fn forget(&mut self, tag: &str, window: u32) {
        self.told
            .retain(|told| told.tag != tag || told.window != window);
    }

    pub fn forget_told(&mut self) {
        self.told.clear();
    }
}

/// What the windows of Termoth decide together, as each is a process of its own.
pub trait Judge {
    /// Whether the setting is still on and no window of Termoth is in front.
    fn may_send(&mut self) -> bool;
    /// What tells this window apart in the ledger.
    fn window(&self) -> u32;
    /// The time for the ledger, which the windows share.
    fn unix_ms(&mut self) -> u64;
    fn ledger(&mut self) -> &mut Ledger;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Posted {
    /// Seen in front, or told by another window: never told here.
    Seen,
    /// To be told from this time on.
    Pending(Instant),
    /// An approval in its terminal says more.
    Covered,
    Own,
    Joined,
}

#[derive(Debug)]
struct Known {
    pane: Option<PaneId>,
    posted: Posted,
    /// Known from an earlier connection and not seen on this one yet.
    carried: bool,
}

/// The daemon run and what waits in it: ids start over in each run.
type Identity = (u64, WaitKey);

/// The waits that go on, so that none is told twice. One that ends is forgotten, so the next in
/// the same terminal is a new one.
#[derive(Debug, Default)]
pub struct Notifier {
    known: HashMap<Identity, Known>,
    connection: Option<u64>,
    /// `None` until a connection is known.
    rejoin_until: Option<Instant>,
    /// The daemon run of the shared notification on screen, and when it was sent.
    summary: Option<(u64, Instant)>,
}

impl Notifier {
    /// Takes every wait of now, from a connection that has listed its asks.
    pub fn update(
        &mut self,
        now: Instant,
        run: u64,
        connection: u64,
        waits: &[Wait],
        judge: &mut impl Judge,
    ) -> Vec<Notice> {
        let mut notices = Vec::new();
        if self.connection != Some(connection) {
            self.connection = Some(connection);
            self.rejoin_until = Some(now + REJOIN);
            for known in self.known.values_mut() {
                known.carried = true;
            }
        }
        let present: HashSet<WaitKey> = waits.iter().map(|wait| wait.key).collect();
        let rejoining = self.rejoin_until.is_some_and(|until| now < until);
        self.known.retain(|&(of, key), known| {
            let stays = of == run && (present.contains(&key) || (known.carried && rejoining));
            if !stays {
                withdraw((of, key), known, judge, &mut notices);
            }
            stays
        });
        // The shared one of a daemon run that is over.
        if self.summary.is_some_and(|(of, _)| of != run) {
            self.end_summary(&mut notices);
        }
        // An approval says more than the wait it causes in its own terminal.
        let approving: HashSet<PaneId> = waits
            .iter()
            .filter(|wait| matches!(wait.key, WaitKey::Approval(_)))
            .filter_map(|wait| wait.pane)
            .collect();
        for wait in waits {
            let identity = (run, wait.key);
            let mut known = self.known.remove(&identity).unwrap_or(Known {
                pane: wait.pane,
                posted: Posted::Pending(now),
                carried: false,
            });
            known.carried = false;
            let covered = matches!(wait.key, WaitKey::Answer(pane) if approving.contains(&pane));
            if covered {
                if known.posted != Posted::Seen {
                    withdraw(identity, &known, judge, &mut notices);
                    known.posted = Posted::Covered;
                }
            } else {
                if known.posted == Posted::Covered {
                    known.posted = Posted::Pending(now + UNCOVERED);
                }
                if let Posted::Pending(from) = known.posted {
                    known.posted = self.tell(now, from, run, wait, judge, &mut notices);
                }
            }
            self.known.insert(identity, known);
        }
        if !self.known.values().any(|k| k.posted == Posted::Joined) {
            self.end_summary(&mut notices);
        }
        notices
    }

    /// Takes back the shared notification, if this window sent one.
    fn end_summary(&mut self, notices: &mut Vec<Notice>) {
        if let Some((run, _)) = self.summary.take() {
            notices.push(Notice::Dismiss(summary_tag(run)));
        }
    }

    /// What becomes of a wait to be told from `from` on.
    fn tell(
        &mut self,
        now: Instant,
        from: Instant,
        run: u64,
        wait: &Wait,
        judge: &mut impl Judge,
        notices: &mut Vec<Notice>,
    ) -> Posted {
        // Not asked before its time: asking reads files, and this runs for each daemon event.
        if now < from {
            return Posted::Pending(from);
        }
        if !judge.may_send() {
            return Posted::Seen;
        }
        let tag = tag(run, wait.key, wait.pane);
        let (window, unix_ms) = (judge.window(), judge.unix_ms());
        let ledger = judge.ledger();
        if ledger.told_by_other(&tag, wait.began, unix_ms, window) {
            return Posted::Seen;
        }
        let posted = if ledger.take_own(unix_ms) {
            notices.push(Notice::Show(one(tag.clone(), wait)));
            Posted::Own
        } else if self.summary.is_some_and(|(_, sent)| sent == now) {
            // Those that go over the limit together share the one sent for them.
            Posted::Joined
        } else if ledger.take_shared(unix_ms) {
            self.summary = Some((run, now));
            notices.push(Notice::Show(summary(summary_tag(run))));
            Posted::Joined
        } else {
            // Told when the minute has passed, if it still waits.
            return Posted::Pending(now + RETRY);
        };
        ledger.note(&tag, wait.began, unix_ms, window);
        posted
    }

    /// Forgets everything and takes back what is shown.
    pub fn clear(&mut self, judge: &mut impl Judge) -> Vec<Notice> {
        let mut notices = Vec::new();
        for (identity, known) in self.known.drain() {
            withdraw(identity, &known, judge, &mut notices);
        }
        self.end_summary(&mut notices);
        notices
    }
}

/// Lets go of the wait. Only the window that told it takes it back.
fn withdraw(
    (run, key): Identity,
    known: &Known,
    judge: &mut impl Judge,
    notices: &mut Vec<Notice>,
) {
    if !matches!(known.posted, Posted::Own | Posted::Joined) {
        return;
    }
    let tag = tag(run, key, known.pane);
    // A next wait in that terminal is not held back by this one.
    let window = judge.window();
    judge.ledger().forget(&tag, window);
    if known.posted == Posted::Own {
        notices.push(Notice::Dismiss(tag));
    }
}

fn summary_tag(run: u64) -> SharedString {
    format!("termoth.more.{run}").into()
}

fn tag(run: u64, key: WaitKey, pane: Option<PaneId>) -> SharedString {
    let pane = pane.map_or(0, |pane| pane.0);
    match key {
        WaitKey::Approval(id) => format!("termoth.approval.{run}.{id}.{pane}").into(),
        WaitKey::Answer(_) => format!("termoth.wait.{run}.{pane}").into(),
    }
}

/// What a clicked notification is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clicked {
    /// The shared one.
    More { run: u64 },
    Wait {
        run: u64,
        pane: Option<PaneId>,
        approval: bool,
    },
}

/// `None` for a tag this version did not write.
#[must_use]
pub fn clicked(tag: &str) -> Option<Clicked> {
    let parts: Vec<&str> = tag.split('.').collect();
    if let ["termoth", "more", run] = parts.as_slice() {
        return run.parse().ok().map(|run| Clicked::More { run });
    }
    let (run, pane, approval) = match parts.as_slice() {
        ["termoth", "approval", run, _, pane] => (run, pane, true),
        ["termoth", "wait", run, pane] => (run, pane, false),
        _ => return None,
    };
    let pane: u64 = pane.parse().ok()?;
    Some(Clicked::Wait {
        run: run.parse().ok()?,
        pane: (pane != 0).then_some(PaneId(pane)),
        approval,
    })
}

fn one(tag: SharedString, wait: &Wait) -> SystemNotification {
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
    let mut body = wait.workspace.clone();
    if body.chars().count() > MAX_BODY_CHARS {
        body = body
            .chars()
            .take(MAX_BODY_CHARS - 1)
            .chain(['\u{2026}'])
            .collect();
    }
    // Some Linux notification services read the body as markup.
    if cfg!(target_os = "linux") {
        body = body.replace(['<', '>', '&'], " ");
    }
    notification(tag, title.into(), body.into())
}

fn summary(tag: SharedString) -> SystemNotification {
    notification(
        tag,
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

    /// One window alone, with none in front.
    #[derive(Default)]
    struct Alone(Ledger, u64);

    impl Judge for Alone {
        fn may_send(&mut self) -> bool {
            true
        }

        fn window(&self) -> u32 {
            1
        }

        fn unix_ms(&mut self) -> u64 {
            self.1
        }

        fn ledger(&mut self) -> &mut Ledger {
            &mut self.0
        }
    }

    /// `ms` after `start`, on both clocks.
    fn at(judge: &mut Alone, start: Instant, ms: u64) -> Instant {
        judge.1 = ms;
        start + Duration::from_millis(ms)
    }

    fn answering(panes: &[u64]) -> Vec<Wait> {
        let panes: Vec<_> = panes.iter().map(|&pane| (PaneId(pane), None)).collect();
        waits(&[], &panes, |_| (None, "api".to_owned()))
    }

    fn shown(notices: &[Notice]) -> Vec<&str> {
        notices
            .iter()
            .filter_map(|notice| match notice {
                Notice::Show(notification) => Some(notification.tag.as_ref()),
                Notice::Dismiss(_) => None,
            })
            .collect()
    }

    #[test]
    fn a_reconnect_neither_loses_nor_repeats_an_open_wait() {
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        let start = Instant::now();
        let open = answering(&[1]);
        assert_eq!(
            shown(&notifier.update(at(&mut judge, start, 0), 7, 1, &open, &mut judge)).len(),
            1
        );
        // The new connection lists its asks before it knows of the report.
        assert!(
            notifier
                .update(at(&mut judge, start, 100_000), 7, 2, &[], &mut judge)
                .is_empty()
        );
        assert!(
            notifier
                .update(at(&mut judge, start, 102_000), 7, 2, &open, &mut judge)
                .is_empty()
        );
    }

    #[test]
    fn a_second_wait_in_a_terminal_is_told_at_once() {
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        let start = Instant::now();
        let open = answering(&[1]);
        notifier.update(at(&mut judge, start, 0), 7, 1, &open, &mut judge);
        notifier.update(at(&mut judge, start, 1_000), 7, 1, &[], &mut judge);
        assert_eq!(
            shown(&notifier.update(at(&mut judge, start, 2_000), 7, 1, &open, &mut judge)).len(),
            1
        );
    }

    #[test]
    fn the_limit_covers_the_shared_one_and_a_later_wait_is_still_told() {
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        let start = Instant::now();
        let first = answering(&[1, 2, 3, 4, 5]);
        let sent = notifier.update(at(&mut judge, start, 0), 7, 1, &first, &mut judge);
        assert_eq!(shown(&sent).len(), 4);
        notifier.update(at(&mut judge, start, 1_000), 7, 1, &[], &mut judge);
        let later = answering(&[6, 7, 8, 9]);
        assert!(
            shown(&notifier.update(at(&mut judge, start, 2_000), 7, 1, &later, &mut judge))
                .is_empty()
        );
        let sent = notifier.update(at(&mut judge, start, 61_000), 7, 1, &later, &mut judge);
        assert_eq!(shown(&sent).len(), 4);
    }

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
        let waits = waits(&[ask], &[(PaneId(4), None)], |_| (None, "api".to_owned()));
        let notices =
            Notifier::default().update(Instant::now(), 7, 1, &waits, &mut Alone::default());
        assert_eq!(notices.len(), 2);
        for notice in notices {
            let text = format!("{notice:?}");
            for word in command.split_whitespace() {
                assert!(!text.contains(word), "{text}");
            }
        }
    }
}
