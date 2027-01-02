//! The view's side of [`crate::chrome::ask_dismiss`]. The request and its result outlive the
//! asks list, so a result is kept when the list closes while a request runs.

use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, App, Context, ScrollHandle, SharedString, WeakEntity};
use termoth_protocol::{MAX_PROTOCOL_TEXT_BYTES, MthopDismissSupport, PendingAskSummary};
use termoth_ui::TermothTheme;

use super::{WorkspaceView, unix_now_ms};
use crate::app_model::ModelEvent;
use crate::chrome::ask_dismiss::{
    DismissDialog, DismissReport, DismissTarget, dismiss_report, dismiss_targets, has_old_questions,
};
use crate::chrome::asks_hub::{AsksHubFeedback, DismissView};
use crate::chrome::daemon_restart::{
    ConfirmationChoice, DaemonRestartActions, PressGuard, render_confirmation,
};
use crate::chrome::peer_actions::{DialogFocus, ForgetAge};
use crate::chrome::sanitize_display_text_opt;
use crate::chrome::scroll_hint::scroll_by_key;
use crate::control_plane_state::agent_question_parties;
use crate::runtime::{DismissRun, DismissStop, DismissSupportAnswer};

/// What can be dismissed on this connection, and the request running.
#[derive(Debug, Default)]
pub(super) struct DismissRequests {
    /// The latest answer on this connection.
    support: Option<DismissSupportAnswer>,
    checking: bool,
    /// Changes with the connection, so that an answer of an earlier one is dropped.
    connection: u64,
    /// What the request running sent.
    running: Option<Vec<DismissTarget>>,
}

impl DismissRequests {
    /// An answer about support never carries over to another connection.
    pub(super) fn connection_changed(&mut self) {
        self.support = None;
        self.checking = false;
        self.connection = self.connection.wrapping_add(1);
    }
}

/// The confirmation and the result one window shows.
#[derive(Debug, Default)]
pub(super) struct QuestionDismiss {
    dialog: Option<DismissDialog>,
    report: Option<DismissReport>,
    /// The report has been on screen, so the next opening of the list starts without it.
    report_seen: bool,
}

impl QuestionDismiss {
    /// Only one confirmation or sheet is open at a time.
    pub(super) fn close_dialog(&mut self) {
        self.dialog = None;
    }

    /// Drops a confirmation that lists a question no longer pending.
    pub(super) fn close_stale_dialog(&mut self, pending: &[PendingAskSummary]) {
        self.dialog.take_if(|dialog| !dialog.all_pending(pending));
    }
}

impl WorkspaceView {
    /// Asks, off the UI thread, whether questions can be dismissed.
    pub(super) fn check_dismiss_support(&mut self, cx: &mut Context<Self>) {
        if cfg!(windows) || self.shared.read(cx).dismiss.checking {
            return;
        }
        let Some(answer) = self.shared.read(cx).daemon.read_mthop_dismiss_support() else {
            return;
        };
        let connection = self.shared.update(cx, |shared, _| {
            shared.dismiss.checking = true;
            shared.dismiss.connection
        });
        // The check is the process's: it ends even when the window that asked has closed.
        let shared = self.shared.downgrade();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let answer = answer
                .await
                .unwrap_or_else(|_| Err("the check stopped".to_owned()));
            let current = shared.update(cx, |shared, _| {
                let current = shared.dismiss.connection == connection;
                if current {
                    shared.dismiss.checking = false;
                    shared.dismiss.support = Some(answer);
                }
                current
            });
            if current.unwrap_or(false) {
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }

    pub(super) fn dismiss_on_hub_opened(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.win.question_dismiss;
        if std::mem::take(&mut state.report_seen) {
            state.report = None;
        } else {
            state.report_seen = state.report.is_some();
        }
        self.check_dismiss_support(cx);
    }

    /// A confirmation never carries over to another connection. Support is asked again, after
    /// [`DismissRequests::connection_changed`].
    pub(super) fn dismiss_on_connection_change(&mut self, cx: &mut Context<Self>) {
        self.win.question_dismiss.dialog = None;
        if self.win.control_plane.asks_hub.open {
            self.check_dismiss_support(cx);
        }
    }

    /// The open confirmation. It goes with the opening of the asks list it was asked from.
    pub(super) fn dismiss_dialog(&self) -> Option<&DismissDialog> {
        self.win.question_dismiss.dialog.as_ref().filter(|dialog| {
            self.win.control_plane.asks_hub.open && dialog.opened_in == self.win.asks_hub_generation
        })
    }

    pub(super) fn dismiss_dialog_open(&self) -> bool {
        self.dismiss_dialog().is_some()
    }

    fn can_dismiss(&self, cx: &App) -> bool {
        let dismiss = &self.shared.read(cx).dismiss;
        dismiss.running.is_none()
            && matches!(
                dismiss.support,
                Some(Ok(Some(MthopDismissSupport::Available)))
            )
    }

    /// A question as the confirmation shows it, cleaned. Its text is cleaned only for the
    /// dialog that shows it.
    fn question_target(&self, ask: &PendingAskSummary, quoted: bool, cx: &App) -> DismissTarget {
        let shared = self.shared.read(cx);
        let (name, asked) = match agent_question_parties(ask, &shared.control_plane.mthop_peers) {
            Some((asker, asked)) => (shared.sanitize(asker), Some(shared.sanitize(asked))),
            None => (shared.sanitize(&ask.title), None),
        };
        let question = if quoted {
            sanitize_display_text_opt(
                self.redactor.as_deref(),
                &ask.detail,
                MAX_PROTOCOL_TEXT_BYTES,
            )
        } else {
            String::new()
        };
        DismissTarget::new(ask, name, asked, &question)
    }

    /// Opens the confirmation about one question, or, without an id, about the old ones.
    pub(super) fn ask_dismiss_questions(&mut self, ask_id: Option<&str>, cx: &App) {
        if !self.can_dismiss(cx) || !self.win.control_plane.asks_hub.open {
            return;
        }
        let (now, opened_in) = (unix_now_ms(), self.win.asks_hub_generation);
        let targets = dismiss_targets(&self.shared.read(cx).control_plane.pending_asks, |ask| {
            let quoted = match ask_id {
                Some(id) => id == ask.ask_id,
                // No offered age takes a younger one, so its text is never shown.
                None => ForgetAge::Day.takes(ask.created_at_ms, now),
            };
            self.question_target(ask, quoted, cx)
        });
        let presses = PressGuard::new(Instant::now());
        let dialog = match ask_id {
            Some(ask_id) => DismissDialog::one(targets, ask_id, now, opened_in, presses),
            None => DismissDialog::old(targets, now, opened_in, presses),
        };
        if dialog.is_some() {
            self.win.confirmation_scroll = ScrollHandle::new();
            self.win.question_dismiss.dialog = dialog;
        }
    }

    /// Runs only from the confirmation, and sends what it listed.
    fn confirm_dismiss(&mut self, cx: &mut Context<Self>) {
        if self.dismiss_dialog().is_none() {
            return;
        }
        let Some(dialog) = self.win.question_dismiss.dialog.take() else {
            return;
        };
        let sent = dialog.picked();
        if sent.is_empty() || self.shared.read(cx).dismiss.running.is_some() {
            return;
        }
        self.win.question_dismiss.report = None;
        let requests = sent.iter().map(|target| target.request.clone()).collect();
        let Some(run) = self
            .shared
            .read(cx)
            .daemon
            .dismiss_mthop_questions(requests)
        else {
            let run = DismissRun {
                results: Vec::new(),
                stopped: Some(DismissStop::NotConnected),
            };
            self.finish_dismiss(&sent, &run, cx);
            return;
        };
        self.shared
            .update(cx, |shared, _| shared.dismiss.running = Some(sent));
        // The request is the process's: it ends even when the window that asked has closed.
        let (shared, model) = (self.shared.clone(), self.app.model.clone());
        let from = self.win.key;
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let run = run.await.unwrap_or_else(|_| DismissRun {
                results: Vec::new(),
                stopped: Some(DismissStop::Unknown),
            });
            let Some(sent) = shared.update(cx, |shared, _| shared.dismiss.running.take()) else {
                return;
            };
            let shown = this.update(cx, |view, cx| {
                view.finish_dismiss(&sent, &run, cx);
                cx.notify();
            });
            if shown.is_err() {
                // The other windows read the list again and stop saying it is running.
                let before = shared.update(cx, |shared, _| {
                    let report = dismiss_report(&sent, &run, |raw| shared.sanitize(raw));
                    let before = shared.blocking_ask_order();
                    shared
                        .control_plane
                        .forget_dismissed_questions(&report.closed);
                    let timeline = shared.control_plane.timeline_pane();
                    shared.daemon.refresh_control_plane(timeline);
                    before
                });
                model.update(cx, |_, cx| cx.emit(ModelEvent::Asks { from, before }));
            }
        })
        .detach();
    }

    fn finish_dismiss(&mut self, sent: &[DismissTarget], run: &DismissRun, cx: &mut Context<Self>) {
        let report = dismiss_report(sent, run, |raw| self.shared.read(cx).sanitize(raw));
        // No button is left that can only fail again.
        let support = match run.stopped {
            Some(DismissStop::NotInstalled) => Some(MthopDismissSupport::NotInstalled),
            Some(DismissStop::TooOld) => Some(MthopDismissSupport::TooOld),
            _ => None,
        };
        let before = self.shared.read(cx).blocking_ask_order();
        self.shared.update(cx, |shared, _| {
            if support.is_some() {
                shared.dismiss.support = Some(Ok(support));
            }
            self.win
                .control_plane
                .drop_dismissed_questions(&mut shared.control_plane, &report.closed);
        });
        self.win.question_dismiss.report = Some(report);
        self.win.question_dismiss.report_seen = self.win.control_plane.asks_hub.open;
        self.sync_all_pane_attention(cx);
        self.refresh_control_plane(cx);
        self.tell_asks_changed(before, cx);
    }

    pub(super) fn clear_dismiss_report(&mut self) {
        self.win.question_dismiss.report = None;
        self.win.question_dismiss.report_seen = false;
    }

    /// An open confirmation captures every key, with the guards of the other confirmations.
    /// `false` with none open.
    pub(super) fn handle_dismiss_key(
        &mut self,
        key: &str,
        shift: bool,
        held: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.dismiss_dialog() else {
            return false;
        };
        let (focus, has_age) = (dialog.focus, dialog.age.is_some());
        let confirm = match key {
            "escape" => false,
            "enter" | "space" if !held => {
                // On the age they answer nothing.
                if focus == DialogFocus::Age {
                    return true;
                }
                focus == DialogFocus::Confirm
            }
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                scroll_by_key(&self.win.confirmation_scroll, key);
                return true;
            }
            _ => {
                if let Some(dialog) = self.win.question_dismiss.dialog.as_mut() {
                    match key {
                        "left" | "right" if focus == DialogFocus::Age => {
                            dialog.step_age(key == "right");
                        }
                        "left" | "right" => {
                            dialog.focus = match focus {
                                DialogFocus::Cancel => DialogFocus::Confirm,
                                _ => DialogFocus::Cancel,
                            };
                        }
                        "tab" if shift => dialog.focus = focus.previous(true, has_age),
                        "tab" => dialog.focus = focus.next(true, has_age),
                        _ => {}
                    }
                }
                return true;
            }
        };
        if confirm {
            self.confirm_dismiss(cx);
        } else {
            self.win.question_dismiss.dialog = None;
        }
        true
    }

    pub(super) fn render_dismiss_confirmation(
        &self,
        theme: &TermothTheme,
        view: WeakEntity<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.dismiss_dialog()?;
        let actions = DaemonRestartActions {
            on_confirm: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.confirm_dismiss(cx);
                        cx.notify();
                    });
                })
            },
            on_cancel: {
                let view = view.clone();
                Rc::new(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.win.question_dismiss.dialog = None;
                        cx.notify();
                    });
                })
            },
        };
        let choice = dialog.age.map(|age| {
            let choices = dialog.choices();
            let ages: Vec<ForgetAge> = choices.iter().map(|(age, _)| *age).collect();
            ConfirmationChoice {
                label: "Older than:".into(),
                options: choices
                    .iter()
                    .map(|(age, count)| format!("{} · {count}", age.label()).into())
                    .collect(),
                selected: ages
                    .iter()
                    .position(|option| *option == age)
                    .unwrap_or_default(),
                focused: dialog.focus == DialogFocus::Age,
                longest: dialog.longest_confirmation(),
                on_select: Rc::new(move |index, _, cx| {
                    let Some(age) = ages.get(index).copied() else {
                        return;
                    };
                    let _ = view.update(cx, |this, cx| {
                        if let Some(dialog) = this.win.question_dismiss.dialog.as_mut() {
                            dialog.set_age(age);
                        }
                        cx.notify();
                    });
                }),
            }
        });
        Some(render_confirmation(
            theme,
            dialog.confirmation(),
            dialog.focus == DialogFocus::Confirm,
            &dialog.presses,
            &self.win.confirmation_scroll,
            &actions,
            choice,
        ))
    }

    /// What the asks list shows about dismissing.
    pub(super) fn dismiss_view(&self, cx: &App) -> DismissView {
        let shared = self.shared.read(cx);
        let (state, requests) = (&self.win.question_dismiss, &shared.dismiss);
        let offered = matches!(
            requests.support,
            Some(Ok(Some(MthopDismissSupport::Available)))
        );
        let status: Option<SharedString> = if let Some(sent) = &requests.running {
            let what = match sent.len() {
                1 => "1 question".to_owned(),
                n => format!("{n} questions"),
            };
            Some(format!("Dismissing {what}, this can take a couple of minutes.").into())
        } else if cfg!(windows) {
            Some("Dismissing questions is not available on Windows yet.".into())
        } else {
            match &requests.support {
                None | Some(Ok(Some(MthopDismissSupport::Available))) => None,
                Some(Ok(None)) => Some(
                    "To dismiss questions, restart the daemon, which closes every terminal.".into(),
                ),
                Some(Ok(Some(MthopDismissSupport::NotInstalled))) => {
                    Some("To dismiss questions here, install mthop.".into())
                }
                Some(Ok(Some(MthopDismissSupport::TooOld))) => {
                    Some("To dismiss questions here, run `mthop update` yourself.".into())
                }
                Some(Ok(Some(MthopDismissSupport::Failed(why)))) | Some(Err(why)) => Some(
                    format!(
                        "Cannot dismiss now ({}). Refresh to check again.",
                        shared.sanitize(why)
                    )
                    .into(),
                ),
            }
        };
        DismissView {
            offered,
            running: requests
                .running
                .iter()
                .flatten()
                .map(|target| target.request.ask_id.clone())
                .collect(),
            old: offered && has_old_questions(&shared.control_plane.pending_asks, unix_now_ms()),
            status,
            notes: state
                .report
                .iter()
                .flat_map(|report| &report.notes)
                .map(|(id, note)| (id.clone(), note.clone().into()))
                .collect(),
            summary: state.report.as_ref().map(|report| AsksHubFeedback {
                kind: report.kind,
                message: report.line.clone().into(),
            }),
        }
    }
}
