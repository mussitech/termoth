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

/// Notifications of their own in [`RATE_WINDOW_MS`], for approvals and again for answers; later
/// waits of each kind share one.
const OWN_PER_WINDOW: usize = 9;
/// Of those, kept for terminals not yet told in that time.
const KEPT_FOR_NEW: usize = 3;
/// Times one terminal is told in that time, for each kind.
const PER_PANE: usize = 3;
const RATE_WINDOW_MS: u64 = 60_000;
/// After a new connection, a wait known from before has this long to show up again: what the
/// agents say and which process is an agent arrive after the list of asks.
const REJOIN: Duration = Duration::from_secs(10);
/// A wait that an approval covered is looked at this long after the approval ends, as the
/// agent's report of it is read again only every few seconds.
const UNCOVERED: Duration = Duration::from_secs(5);
/// How often a wait not yet decided is looked at again, and one told is checked to still be held.
const RETRY: Duration = Duration::from_secs(1);
/// Longest a wait for an answer is held for the daemon to say when it began, which is read every
/// two seconds.
const NAMED: Duration = Duration::from_secs(4);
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
    /// What tells this wait from another with the same key: for an answer, when it began by the
    /// daemon's clock, where known. An approval's id is enough.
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
        .filter_map(|ask| Some((WaitKey::Approval(ask.approval_id?.0), ask.pane_id, Some(0))));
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

/// What a wait took of its minute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Spent {
    at: u64,
    pane: Option<u64>,
    /// Approvals and answers have a limit each.
    approval: bool,
    /// A notification of its own, not a part in the shared one.
    own: bool,
}

/// The last window that sent a notification, by its tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    tag: String,
    began: Option<u64>,
    window: u32,
    /// The shared notification stands for it.
    #[serde(default)]
    joined: bool,
}

/// What the windows sent: when, for the limit of each minute, and what each notification on
/// screen stands for, so that no other window sends the same.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    spent: Vec<Spent>,
    #[serde(default)]
    told: Vec<Told>,
}

impl Ledger {
    /// A time later than `now` means the clock was set back, and counts no more.
    fn recent(sent: u64, now: u64) -> bool {
        sent <= now && now - sent < RATE_WINDOW_MS
    }

    /// Takes a notification of its own for a wait of `pane`, `true`, or a part in the shared one,
    /// `false`. `None` once the terminal has had [`PER_PANE`] of this kind in the last minute, so
    /// that one that repeats leaves the others theirs, or while nothing is left. `together` is
    /// whether the shared one was just sent. Approvals without a terminal count as one: nothing in
    /// an ask tells their agents apart.
    fn spend(
        &mut self,
        now: u64,
        pane: Option<PaneId>,
        approval: bool,
        together: bool,
    ) -> Option<bool> {
        let pane = pane.map(|pane| pane.0);
        self.spent.retain(|spent| Self::recent(spent.at, now));
        let of_kind = || self.spent.iter().filter(|spent| spent.approval == approval);
        let had = of_kind().filter(|spent| spent.pane == pane).count();
        if had >= PER_PANE {
            return None;
        }
        let open = if had == 0 {
            OWN_PER_WINDOW
        } else {
            OWN_PER_WINDOW - KEPT_FOR_NEW
        };
        let own = of_kind().filter(|spent| spent.own).count() < open;
        if !own && !together && of_kind().any(|spent| !spent.own) {
            return None;
        }
        self.spent.push(Spent {
            at: now,
            pane,
            approval,
            own,
        });
        Some(own)
    }

    /// Whether a window other than `window` sent this very wait. One whose start is not known is
    /// like no other.
    #[must_use]
    pub fn told_by_other(&self, tag: &str, began: Option<u64>, window: u32) -> bool {
        began.is_some()
            && self
                .told
                .iter()
                .any(|told| told.tag == tag && told.began == began && told.window != window)
    }

    /// The window that sent `tag` last and has not taken it back.
    #[must_use]
    pub fn sender(&self, tag: &str) -> Option<u32> {
        self.told
            .iter()
            .find(|told| told.tag == tag)
            .map(|told| told.window)
    }

    pub fn note(&mut self, tag: &str, began: Option<u64>, window: u32, joined: bool) {
        self.told.retain(|told| told.tag != tag);
        self.told.push(Told {
            tag: tag.to_owned(),
            began,
            window,
            joined,
        });
    }

    /// Whether the shared notification stands for a wait another window put in it.
    fn joined_by_other(&self, window: u32) -> bool {
        self.told
            .iter()
            .any(|told| told.joined && told.window != window)
    }

    fn forget(&mut self, tag: &str, window: u32) {
        self.told
            .retain(|told| told.tag != tag || told.window != window);
    }

    /// Drops what windows that are gone sent.
    pub fn retain_windows(&mut self, mut lives: impl FnMut(u32) -> bool) {
        self.told.retain(|told| lives(told.window));
    }

    pub fn forget_told(&mut self) {
        self.told.clear();
    }
}

/// What a window may do now with a wait it has not told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Send,
    /// A window of Termoth is in front, and was after the wait was seen.
    Seen,
    /// No proof either way yet.
    Later,
}

/// What the windows of Termoth decide together, as each is a process of its own.
pub trait Judge {
    /// For a wait of the terminal `pane` that this window first saw at `since_ms`.
    fn look(&mut self, since_ms: u64, pane: Option<PaneId>) -> Look;
    /// What tells this window apart in the ledger.
    fn window(&self) -> u32;
    /// The time for the ledger, which the windows share.
    fn unix_ms(&mut self) -> u64;
    fn ledger(&mut self) -> &mut Ledger;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Posted {
    /// Seen in front: never told here.
    Seen,
    /// To be told from this time on.
    Pending(Instant),
    /// An approval in its terminal says more.
    Covered,
    /// Told, by this window alone, in the shared one or by another window. Looked at again from
    /// this time on, as the notification that holds it may be taken back.
    Own(Instant),
    Joined(Instant),
    Other(Instant),
}

#[derive(Debug)]
struct Known {
    pane: Option<PaneId>,
    began: Option<u64>,
    posted: Posted,
    /// Known from an earlier connection and not seen on this one yet.
    carried: bool,
    first: Instant,
    /// Since when a window in front proves that the wait was seen.
    since_ms: u64,
}

impl Known {
    /// Whether `began` is of a wait other than this one. Once this one was told without a start,
    /// any start is; seen without one, a start that was still on the way is its own.
    fn is_over(&self, now: Instant, began: Option<u64>) -> bool {
        match (self.began, began) {
            (Some(mine), Some(theirs)) => mine != theirs,
            (None, Some(_)) => match self.posted {
                Posted::Pending(_) | Posted::Covered => false,
                Posted::Seen => now >= self.first + NAMED,
                _ => true,
            },
            (_, None) => false,
        }
    }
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
            self.end_summary(true, judge, &mut notices);
        }
        // An approval says more than the wait it causes in its own terminal.
        let approving: HashSet<PaneId> = waits
            .iter()
            .filter(|wait| matches!(wait.key, WaitKey::Approval(_)))
            .filter_map(|wait| wait.pane)
            .collect();
        for wait in waits {
            let identity = (run, wait.key);
            // What takes back the notification of the wait before, unless a new one replaces it.
            let mut replaced = Vec::new();
            let mut known = match self.known.remove(&identity) {
                Some(known) if !known.is_over(now, wait.began) => known,
                old => {
                    if let Some(old) = old {
                        withdraw(identity, &old, judge, &mut replaced);
                    }
                    Known {
                        pane: wait.pane,
                        began: None,
                        posted: Posted::Pending(now),
                        carried: false,
                        first: now,
                        since_ms: judge.unix_ms(),
                    }
                }
            };
            known.carried = false;
            known.began = wait.began.or(known.began);
            let covered = matches!(wait.key, WaitKey::Answer(pane) if approving.contains(&pane));
            if covered {
                if known.posted != Posted::Seen {
                    withdraw(identity, &known, judge, &mut notices);
                    known.posted = Posted::Covered;
                }
            } else {
                if known.posted == Posted::Covered {
                    known.posted = Posted::Pending(now + UNCOVERED);
                    known.since_ms = judge.unix_ms();
                }
                check_held(now, identity, &mut known, judge);
                if let Posted::Pending(from) = known.posted {
                    let (posted, notice) = self.tell(now, from, wait, &known, run, judge);
                    known.posted = posted;
                    notices.extend(notice);
                }
            }
            if !matches!(known.posted, Posted::Own(_)) {
                notices.append(&mut replaced);
            }
            self.known.insert(identity, known);
        }
        if !self
            .known
            .values()
            .any(|known| matches!(known.posted, Posted::Joined(_)))
        {
            self.end_summary(false, judge, &mut notices);
        }
        notices
    }

    /// Takes back the shared notification, unless another window has sent it since. Where it also
    /// stands for a wait of another window it stays, to be looked at again, unless `over`.
    fn end_summary(&mut self, over: bool, judge: &mut impl Judge, notices: &mut Vec<Notice>) {
        let Some((run, _)) = self.summary else {
            return;
        };
        let (tag, window) = (summary_tag(run), judge.window());
        let ledger = judge.ledger();
        if ledger.sender(&tag) == Some(window) {
            if !over && ledger.joined_by_other(window) {
                return;
            }
            ledger.forget(&tag, window);
            notices.push(Notice::Dismiss(tag));
        }
        self.summary = None;
    }

    /// What becomes of a wait to be told from `from` on.
    fn tell(
        &mut self,
        now: Instant,
        from: Instant,
        wait: &Wait,
        known: &Known,
        run: u64,
        judge: &mut impl Judge,
    ) -> (Posted, Option<Notice>) {
        // Not asked before its time: asking reads files, and this runs for each daemon event.
        if now < from {
            return (Posted::Pending(from), None);
        }
        let next = now + RETRY;
        match judge.look(known.since_ms, wait.pane) {
            Look::Seen => return (Posted::Seen, None),
            // Its start is worth waiting for: with it, the windows tell it once.
            Look::Send if known.began.is_some() || now >= known.first + NAMED => {}
            _ => return (Posted::Pending(next), None),
        }
        let tag = tag(run, wait.key, wait.pane);
        let window = judge.window();
        let unix_ms = judge.unix_ms();
        let ledger = judge.ledger();
        if ledger.told_by_other(&tag, known.began, window) {
            return (Posted::Other(next), None);
        }
        // Those that go over the limit together share the one sent for them.
        let together = self.summary.is_some_and(|(_, sent)| sent == now);
        let approval = matches!(wait.key, WaitKey::Approval(_));
        let Some(own) = ledger.spend(unix_ms, wait.pane, approval, together) else {
            // Told when the minute has passed, if it still waits.
            return (Posted::Pending(next), None);
        };
        let (posted, notice) = if own {
            let notice = Notice::Show(one(tag.clone(), wait));
            (Posted::Own(next), Some(notice))
        } else if together {
            (Posted::Joined(next), None)
        } else {
            self.summary = Some((run, now));
            ledger.note(&summary_tag(run), Some(0), window, false);
            let notice = Notice::Show(summary(summary_tag(run)));
            (Posted::Joined(next), Some(notice))
        };
        ledger.note(&tag, known.began, window, !own);
        (posted, notice)
    }

    /// Forgets everything and takes back what is shown.
    pub fn clear(&mut self, judge: &mut impl Judge) -> Vec<Notice> {
        let mut notices = Vec::new();
        for (identity, known) in self.known.drain() {
            withdraw(identity, &known, judge, &mut notices);
        }
        self.end_summary(true, judge, &mut notices);
        notices
    }
}

/// Puts a told wait back to be told when no window holds its notification any more: the one that
/// sent it took it back or is gone, and this window still sees the wait.
fn check_held(now: Instant, (run, key): Identity, known: &mut Known, judge: &mut impl Judge) {
    let (Posted::Own(from) | Posted::Joined(from) | Posted::Other(from)) = known.posted else {
        return;
    };
    if now < from {
        return;
    }
    let tag = tag(run, key, known.pane);
    let window = judge.window();
    let ledger = judge.ledger();
    let joined = matches!(known.posted, Posted::Joined(_));
    if ledger.sender(&tag).is_some() && (!joined || ledger.sender(&summary_tag(run)).is_some()) {
        let next = now + RETRY;
        known.posted = match known.posted {
            Posted::Own(_) => Posted::Own(next),
            Posted::Joined(_) => Posted::Joined(next),
            _ => Posted::Other(next),
        };
    } else {
        ledger.forget(&tag, window);
        // Not at once: where the wait has ended, this window learns of it within that.
        known.posted = Posted::Pending(now + UNCOVERED);
        known.since_ms = judge.unix_ms();
    }
}

/// Lets go of the wait. Only the window that told it last takes it back.
fn withdraw(
    (run, key): Identity,
    known: &Known,
    judge: &mut impl Judge,
    notices: &mut Vec<Notice>,
) {
    if !matches!(known.posted, Posted::Own(_) | Posted::Joined(_)) {
        return;
    }
    let tag = tag(run, key, known.pane);
    let window = judge.window();
    let ledger = judge.ledger();
    let last = ledger.sender(&tag).is_none_or(|sender| sender == window);
    ledger.forget(&tag, window);
    if last && matches!(known.posted, Posted::Own(_)) {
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

    /// One window alone, in front or not.
    #[derive(Default)]
    struct Alone(Ledger, u64, bool);

    impl Judge for Alone {
        fn look(&mut self, _: u64, _: Option<PaneId>) -> Look {
            if self.2 { Look::Seen } else { Look::Send }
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
        let panes: Vec<_> = panes.iter().map(|&pane| (PaneId(pane), Some(1))).collect();
        waits(&[], &panes, |_| (None, "api".to_owned()))
    }

    fn approval(id: u64, pane: u64, text: &str) -> PendingAskSummary {
        PendingAskSummary {
            ask_id: format!("approval-{id}"),
            priority: PendingAskPriority::P0Critical,
            source: PendingAskSource::HookApproval,
            pane_id: Some(PaneId(pane)),
            approval_id: Some(ApprovalId(id)),
            payload_sha256: Some([1; 32]),
            title: text.to_owned(),
            detail: text.to_owned(),
            risk_level: ApprovalRiskLevel::Critical,
            created_at_ms: 1,
        }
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
        // Seen before its start was known, it stays seen once it is.
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        judge.2 = true;
        let unnamed = waits(&[], &[(PaneId(1), None)], |_| (None, String::new()));
        notifier.update(at(&mut judge, start, 0), 7, 1, &unnamed, &mut judge);
        judge.2 = false;
        let now = at(&mut judge, start, 2_000);
        assert!(notifier.update(now, 7, 1, &open, &mut judge).is_empty());
    }

    #[test]
    fn a_repeating_terminal_takes_nothing_from_the_others() {
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        let start = Instant::now();
        let again = |began| waits(&[], &[(PaneId(1), Some(began))], |_| (None, String::new()));
        for round in 0..4 {
            let now = at(&mut judge, start, round * 2_000);
            let sent = notifier.update(now, 7, 1, &again(round), &mut judge);
            assert_eq!(shown(&sent).len(), usize::from(round < 3));
            let now = at(&mut judge, start, round * 2_000 + 1_000);
            notifier.update(now, 7, 1, &[], &mut judge);
        }
        // The approval has its own limit, and the other terminals the rest of the answers'.
        let panes = [2, 3, 4].map(|pane| (PaneId(pane), Some(9)));
        let open = waits(&[approval(1, 1, "")], &panes, |_| (None, String::new()));
        let sent = notifier.update(at(&mut judge, start, 8_000), 7, 1, &open, &mut judge);
        assert_eq!(shown(&sent).len(), 4);
        notifier.update(at(&mut judge, start, 9_000), 7, 1, &[], &mut judge);
        // Few are left: they are for the terminals not yet told, and a repeat shares one.
        let panes = [2, 5, 6, 7].map(|pane| (PaneId(pane), Some(10)));
        let open = waits(&[], &panes, |_| (None, String::new()));
        let sent = notifier.update(at(&mut judge, start, 10_000), 7, 1, &open, &mut judge);
        assert_eq!(
            shown(&sent),
            [
                "termoth.more.7",
                "termoth.wait.7.5",
                "termoth.wait.7.6",
                "termoth.wait.7.7"
            ]
        );
        // Answered and waiting again between two looks: only its start tells, and the new one
        // is told at once and replaces the old rather than racing with its removal.
        let sent = notifier.update(at(&mut judge, start, 71_000), 7, 1, &again(5), &mut judge);
        assert_eq!(shown(&sent).len(), 1);
        let sent = notifier.update(at(&mut judge, start, 72_000), 7, 1, &again(6), &mut judge);
        assert_eq!((shown(&sent).len(), sent.len()), (1, 1));
    }

    #[test]
    fn the_shared_one_is_taken_back_only_by_its_last_sender_and_then_told_again() {
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        let start = Instant::now();
        let open = answering(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        notifier.update(at(&mut judge, start, 0), 7, 1, &open, &mut judge);
        // Another window replaces the shared one, and later takes it back.
        judge.0.note("termoth.more.7", Some(0), 2, false);
        judge.0.forget("termoth.more.7", 2);
        let later = at(&mut judge, start, 61_000);
        assert!(notifier.update(later, 7, 1, &open, &mut judge).is_empty());
        let later = at(&mut judge, start, 66_000);
        assert_eq!(
            shown(&notifier.update(later, 7, 1, &open, &mut judge)).len(),
            1
        );
        // The shared one that another window has since sent stays.
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        notifier.update(at(&mut judge, start, 0), 7, 1, &open, &mut judge);
        judge.0.note("termoth.more.7", Some(0), 2, false);
        let ended = notifier.update(at(&mut judge, start, 1_000), 7, 1, &[], &mut judge);
        assert_eq!((ended.len(), shown(&ended).len()), (9, 0));
        // Nor does it go while it stands for a wait of another window.
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        notifier.update(at(&mut judge, start, 0), 7, 1, &open, &mut judge);
        judge.0.note("termoth.wait.7.10", Some(1), 2, true);
        let ended = notifier.update(at(&mut judge, start, 1_000), 7, 1, &[], &mut judge);
        assert_eq!(ended.len(), 9);
        judge.0.forget("termoth.wait.7.10", 2);
        let ended = notifier.update(at(&mut judge, start, 2_000), 7, 1, &[], &mut judge);
        assert_eq!(ended.len(), 1);
    }

    #[test]
    fn the_limit_covers_the_shared_one_and_a_later_wait_is_still_told() {
        let (mut notifier, mut judge) = (Notifier::default(), Alone::default());
        let start = Instant::now();
        let first = answering(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        let sent = notifier.update(at(&mut judge, start, 0), 7, 1, &first, &mut judge);
        assert_eq!(shown(&sent).len(), 10);
        notifier.update(at(&mut judge, start, 1_000), 7, 1, &[], &mut judge);
        let later = answering(&[12, 13, 14, 15, 16, 17, 18, 19, 20, 21]);
        assert!(
            shown(&notifier.update(at(&mut judge, start, 2_000), 7, 1, &later, &mut judge))
                .is_empty()
        );
        let sent = notifier.update(at(&mut judge, start, 61_000), 7, 1, &later, &mut judge);
        assert_eq!(shown(&sent).len(), 10);
    }

    #[test]
    fn a_notification_never_holds_the_command() {
        let command = "deploy --password hunter2 /srv/private";
        let ask = approval(7, 3, command);
        let waits = waits(&[ask], &[(PaneId(4), Some(1))], |_| {
            (None, "api".to_owned())
        });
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
