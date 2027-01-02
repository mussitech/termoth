//! The find bar: what is searched, asking the daemon, and which answers still count. What is
//! searched is private and never logged.

use crate::app_model::WindowKey;
use std::rc::Rc;
use std::time::Duration;

use gpui::{App, Context, Entity, Task, WeakEntity, Window};
use termoth_protocol::{FindOutcome, FindStep, PaneId};
use termoth_ui::TerminalCanvas;

use super::WorkspaceView;
use crate::chrome::find_bar::{FindBarActions, FindStatus};
use crate::runtime::{FindReply, FindRequest};

/// Wait after the last keystroke, so that each letter does not start a search.
const TYPING_PAUSE: Duration = Duration::from_millis(120);
/// How long a first answer takes before the bar says it is still searching.
const SLOW_AFTER: Duration = Duration::from_millis(150);
/// Most presses of `Enter` or an arrow kept while an answer is on its way.
const MAX_QUEUED_STEPS: i32 = 32;

/// When the daemon is asked about a new query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum When {
    Now,
    AfterPause,
}

/// The one request whose answer is still wanted.
#[derive(Debug, Default)]
struct Wanted {
    ticket: u64,
    /// The pane whose daemon holds a search of this window, to be closed.
    pane: Option<PaneId>,
    /// A request is on its way and its answer counts.
    out: bool,
}

impl Wanted {
    /// No answer on its way counts any more.
    fn forget(&mut self) {
        self.ticket = self.ticket.wrapping_add(1);
        self.out = false;
    }

    /// The ticket of a new request, which replaces the one before.
    fn ask(&mut self, pane: PaneId) -> u64 {
        self.forget();
        self.pane = Some(pane);
        self.out = true;
        self.ticket
    }

    /// The pane an answer is for, if it still counts with `active` in front.
    fn answers(&self, ticket: u64, active: Option<PaneId>) -> Option<PaneId> {
        self.pane
            .filter(|_| ticket == self.ticket && self.pane == active)
    }
}

#[derive(Default)]
pub(super) struct FindSearch {
    wanted: Wanted,
    /// A query typed and not asked yet.
    unsent: Option<Task<()>>,
    slow: Option<Task<()>>,
    /// Steps pressed and not asked yet: forward when positive, back when negative.
    steps: i32,
}

impl FindSearch {
    pub(super) fn for_window(key: WindowKey) -> Self {
        Self {
            wanted: Wanted {
                ticket: key.first_ticket(),
                ..Wanted::default()
            },
            ..Self::default()
        }
    }

    fn stop_waiting(&mut self) {
        self.wanted.forget();
        self.unsent = None;
        self.slow = None;
        self.steps = 0;
    }

    /// What is typed or pressed has no answer yet.
    pub(super) const fn awaits_answer(&self) -> bool {
        self.unsent.is_some() || self.wanted.out
    }

    fn queue(&mut self, step: FindStep) {
        let by = if step == FindStep::Previous { -1 } else { 1 };
        self.steps = (self.steps + by).clamp(-MAX_QUEUED_STEPS, MAX_QUEUED_STEPS);
    }

    fn next_queued(&mut self) -> Option<FindStep> {
        let step = match self.steps.signum() {
            1 => FindStep::Next,
            -1 => FindStep::Previous,
            _ => return None,
        };
        self.steps -= self.steps.signum();
        Some(step)
    }
}

pub(super) fn find_bar_actions(view: &WeakEntity<WorkspaceView>) -> FindBarActions {
    let action = |run: fn(&mut WorkspaceView, &mut Window, &mut Context<WorkspaceView>)| {
        let view = view.clone();
        Rc::new(move |window: &mut Window, cx: &mut gpui::App| {
            let _ = view.update(cx, |this, cx| {
                this.dismiss_inline_rename_if_active(window, cx);
                run(this, window, cx);
                cx.notify();
            });
        })
    };
    FindBarActions {
        on_focus: action(|this, window, cx| this.sync_focus(window, cx)),
        on_toggle_case: action(|this, window, cx| {
            this.win.find_bar.toggle_case_sensitive();
            this.find_changed(When::Now, cx);
            this.sync_focus(window, cx);
        }),
        on_prev: action(|this, window, cx| {
            this.find_prev_match(cx);
            this.sync_focus(window, cx);
        }),
        on_next: action(|this, window, cx| {
            this.find_next_match(cx);
            this.sync_focus(window, cx);
        }),
        on_close: action(|this, window, cx| this.close_find_bar(window, cx)),
    }
}

impl WorkspaceView {
    pub(super) fn canvas_of(
        &self,
        pane: Option<PaneId>,
        cx: &App,
    ) -> Option<Entity<TerminalCanvas>> {
        pane.and_then(|id| self.shared.read(cx).panes.get(&id))
            .map(|entry| entry.canvas.clone())
    }

    fn active_canvas(&self, cx: &App) -> Option<Entity<TerminalCanvas>> {
        self.canvas_of(self.win.workspace.active_pane(), cx)
    }

    /// The query, its case, the pane or the connection changed.
    pub(super) fn find_changed(&mut self, when: When, cx: &mut Context<Self>) {
        self.win.find_search.stop_waiting();
        let pane = self.win.workspace.active_pane();
        if self.win.find_search.wanted.pane != pane {
            self.close_daemon_search(cx);
        }
        let connected = self.shared.read(cx).daemon.accepts_pane_ops();
        self.win.find_bar.screen_only = connected && !self.shared.read(cx).daemon.takes_find();
        let Some(canvas) = self.canvas_of(pane, cx) else {
            self.win.find_bar.status = FindStatus::Idle;
            return;
        };
        let query = self.win.find_bar.query.clone();
        let empty = query.is_empty();
        let case_sensitive = self.win.find_bar.case_sensitive;
        // The visible matches show at once; the daemon only chooses one and counts.
        canvas.update(cx, |canvas, cx| {
            canvas.set_search_query(query, case_sensitive, cx);
        });
        if self.win.find_bar.screen_only {
            let summary = canvas.update(cx, |canvas, cx| {
                canvas.follow_visible_match(cx);
                canvas.search_match_summary()
            });
            self.win.find_bar.show_screen_summary(summary);
            return;
        }
        canvas.update(cx, |canvas, cx| canvas.follow_history_match(false, cx));
        if empty {
            self.close_daemon_search(cx);
            self.win.find_bar.status = FindStatus::Idle;
        } else if !connected {
            self.win.find_bar.status = FindStatus::Disconnected;
        } else {
            self.win.find_bar.status = FindStatus::Searching { slow: false };
            match when {
                When::Now => self.send_find(FindStep::Nearest, cx),
                When::AfterPause => {
                    self.win.find_search.unsent = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(TYPING_PAUSE).await;
                        // A closed window has nothing left to search.
                        let _ = this.update(cx, |this, cx| {
                            this.send_find(FindStep::Nearest, cx);
                        });
                    }));
                }
            }
        }
    }

    /// Asks the daemon at once for what is typed.
    fn send_find(&mut self, step: FindStep, cx: &mut Context<Self>) {
        self.win.find_search.unsent = None;
        let Some(pane_id) = self.win.workspace.active_pane() else {
            self.win.find_search.stop_waiting();
            self.win.find_bar.status = FindStatus::Idle;
            cx.notify();
            return;
        };
        let ticket = self.win.find_search.wanted.ask(pane_id);
        let sent = self.shared.read(cx).daemon.find_in_pane(FindRequest {
            pane_id,
            query: self.win.find_bar.query.clone(),
            case_sensitive: self.win.find_bar.case_sensitive,
            step,
            ticket,
        });
        if !sent {
            self.win.find_search.stop_waiting();
            self.win.find_bar.status = FindStatus::Disconnected;
        } else if self.win.find_bar.status == (FindStatus::Searching { slow: false }) {
            self.win.find_search.slow = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SLOW_AFTER).await;
                let _ = this.update(cx, |this, cx| {
                    if this.win.find_bar.status == (FindStatus::Searching { slow: false }) {
                        this.win.find_bar.status = FindStatus::Searching { slow: true };
                        cx.notify();
                    }
                });
            }));
        }
        cx.notify();
    }

    /// Ends the daemon's search, which leaves its view where the match is.
    fn close_daemon_search(&mut self, cx: &App) {
        let shared = self.shared.read(cx);
        if let Some(pane_id) = self.win.find_search.wanted.pane.take()
            && shared.panes.contains_key(&pane_id)
        {
            // No answer to this is wanted. Without a connection there is no search to end.
            shared.daemon.find_in_pane(FindRequest {
                pane_id,
                query: String::new(),
                case_sensitive: false,
                step: FindStep::Nearest,
                ticket: 0,
            });
        }
    }

    /// Whether the answer with `ticket` is for the search open here.
    pub(super) fn awaits_find(&self, ticket: u64) -> bool {
        let active = self.win.workspace.active_pane();
        self.win.find_bar.open
            && self
                .win
                .find_search
                .wanted
                .answers(ticket, active)
                .is_some()
    }

    pub(super) fn find_answered(&mut self, ticket: u64, reply: FindReply, cx: &mut Context<Self>) {
        let active = self.win.workspace.active_pane();
        if !self.win.find_bar.open {
            return;
        }
        let Some(pane_id) = self.win.find_search.wanted.answers(ticket, active) else {
            return;
        };
        self.win.find_search.slow = None;
        self.win.find_search.wanted.out = false;
        let canvas = self.canvas_of(Some(pane_id), cx);
        match reply {
            FindReply::Answered(FindOutcome::Found {
                total,
                more,
                selected,
            }) => {
                self.win.find_bar.status = FindStatus::History {
                    index: selected.map_or(0, |hit| hit.index),
                    total,
                    more,
                };
                if let Some(canvas) = canvas {
                    canvas.update(cx, |canvas, cx| {
                        canvas.follow_history_match(selected.is_some(), cx)
                    });
                }
                if let Some(step) = self.win.find_search.next_queued() {
                    self.send_find(step, cx);
                }
            }
            // Not replaced by a request of this window, whose ticket would be newer: another
            // window searches the pane, or the daemon let go of it.
            FindReply::Answered(FindOutcome::Stopped) => {
                self.win.find_search.steps = 0;
                self.win.find_bar.status = FindStatus::Stopped;
                if let Some(canvas) = canvas {
                    canvas.update(cx, |canvas, cx| canvas.follow_history_match(false, cx));
                }
            }
            FindReply::Unsupported => {
                self.win.find_search.steps = 0;
                self.win.find_bar.screen_only = true;
                if let Some(canvas) = canvas {
                    let summary = canvas.update(cx, |canvas, cx| {
                        canvas.follow_visible_match(cx);
                        canvas.search_match_summary()
                    });
                    self.win.find_bar.show_screen_summary(summary);
                }
            }
            FindReply::Failed => {
                self.win.find_search.steps = 0;
                self.win.find_bar.status = FindStatus::Failed;
            }
        }
        cx.notify();
    }

    pub(super) fn find_disconnected(&mut self, cx: &mut Context<Self>) {
        if !self.win.find_bar.open {
            return;
        }
        self.win.find_search.stop_waiting();
        self.win.find_search.wanted.pane = None;
        self.win.find_bar.screen_only = false;
        if let Some(canvas) = self.active_canvas(cx) {
            canvas.update(cx, |canvas, cx| canvas.follow_history_match(false, cx));
        }
        self.win.find_bar.status = if self.win.find_bar.query.is_empty() {
            FindStatus::Idle
        } else {
            FindStatus::Disconnected
        };
        cx.notify();
    }

    /// An attach is what lets a pane be searched, as after a reconnect. A pane already answered
    /// is not asked again: any request moves the selection, and takes back a search another
    /// window has now.
    pub(super) fn find_pane_attached(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        if self.win.find_bar.open
            && self.win.workspace.active_pane() == Some(pane_id)
            && (self.win.find_search.wanted.pane != Some(pane_id)
                || !matches!(
                    self.win.find_bar.status,
                    FindStatus::History { .. } | FindStatus::Stopped
                ))
        {
            self.find_changed(When::Now, cx);
        }
    }

    /// After a frame of `pane_id`, which may change the screen's own count or move the selected
    /// match under the bar. The daemon's count is not pushed on new output.
    pub(super) fn sync_find_summary_from_active_canvas(
        &mut self,
        pane_id: PaneId,
        cx: &mut Context<Self>,
    ) {
        if self.win.find_bar.open
            && self.win.workspace.active_pane() == Some(pane_id)
            && let Some(canvas) = self.active_canvas(cx)
        {
            let before = self.win.find_bar.status;
            if self.win.find_bar.screen_only {
                let summary = canvas.read(cx).search_match_summary();
                self.win.find_bar.show_screen_summary(summary);
            }
            let (chosen, height) = canvas.read(cx).chosen_match_area();
            if self.win.find_bar.status != before
                || self
                    .win
                    .find_bar
                    .position
                    .moves_for(chosen, height.as_f32())
            {
                cx.notify();
            }
        }
    }

    pub(super) fn sync_find_after_pane_switch(
        &mut self,
        prev_pane: Option<PaneId>,
        cx: &mut Context<Self>,
    ) {
        if !self.win.find_bar.open || prev_pane == self.win.workspace.active_pane() {
            return;
        }
        if let Some(old_canvas) = self.canvas_of(prev_pane, cx) {
            old_canvas.update(cx, |canvas, cx| canvas.set_search_query("", false, cx));
        }
        self.win.find_bar.position.reset();
        self.find_changed(When::Now, cx);
    }

    pub(super) fn open_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient_overlays(cx);
        self.leave_settings(window, cx);
        self.win.find_bar.open();
        self.find_changed(When::Now, cx);
        self.sync_focus(window, cx);
    }

    /// Closes the bar's search and highlights; the caller gives the focus back.
    pub(super) fn end_find(&mut self, cx: &mut Context<Self>) {
        let canvases: Vec<Entity<TerminalCanvas>> = self
            .shared
            .read(cx)
            .panes
            .values()
            .map(|entry| entry.canvas.clone())
            .collect();
        for canvas in canvases {
            canvas.update(cx, |canvas, cx| canvas.set_search_query("", false, cx));
        }
        self.win.find_search.stop_waiting();
        self.close_daemon_search(cx);
        self.win.find_bar.close();
    }

    pub(super) fn close_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_find(cx);
        self.sync_focus(window, cx);
    }

    pub(super) fn toggle_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.win.find_bar.open {
            self.close_find_bar(window, cx);
        } else {
            self.open_find_bar(window, cx);
        }
    }

    pub(super) fn find_next_match(&mut self, cx: &mut Context<Self>) {
        self.find_step(FindStep::Next, cx);
    }

    pub(super) fn find_prev_match(&mut self, cx: &mut Context<Self>) {
        self.find_step(FindStep::Previous, cx);
    }

    /// `Enter` and the arrows, which act at once on what is typed.
    fn find_step(&mut self, step: FindStep, cx: &mut Context<Self>) {
        if self.win.find_bar.query.is_empty() {
            return;
        }
        if self.win.find_bar.screen_only {
            let Some(canvas) = self.active_canvas(cx) else {
                return;
            };
            let summary = canvas.update(cx, |canvas, cx| {
                let _ = if step == FindStep::Previous {
                    canvas.search_prev(cx)
                } else {
                    canvas.search_next(cx)
                };
                canvas.search_match_summary()
            });
            self.win.find_bar.show_screen_summary(summary);
            return;
        }
        // Typed and not answered yet: the answer selects the first match, as it does without a
        // press, and the presses count from there.
        if self.win.find_search.unsent.is_some() {
            self.win.find_search.queue(step);
            self.send_find(FindStep::Nearest, cx);
        } else if self.win.find_search.wanted.out {
            self.win.find_search.queue(step);
        } else {
            if !matches!(self.win.find_bar.status, FindStatus::History { .. }) {
                self.win.find_bar.status = FindStatus::Searching { slow: false };
            }
            self.send_find(step, cx);
        }
    }
}
