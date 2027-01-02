//! The account quota: when it is read, its sheet, and resuming a session on a chosen account.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AnyElement, App, Context, Pixels, ScrollHandle, Size, WeakEntity, Window};
use termoth_protocol::{
    CodingAgent, MthopQuota, MthopResumeOutcome, MthopResumeRefusal, MthopResumeRequest,
};
use termoth_ui::TermothTheme;

use super::shared_state::SharedState;
use super::{
    ASKS_HUB_REORDER_ACTION_GUARD, DaemonConnectionState, NOT_CONNECTED_NOTICE, PendingResume,
    WorkspaceView, scroll_by_key, unix_now_ms,
};
use crate::chrome::agents::{PeerCursorView, PeerLink, offers_account_resume};
use crate::chrome::quota::{
    QuotaAnswer, QuotaFocus, QuotaSheetActions, QuotaSheetView, ResumeChoice,
    accounts_to_resume_on, group_accounts, render_quota_sheet,
};
use crate::runtime::ResumedPane;

/// As long as the daemon keeps a reading.
const FRESH_FOR: Duration = Duration::from_secs(5 * 60);
/// The daemon runs `mthop` no more often than this.
const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
enum Sheet {
    #[default]
    Closed,
    Overview,
    Resume(ResumeChoice),
}

/// Where the keys are in the sheet, held by account and not by place, and what `Enter` may act
/// on: only an account the person has had time to see there.
#[derive(Debug, Default)]
struct KeyFocus {
    /// `None` for the first target.
    at: Option<QuotaFocus>,
    /// When what is under the keys last changed.
    moved_at: Option<Instant>,
}

impl KeyFocus {
    /// The target shown focused: the held one while it is there, else the first.
    fn shown(&self, targets: &[QuotaFocus]) -> QuotaFocus {
        self.at
            .clone()
            .filter(|at| targets.contains(at))
            .or_else(|| targets.first().cloned())
            .unwrap_or(QuotaFocus::Close)
    }

    /// What is under the keys changed at `at`.
    fn hold(&mut self, at: Instant) {
        self.moved_at = self.moved_at.max(Some(at));
    }

    /// Whether it changed too short ago to act on an account.
    fn is_held(&self, now: Instant) -> bool {
        self.moved_at
            .is_some_and(|at| now.saturating_duration_since(at) < ASKS_HUB_REORDER_ACTION_GUARD)
    }

    /// The person moved the keys from `from`. That does not end the hold: the step may have
    /// been aimed at the list as it was, so it starts the time again. A step from a button onto
    /// an account starts it too: the account has to be read first.
    fn step(&mut self, from: &QuotaFocus, target: QuotaFocus, now: Instant) {
        let onto_accounts =
            matches!(target, QuotaFocus::Account(_)) && !matches!(from, QuotaFocus::Account(_));
        if onto_accounts || self.is_held(now) {
            self.hold(now);
        }
        self.at = Some(target);
    }

    /// The list under the sheet went from `before` to `after`. Any change starts the hold, even
    /// one that leaves the keys where they are: what a step lands on changed. `true` when it
    /// moved the keys to another target.
    fn follow(&mut self, before: &[QuotaFocus], after: &[QuotaFocus], at: Instant) -> bool {
        let was = self.shown(before);
        let now = self.shown(after);
        let moved = was != now;
        if before != after {
            self.hold(at);
        }
        if matches!(now, QuotaFocus::Account(_)) {
            self.at = Some(now);
        } else if self.at.as_ref().is_some_and(|at| !after.contains(at)) {
            self.at = None;
        }
        moved
    }

    /// What `Enter` or `Space` acts on. An account is not acted on while its row is
    /// `out_of_view`, nor while it is held.
    fn enter(
        &mut self,
        targets: &[QuotaFocus],
        out_of_view: bool,
        now: Instant,
    ) -> Option<QuotaFocus> {
        let shown = self.shown(targets);
        self.at = Some(shown.clone());
        if matches!(shown, QuotaFocus::Account(_)) {
            if out_of_view {
                // The press shows it.
                self.hold(now);
            }
            if self.is_held(now) {
                return None;
            }
        }
        Some(shown)
    }
}

/// Where `Up` or `Down` leads: from account to account, staying at the ends. From a button only
/// `Down` leads to one, the first.
fn account_step(targets: &[QuotaFocus], from: &QuotaFocus, down: bool) -> Option<QuotaFocus> {
    let accounts: Vec<&QuotaFocus> = targets
        .iter()
        .filter(|target| matches!(target, QuotaFocus::Account(_)))
        .collect();
    let last = accounts.len().checked_sub(1)?;
    let next = match accounts.iter().position(|account| *account == from) {
        Some(at) if down => (at + 1).min(last),
        Some(at) => at.saturating_sub(1),
        None if down => 0,
        None => return None,
    };
    accounts.get(next).map(|&account| account.clone())
}

/// What is known of the quota on this connection.
#[derive(Debug, Default)]
pub(super) struct QuotaState {
    answer: QuotaAnswer,
    answered: Option<Instant>,
    reading: bool,
}

/// The sheet of one window.
#[derive(Debug, Default)]
pub(super) struct QuotaSheet {
    sheet: Sheet,
    /// What the keys can be on, in their order, as last shown. It changes only with the sheet
    /// or a reading.
    targets: Vec<QuotaFocus>,
    keys: KeyFocus,
    scroll: ScrollHandle,
    /// Where the focused account's row is in the list, as last drawn.
    row: PeerCursorView,
}

fn sheet_targets(sheet: &Sheet, answer: &QuotaAnswer) -> Vec<QuotaFocus> {
    let mut targets: Vec<QuotaFocus> = match sheet {
        Sheet::Resume(choice) => accounts_to_resume_on(answer, choice.tool)
            .into_iter()
            .map(|account| QuotaFocus::Account(account.name.clone()))
            .collect(),
        _ => Vec::new(),
    };
    targets.extend([QuotaFocus::Refresh, QuotaFocus::Close]);
    targets
}

impl QuotaSheet {
    /// Whether the sheet waits for the resume it asked, and closes when that succeeds.
    pub(super) const fn awaits_answer(&self) -> bool {
        matches!(&self.sheet, Sheet::Resume(choice) if choice.sent)
    }

    pub(super) const fn sheet_open(&self) -> bool {
        !matches!(self.sheet, Sheet::Closed)
    }

    pub(super) fn close_sheet(&mut self) {
        self.sheet = Sheet::Closed;
        self.keys = KeyFocus::default();
        self.targets.clear();
    }

    /// `true` when the resume that is taking long was asked in the sheet.
    pub(super) fn say_slow(&mut self, text: &'static str) -> bool {
        match &mut self.sheet {
            Sheet::Resume(choice) if choice.sent => {
                choice.notice = Some(text.into());
                true
            }
            _ => false,
        }
    }

    /// Takes up a new reading under an open sheet.
    fn follow(&mut self, answer: &QuotaAnswer) {
        if !self.sheet_open() {
            return;
        }
        let after = sheet_targets(&self.sheet, answer);
        let moved = self.keys.follow(&self.targets, &after, Instant::now());
        self.targets = after;
        // A reading moves the focused row into view, unless the person had scrolled off it.
        if moved || !self.row.is_out_of_view() {
            self.row.reveal();
        }
    }

    /// Counts a scroll to the focused row, made while drawing, as the list moving.
    fn hold_for_scroll(&mut self) {
        if let Some(at) = self.row.take_scrolled_at() {
            self.keys.hold(at);
        }
    }

    fn step_focus(&mut self, forward: bool) {
        self.hold_for_scroll();
        let focused = self.keys.shown(&self.targets);
        let at = self.targets.iter().position(|target| *target == focused);
        let count = self.targets.len();
        let next = at.map_or(0, |at| {
            (at + if forward { 1 } else { count.saturating_sub(1) }) % count.max(1)
        });
        let Some(target) = self.targets.get(next).cloned() else {
            return;
        };
        self.move_keys(&focused, target);
    }

    fn step_account(&mut self, down: bool) {
        self.hold_for_scroll();
        let focused = self.keys.shown(&self.targets);
        if let Some(target) = account_step(&self.targets, &focused, down) {
            self.move_keys(&focused, target);
        }
    }

    fn move_keys(&mut self, from: &QuotaFocus, target: QuotaFocus) {
        if matches!(target, QuotaFocus::Account(_)) {
            self.row.reveal();
        }
        self.keys.step(from, target, Instant::now());
    }
}

impl QuotaState {
    pub(super) fn low_accounts(&self, now_ms: u64) -> usize {
        self.answer
            .accounts()
            .iter()
            .filter(|account| account.is_low(now_ms))
            .count()
    }

    fn is_stale(&self) -> bool {
        let Some(answered) = self.answered else {
            return true;
        };
        match &self.answer {
            // The wall clock also counts the time the machine was asleep.
            QuotaAnswer::Read {
                read_at_ms,
                failure: None,
                ..
            } => {
                answered.elapsed() >= FRESH_FOR
                    || u128::from(unix_now_ms().saturating_sub(*read_at_ms))
                        >= FRESH_FOR.as_millis()
            }
            QuotaAnswer::Unsupported => false,
            _ => answered.elapsed() >= RETRY_AFTER,
        }
    }
}

impl WorkspaceView {
    /// Asks the daemon off the UI thread, unless a fresh answer or a read is already there.
    pub(super) fn read_quota(&mut self, refresh: bool, cx: &mut App) {
        self.shared.update(cx, |shared, _| {
            if shared.quota.reading
                || !matches!(shared.daemon_state, DaemonConnectionState::Connected)
                || (!refresh && !shared.quota.is_stale())
            {
                return;
            }
            shared.quota.reading = shared.daemon.read_mthop_quota(refresh);
        });
    }

    /// The sheet of a connection that went, as its quota did: another one may be another
    /// daemon, with other accounts.
    pub(super) fn reset_quota_sheet(&mut self, cx: &mut App) {
        self.win.quota = QuotaSheet::default();
        if matches!(
            self.win.control_plane.surface_mode,
            super::SurfaceMode::AgentView
        ) {
            self.read_quota(false, cx);
        }
    }

    pub(super) fn follow_quota(&mut self, cx: &App) {
        self.win.quota.follow(&self.shared.read(cx).quota.answer);
    }

    pub(super) fn open_quota(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_quota_sheet(Sheet::Overview, window, cx);
    }

    /// Asks on which account to resume the closed session a row showed.
    pub(super) fn choose_account(
        &mut self,
        session: MthopResumeRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((name, tool)) = self
            .agent_peer_items(cx)
            .into_iter()
            .find(|peer| peer.key == session.key && peer.link == PeerLink::Resumable)
            .filter(offers_account_resume)
            .and_then(|peer| {
                let tool = CodingAgent::from_process_name(peer.agent.as_deref()?)?;
                Some((peer.name, tool))
            })
        else {
            return;
        };
        let current = self
            .shared
            .read(cx)
            .control_plane
            .mthop_accounts
            .iter()
            .find(|on| on.key == session.key)
            .map(|on| self.shared.read(cx).sanitize(&on.account));
        let choice = ResumeChoice {
            session,
            name,
            tool,
            current,
            sent: false,
            notice: None,
        };
        self.show_quota_sheet(Sheet::Resume(choice), window, cx);
    }

    fn show_quota_sheet(&mut self, sheet: Sheet, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        let quota = &mut self.win.quota;
        quota.targets = sheet_targets(&sheet, &self.shared.read(cx).quota.answer);
        quota.sheet = sheet;
        quota.keys = KeyFocus::default();
        // Holds the account that is shown focused from the start.
        quota
            .keys
            .follow(&quota.targets, &quota.targets, Instant::now());
        // A list already there is as new to the person as one that arrives.
        quota.keys.hold(Instant::now());
        quota.scroll = ScrollHandle::new();
        quota.row = PeerCursorView::default();
        quota.row.reveal();
        self.read_quota(false, cx);
        self.sync_focus(window, cx);
    }

    fn dismiss_quota(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.quota.close_sheet();
        self.sync_focus(window, cx);
    }

    fn resume_on_account(&mut self, account: String, cx: &mut Context<Self>) {
        let Sheet::Resume(choice) = &self.win.quota.sheet else {
            return;
        };
        if choice.sent || self.shared.read(cx).peer_resume.is_some() {
            return;
        }
        let sent = self.send_peer_resume(choice.session, Some(account), cx);
        if let Sheet::Resume(choice) = &mut self.win.quota.sheet {
            choice.sent = sent;
            choice.notice = (!sent).then(|| NOT_CONNECTED_NOTICE.into());
        }
    }

    /// The answer to a resume asked from a peer row. A refusal of one asked in the sheet is
    /// said there; anything else goes the way of a plain resume.
    pub(super) fn finish_row_resume(
        &mut self,
        pending: PendingResume,
        outcome: Result<MthopResumeOutcome, String>,
        pane: ResumedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let in_sheet = matches!(
            &self.win.quota.sheet,
            Sheet::Resume(choice) if choice.sent && choice.session.key == pending.key
        );
        let refused = match &outcome {
            Ok(MthopResumeOutcome::Refused(why)) => Some(*why),
            _ => None,
        };
        match self.read_resume_outcome(outcome, &pane, cx) {
            Ok(pane_id) => {
                if in_sheet {
                    // Closed first, so that the new tab can take the focus.
                    self.dismiss_quota(window, cx);
                }
                self.show_resumed(pending.asked, pane_id, pane, window, cx);
            }
            Err(reason) if in_sheet => {
                if refused == Some(MthopResumeRefusal::UnknownAccount) {
                    self.read_quota(true, cx);
                }
                if refused.is_some() {
                    self.shared.read(cx).daemon.list_mthop_peers();
                }
                if let Sheet::Resume(choice) = &mut self.win.quota.sheet {
                    choice.sent = false;
                    choice.notice = Some(reason);
                }
            }
            Err(reason) => {
                // Named: the notice is read away from the row.
                let mut peers = self.agent_peer_items(cx).into_iter();
                match peers.find(|peer| peer.key == pending.key) {
                    Some(peer) => self.say_about_resume(format!("{}: {reason}", peer.name), cx),
                    None => self.say_about_resume(reason, cx),
                }
            }
        }
    }

    /// An open sheet captures every key. `false` with none open.
    pub(super) fn handle_quota_key(
        &mut self,
        key: &str,
        shift: bool,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.win.quota.sheet_open() {
            return false;
        }
        let choosing = matches!(self.win.quota.sheet, Sheet::Resume(_));
        match key {
            "escape" => self.dismiss_quota(window, cx),
            "tab" => self.win.quota.step_focus(!shift),
            "left" | "right" => self.win.quota.step_focus(key == "right"),
            "up" | "down" if choosing => self.win.quota.step_account(key == "down"),
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                scroll_by_key(&self.win.quota.scroll, key);
            }
            "r" if !held => self.read_quota(true, cx),
            "enter" | "space" if !held => {
                let quota = &mut self.win.quota;
                quota.hold_for_scroll();
                // An account not known to be in view is shown first.
                let row = &quota.row;
                let out_of_view =
                    matches!(quota.keys.shown(&quota.targets), QuotaFocus::Account(_))
                        && (row.is_out_of_view() || row.reveal_is_pending());
                if out_of_view {
                    row.reveal();
                }
                let acted = quota
                    .keys
                    .enter(&quota.targets, out_of_view, Instant::now());
                // The auto-repeat of a press that acted must not reach the terminal of a new
                // tab. X11 does not say that a key is held, so there a refused press is
                // guarded too, or its repeat would act once the hold ends.
                if acted.is_some() || cx.compositor_name() == "X11" {
                    if key == "enter" {
                        self.win.enter_repeat_guard.arm(Instant::now());
                    } else {
                        self.win.enter_repeat_guard.arm_space(Instant::now());
                    }
                }
                match acted {
                    Some(QuotaFocus::Account(account)) => self.resume_on_account(account, cx),
                    Some(QuotaFocus::Refresh) => self.read_quota(true, cx),
                    Some(QuotaFocus::Close) => self.dismiss_quota(window, cx),
                    None => {}
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn render_quota(
        &self,
        theme: &TermothTheme,
        viewport: Size<Pixels>,
        view: WeakEntity<Self>,
        cx: &App,
    ) -> Option<AnyElement> {
        let shared = self.shared.read(cx);
        let choice = match &self.win.quota.sheet {
            Sheet::Closed => return None,
            Sheet::Overview => None,
            Sheet::Resume(choice) => Some(choice),
        };
        let sheet = QuotaSheetView {
            answer: &shared.quota.answer,
            reading: shared.quota.reading,
            now_ms: unix_now_ms(),
            focus: self.win.quota.keys.shown(&self.win.quota.targets),
            choice,
            row: &self.win.quota.row,
            other_resume_pending: shared.peer_resume.is_some(),
        };
        let actions = QuotaSheetActions {
            on_close: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.dismiss_quota(window, cx);
                        cx.notify();
                    });
                })
            },
            on_refresh: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.read_quota(true, cx);
                        cx.notify();
                    });
                })
            },
            on_pick: Rc::new(move |account, _, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.resume_on_account(account, cx);
                    cx.notify();
                });
            }),
        };
        Some(render_quota_sheet(
            theme,
            viewport,
            &sheet,
            &self.win.quota.scroll,
            &actions,
        ))
    }
}

impl SharedState {
    pub(super) fn take_quota(&mut self, quota: Result<Option<MthopQuota>, String>) {
        self.quota.reading = false;
        self.quota.answered = Some(Instant::now());
        let answer = match quota {
            Ok(Some(MthopQuota::Read {
                read_at_ms,
                mut entries,
            })) => {
                for entry in &mut entries {
                    let account = self.sanitize(&entry.account);
                    // Only the very name the daemon reported can be given back to it.
                    entry.selectable &= account == entry.account;
                    entry.account = account;
                    entry.tool = self.sanitize(&entry.tool);
                    entry.group = self.sanitize(&entry.group);
                    entry.resets = self.sanitize(&entry.resets);
                    entry.error = entry.error.as_deref().map(|error| self.sanitize(error));
                }
                QuotaAnswer::Read {
                    read_at_ms,
                    accounts: group_accounts(&entries),
                    failure: None,
                }
            }
            Ok(Some(MthopQuota::NotInstalled)) => QuotaAnswer::NotInstalled,
            Ok(Some(MthopQuota::TooOld)) => QuotaAnswer::TooOld,
            Ok(Some(MthopQuota::Failed(reason))) | Err(reason) => {
                QuotaAnswer::Failed(self.sanitize(&reason).into())
            }
            Ok(None) => QuotaAnswer::Unsupported,
        };
        self.quota.answer = std::mem::take(&mut self.quota.answer).followed_by(answer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_acts_only_on_what_was_shown_focused() {
        let account = |name: &str| QuotaFocus::Account(name.to_owned());
        let buttons = [QuotaFocus::Refresh, QuotaFocus::Close];
        let list = |names: &[&str]| -> Vec<QuotaFocus> {
            let rows = names.iter().map(|name| account(name));
            rows.chain(buttons.clone()).collect()
        };
        let mut keys = KeyFocus::default();
        let start = Instant::now();
        let guard = ASKS_HUB_REORDER_ACTION_GUARD;
        let short = Duration::from_millis(100);

        // The list arrives under an `Enter` already on its way.
        let first = list(&["a", "b"]);
        keys.follow(&buttons, &first, start);
        assert_eq!(keys.enter(&first, false, start + short), None);
        let seen = start + guard;
        assert_eq!(keys.enter(&first, false, seen), Some(account("a")));

        // Another order: the keys stay on the account, which is held again.
        let reordered = list(&["b", "a"]);
        keys.follow(&first, &reordered, seen);
        assert_eq!(keys.enter(&reordered, false, seen), None);
        let seen = seen + guard;
        assert_eq!(keys.enter(&reordered, false, seen), Some(account("a")));

        // A step from one account to the next, in a list that stays, is at once.
        keys.step(&account("a"), account("b"), seen);
        assert_eq!(keys.enter(&reordered, false, seen), Some(account("b")));

        // The account goes, and a step already on its way does not end the hold.
        let without = list(&["a", "c"]);
        keys.follow(&reordered, &without, seen);
        keys.step(&account("a"), account("c"), seen + guard - short);
        assert_eq!(keys.enter(&without, false, seen + guard), None);
        let seen = seen + guard + guard;
        assert_eq!(keys.enter(&without, false, seen), Some(account("c")));

        // A row scrolled away is shown, and `Space` right after does not act on it.
        assert_eq!(keys.enter(&without, true, seen), None);
        assert_eq!(keys.enter(&without, false, seen + short), None);
        let seen = seen + guard;
        assert_eq!(keys.enter(&without, false, seen), Some(account("c")));

        // On `Close` the list arrives: the `Tab` and `Enter` meant for `Refresh` land on an
        // account and do nothing.
        let mut keys = KeyFocus::default();
        keys.step(&QuotaFocus::Refresh, QuotaFocus::Close, seen);
        keys.follow(&buttons, &first, seen);
        assert_eq!(
            keys.enter(&first, false, seen),
            Some(QuotaFocus::Close),
            "a button acts at once"
        );
        keys.step(&QuotaFocus::Close, account("a"), seen + short);
        assert_eq!(keys.enter(&first, false, seen + short), None);

        // A step from a button onto an account, long after, is still read first.
        let seen = seen + guard + guard;
        keys.step(&QuotaFocus::Close, account("a"), seen);
        assert_eq!(keys.enter(&first, false, seen + short), None);
        assert_eq!(keys.enter(&first, false, seen + guard), Some(account("a")));
    }
}
