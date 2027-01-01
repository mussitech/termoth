//! The account quota: when it is read, its sheet, and resuming a session on a chosen account.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AnyElement, Context, Pixels, ScrollHandle, SharedString, Size, WeakEntity, Window};
use termoth_protocol::{
    CodingAgent, MthopQuota, MthopResumeOutcome, MthopResumeRefusal, MthopResumeRequest,
};
use termoth_ui::TermothTheme;

use super::{
    DaemonConnectionState, NOT_CONNECTED_NOTICE, PendingResume, WorkspaceView, scroll_by_key,
    unix_now_ms,
};
use crate::chrome::agent_view::{PeerLink, offers_account_resume, resume_refusal_text};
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

/// What is known of the quota on this connection, and the sheet that shows it.
#[derive(Debug, Default)]
pub(super) struct QuotaState {
    answer: QuotaAnswer,
    answered: Option<Instant>,
    reading: bool,
    sheet: Sheet,
    focus: Option<QuotaFocus>,
    scroll: ScrollHandle,
}

impl QuotaState {
    pub(super) const fn sheet_open(&self) -> bool {
        !matches!(self.sheet, Sheet::Closed)
    }

    pub(super) fn close_sheet(&mut self) {
        self.sheet = Sheet::Closed;
        self.focus = None;
    }

    /// A daemon too old to read the quota is too old to resume on an account.
    pub(super) const fn offers_resume(&self) -> bool {
        !matches!(self.answer, QuotaAnswer::Unsupported)
    }

    pub(super) fn low_accounts(&self) -> usize {
        self.answer
            .accounts()
            .iter()
            .filter(|account| account.is_low())
            .count()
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

    fn is_stale(&self) -> bool {
        let Some(answered) = self.answered else {
            return true;
        };
        match &self.answer {
            // The wall clock also counts the time the machine was asleep.
            QuotaAnswer::Read { read_at_ms, .. } => {
                answered.elapsed() >= FRESH_FOR
                    || u128::from(unix_now_ms().saturating_sub(*read_at_ms))
                        >= FRESH_FOR.as_millis()
            }
            QuotaAnswer::Unsupported => false,
            _ => answered.elapsed() >= RETRY_AFTER,
        }
    }

    /// What the keys can be on, in their order.
    fn targets(&self) -> Vec<QuotaFocus> {
        let mut targets: Vec<QuotaFocus> = match &self.sheet {
            Sheet::Resume(choice) => accounts_to_resume_on(self.answer.accounts(), choice.tool)
                .into_iter()
                .map(|account| QuotaFocus::Account(account.name.clone()))
                .collect(),
            _ => Vec::new(),
        };
        targets.extend([QuotaFocus::Refresh, QuotaFocus::Close]);
        targets
    }

    /// The target the keys are on: the chosen one while it is there, else the first.
    fn focused(&self) -> QuotaFocus {
        let targets = self.targets();
        self.focus
            .clone()
            .filter(|focus| targets.contains(focus))
            .or_else(|| targets.into_iter().next())
            .unwrap_or(QuotaFocus::Close)
    }

    fn step_focus(&mut self, forward: bool) {
        let targets = self.targets();
        let focused = self.focused();
        let at = targets.iter().position(|target| *target == focused);
        let count = targets.len();
        let next = at.map_or(0, |at| {
            (at + if forward { 1 } else { count.saturating_sub(1) }) % count.max(1)
        });
        // The account rows come first and are the list's own children.
        self.scroll.scroll_to_item(next);
        self.focus = targets.into_iter().nth(next);
    }
}

impl WorkspaceView {
    /// Asks the daemon off the UI thread, unless a fresh answer or a read is already there.
    pub(super) fn read_quota(&mut self, refresh: bool) {
        if self.quota.reading
            || !matches!(self.daemon_state, DaemonConnectionState::Connected)
            || (!refresh && !self.quota.is_stale())
        {
            return;
        }
        self.quota.reading = self.daemon.read_mthop_quota(refresh);
    }

    /// Another connection may be another daemon, with other accounts.
    pub(super) fn reset_quota(&mut self) {
        self.quota = QuotaState::default();
        if matches!(
            self.control_plane.surface_mode,
            super::SurfaceMode::AgentView
        ) {
            self.read_quota(false);
        }
    }

    pub(super) fn take_quota(&mut self, quota: Result<Option<MthopQuota>, String>) {
        self.quota.reading = false;
        self.quota.answered = Some(Instant::now());
        self.quota.answer = match quota {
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
                }
            }
            Ok(Some(MthopQuota::NotInstalled)) => QuotaAnswer::NotInstalled,
            Ok(Some(MthopQuota::TooOld)) => QuotaAnswer::TooOld,
            Ok(Some(MthopQuota::Failed(reason))) | Err(reason) => {
                QuotaAnswer::Failed(self.sanitize(&reason).into())
            }
            Ok(None) => QuotaAnswer::Unsupported,
        };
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
            .agent_peer_items()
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
        let choice = ResumeChoice {
            session,
            name,
            tool,
            sent: false,
            notice: None,
        };
        self.show_quota_sheet(Sheet::Resume(choice), window, cx);
    }

    fn show_quota_sheet(&mut self, sheet: Sheet, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        self.quota.sheet = sheet;
        self.quota.scroll = ScrollHandle::new();
        self.read_quota(false);
        self.sync_focus(window, cx);
    }

    fn dismiss_quota(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quota.close_sheet();
        self.sync_focus(window, cx);
    }

    fn resume_on_account(&mut self, account: String, cx: &mut Context<Self>) {
        let Sheet::Resume(choice) = &self.quota.sheet else {
            return;
        };
        if choice.sent || self.peer_resume.is_some() {
            return;
        }
        let session = choice.session;
        let sent = !self.refuse_while_disconnected(cx) && {
            self.peer_notice = None;
            let size = self.default_terminal_size(cx);
            self.daemon.resume_mthop_session_on(session, size, account)
        };
        if sent {
            self.peer_resume = Some(PendingResume {
                key: session.key,
                asked: self.person_at(),
                slot: None,
            });
        }
        if let Sheet::Resume(choice) = &mut self.quota.sheet {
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
            &self.quota.sheet,
            Sheet::Resume(choice) if choice.sent && choice.session.key == pending.key
        );
        if in_sheet {
            let reason: Option<SharedString> = match &outcome {
                Ok(MthopResumeOutcome::Started(_))
                | Ok(MthopResumeOutcome::Refused(MthopResumeRefusal::AlreadyResuming(Some(_)))) => {
                    None
                }
                Ok(MthopResumeOutcome::Refused(why)) => {
                    if *why == MthopResumeRefusal::UnknownAccount {
                        self.read_quota(true);
                    }
                    self.daemon.list_mthop_peers();
                    Some(resume_refusal_text(*why).into())
                }
                Ok(MthopResumeOutcome::Failed(reason)) => Some(self.sanitize(reason).into()),
                Err(reason) => {
                    // The request may have gone through all the same.
                    self.daemon.list_panes();
                    self.resume_unheard |= matches!(pane, ResumedPane::Lost);
                    Some(self.sanitize(reason).into())
                }
            };
            if let Some(reason) = reason {
                if let Sheet::Resume(choice) = &mut self.quota.sheet {
                    choice.sent = false;
                    choice.notice = Some(reason);
                }
                return;
            }
            // Closed first, so that the new tab can take the focus.
            self.dismiss_quota(window, cx);
        }
        self.finish_peer_resume(pending.asked, outcome, pane, window, cx);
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
        if !self.quota.sheet_open() {
            return false;
        }
        let choosing = matches!(self.quota.sheet, Sheet::Resume(_));
        match key {
            "escape" => self.dismiss_quota(window, cx),
            "tab" => self.quota.step_focus(!shift),
            "left" | "right" => self.quota.step_focus(key == "right"),
            "up" | "down" if choosing => self.quota.step_focus(key == "down"),
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                scroll_by_key(&self.quota.scroll, key);
            }
            "r" if !held => self.read_quota(true),
            "enter" | "space" if !held => {
                // Its auto-repeat must not reach the terminal of a new tab.
                if key == "enter" {
                    self.enter_repeat_guard.arm(Instant::now());
                }
                match self.quota.focused() {
                    QuotaFocus::Account(account) => self.resume_on_account(account, cx),
                    QuotaFocus::Refresh => self.read_quota(true),
                    QuotaFocus::Close => self.dismiss_quota(window, cx),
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
    ) -> Option<AnyElement> {
        let choice = match &self.quota.sheet {
            Sheet::Closed => return None,
            Sheet::Overview => None,
            Sheet::Resume(choice) => Some(choice),
        };
        let sheet = QuotaSheetView {
            answer: &self.quota.answer,
            reading: self.quota.reading,
            now_ms: unix_now_ms(),
            focus: self.quota.focused(),
            choice,
            other_resume_pending: self.peer_resume.is_some(),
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
                        this.read_quota(true);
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
            &self.quota.scroll,
            &actions,
        ))
    }
}
