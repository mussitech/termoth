//! What a daemon event asks of a window. The handler changes the shared state and lists these in
//! order; [`super::daemon_pump`] hands each to the windows it is for ([`WindowEffect::audience`])
//! in the same turn. None is deferred: a later one is judged against what the earlier ones did.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use gpui::{Context, Entity, Window};
use termoth_daemon::AttachedPane;
use termoth_protocol::{MthopResumeOutcome, PaneId, PaneSummary, TerminalSize};
use termoth_ui::TerminalCanvas;
use termoth_ui::layout::ClosePaneOutcome;

use super::deny_field::DenyField;
use super::{DaemonNotice, PendingResume, STILL_RESUMING, Selection, WorkspaceView};
use crate::app_model::{Audience, WindowKey, Windows};
use crate::chrome::peer_actions::ForgetPlan;
use crate::control_plane_state::{ControlPlaneView, Resolution, SurfaceMode};
use crate::exact_view::{ExactReply, ExactTarget};
use crate::runtime::{
    DaemonStamp, FindReply, MthopForgetReply, ResumedPane, SpawnPurpose, same_daemon,
};
use crate::state_persist::UiStateSaver;

pub(super) struct Connection {
    pub(super) existing_panes: Vec<PaneSummary>,
    pub(super) pane_tags: Vec<(PaneId, u64)>,
    pub(super) daemon: DaemonStamp,
    pub(super) restarted: bool,
}

#[derive(Clone)]
pub(super) struct DroppedPane {
    pub(super) pane_id: PaneId,
    /// Its runtime, already out of the shared state; the window that shows it drops its images.
    pub(super) canvas: Option<Entity<TerminalCanvas>>,
    /// The order of the blocking asks while it was there.
    pub(super) before: Vec<String>,
}

pub(super) struct Spawned {
    pub(super) pane_id: PaneId,
    pub(super) purpose: SpawnPurpose,
    pub(super) asker: WindowKey,
    pub(super) initial_size: TerminalSize,
    pub(super) initial_cwd: Option<PathBuf>,
}

/// A terminal whose window closed before it heard of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Abandoned {
    pub(super) pane_id: PaneId,
    /// It was to reopen one terminal of a saved tab.
    pub(super) recall: bool,
}

impl Abandoned {
    /// The terminal is ended only when no window holds it: a list may have placed it, and a
    /// saved tab may be answered with one that was already running.
    pub(super) fn ends<A>(&self, windows: &Windows<A>) -> bool {
        !windows.is_placed(self.pane_id)
    }
}

pub(super) struct ResumeAnswer {
    pub(super) pending: PendingResume,
    pub(super) outcome: Result<MthopResumeOutcome, String>,
    pub(super) pane: ResumedPane,
    /// Asked on the connection that is still accepted.
    pub(super) current: bool,
}

impl ResumeAnswer {
    /// The terminal to end when the window that asked is gone: one started for this request
    /// that has no place. One that was already running is left as it is.
    fn orphan<A>(&self, windows: &Windows<A>) -> Option<PaneId> {
        match self.outcome {
            Ok(MthopResumeOutcome::Started(pane)) if !windows.is_placed(pane) => Some(pane),
            _ => None,
        }
    }
}

pub(super) enum WindowEffect {
    /// A connection began or ended: what the window held of the last one goes.
    ConnectionChanged {
        connected: bool,
        /// `false` for a failed attempt of a connection that was never the active one.
        reset: bool,
    },
    /// The terminals are about to be dropped: take the layout of every window first.
    KeepLayout,
    /// The terminals a window held are of a daemon that is gone.
    DropTree,
    /// The saved layout and the live terminals become the tree.
    Connected(Box<Connection>),
    /// Terminals listed again, to find those that have no tab.
    ListedPanes {
        panes: Vec<PaneSummary>,
        live: HashSet<PaneId>,
    },
    /// The answer to a spawn takes its place in the tree.
    OpenSpawned(Box<Spawned>),
    ReplaceGone(PaneId),
    ShowAttached(Box<AttachedPane>),
    /// The daemon closed this terminal.
    DropPane(Box<DroppedPane>),
    ShowOutput(PaneId),
    /// Output of a terminal with no runtime: one that has no place either is let go.
    DetachUnplaced(PaneId),
    /// What a terminal's tab shows.
    PaneMetadata(PaneId),
    /// Which terminal runs which session.
    SessionsChanged,
    /// The layout changed by no action of a person.
    Autosave,
    SpawnNextRecall,
    FindAnswered {
        ticket: u64,
        reply: FindReply,
    },
    /// `before` is the order of the blocking asks before the change.
    AsksChanged {
        before: Vec<String>,
        resolved: Option<Resolution>,
    },
    /// One terminal's waiting mark, or every one.
    PaneAttention(Option<PaneId>),
    SeeQuestions,
    PeersRead,
    /// The connection the quota sheet was opened on is gone.
    QuotaReset,
    QuotaRead,
    /// With the window that asked, if the resume is still pending.
    ResumeSlow(Option<WindowKey>),
    ResumeAnswered(Box<ResumeAnswer>),
    /// With the window that asked and what the request sent.
    ForgetFinished(Box<(WindowKey, ForgetPlan, MthopForgetReply)>),
    WriteClipboard {
        pane_id: PaneId,
        text: String,
    },
    CopyText {
        pane_id: PaneId,
        outcome: Result<Option<(String, bool)>, ()>,
    },
    ShowExactCommand {
        target: ExactTarget,
        reply: ExactReply,
    },
    TimelineChanged,
    HookRows,
    /// A setting of the daemon was sent.
    ReadDaemonSettings,
    /// With the window whose request failed, when one window asked.
    Notice(DaemonNotice, Option<WindowKey>),
    /// The grid of one terminal changed size.
    RedrawPane(PaneId),
    Redraw,
}

impl WindowEffect {
    pub(super) fn audience(&self) -> Audience {
        match self {
            Self::ConnectionChanged { .. }
            | Self::DropPane(_)
            | Self::SessionsChanged
            // Only the window whose search has the ticket takes it.
            | Self::FindAnswered { .. }
            | Self::AsksChanged { .. }
            | Self::PaneAttention(None)
            | Self::SeeQuestions
            | Self::PeersRead
            | Self::QuotaReset
            | Self::QuotaRead
            // Taken only by the card that asked for that ask.
            | Self::ShowExactCommand { .. }
            | Self::TimelineChanged
            | Self::HookRows
            | Self::Redraw => Audience::Every,
            // The first window drops its own while it rebuilds.
            Self::DropTree => Audience::AllButFirst,
            // Handled once: the first window places what other windows do not hold.
            // It rebuilds from the saved layout for every window.
            Self::KeepLayout
            | Self::Connected(_)
            | Self::ListedPanes { .. }
            | Self::Autosave
            | Self::SpawnNextRecall
            | Self::Notice(_, None)
            | Self::ReadDaemonSettings
            | Self::ResumeSlow(None) => Audience::First,
            Self::ReplaceGone(pane_id)
            | Self::ShowOutput(pane_id)
            | Self::DetachUnplaced(pane_id)
            | Self::PaneMetadata(pane_id)
            | Self::PaneAttention(Some(pane_id))
            | Self::WriteClipboard { pane_id, .. }
            | Self::CopyText { pane_id, .. }
            | Self::RedrawPane(pane_id) => Audience::Holder(*pane_id),
            Self::ShowAttached(attached) => Audience::Holder(attached.pane_id),
            Self::ResumeSlow(Some(asker)) => Audience::Asker(*asker),
            Self::OpenSpawned(spawned) => Audience::Asker(spawned.asker),
            Self::Notice(_, Some(asker)) => Audience::AskerOrFirst(*asker),
            // The answer also moves the queue of saved sessions on.
            Self::ResumeAnswered(answer) => Audience::AskerOrFirst(answer.pending.asked.window),
            Self::ForgetFinished(answer) => Audience::Asker(answer.0),
        }
    }

    /// What is left to end when no window takes this effect.
    pub(super) fn abandoned(&self) -> Option<Abandoned> {
        match self {
            Self::OpenSpawned(spawned) => Some(Abandoned {
                pane_id: spawned.pane_id,
                recall: matches!(spawned.purpose, SpawnPurpose::Recall { .. }),
            }),
            _ => None,
        }
    }

    /// The same for the next window. `None` when one window takes it whole, as an exact command:
    /// its text is never copied.
    pub(super) fn for_another_window(&self) -> Option<Self> {
        Some(match self {
            Self::ConnectionChanged { connected, reset } => Self::ConnectionChanged {
                connected: *connected,
                reset: *reset,
            },
            Self::DropPane(dropped) => Self::DropPane(dropped.clone()),
            Self::DropTree => Self::DropTree,
            Self::SessionsChanged => Self::SessionsChanged,
            Self::AsksChanged { before, resolved } => Self::AsksChanged {
                before: before.clone(),
                resolved: resolved.clone(),
            },
            Self::PaneAttention(None) => Self::PaneAttention(None),
            Self::SeeQuestions => Self::SeeQuestions,
            Self::PeersRead => Self::PeersRead,
            Self::QuotaReset => Self::QuotaReset,
            Self::QuotaRead => Self::QuotaRead,
            Self::TimelineChanged => Self::TimelineChanged,
            Self::HookRows => Self::HookRows,
            Self::Redraw => Self::Redraw,
            Self::KeepLayout
            | Self::Connected(_)
            | Self::ListedPanes { .. }
            | Self::OpenSpawned(_)
            | Self::ReplaceGone(_)
            | Self::ShowAttached(_)
            | Self::ShowOutput(_)
            | Self::DetachUnplaced(_)
            | Self::PaneMetadata(_)
            | Self::Autosave
            | Self::SpawnNextRecall
            | Self::FindAnswered { .. }
            | Self::PaneAttention(Some(_))
            | Self::ResumeSlow(_)
            | Self::ResumeAnswered(_)
            | Self::ForgetFinished(_)
            | Self::WriteClipboard { .. }
            | Self::CopyText { .. }
            | Self::ShowExactCommand { .. }
            | Self::ReadDaemonSettings
            | Self::Notice(..)
            | Self::RedrawPane(_) => return None,
        })
    }
}

impl fmt::Debug for WindowEffect {
    /// Nothing of what it carries: some of it is a command or terminal text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowEffect").finish_non_exhaustive()
    }
}

/// What a connection change does to a window's place in Pending Asks. The field keeps a reason
/// typed there, for when its approval is listed again.
pub(super) fn leave_connection(view: &mut ControlPlaneView, deny: &mut DenyField, reset: bool) {
    deny.close(&view.asks_hub.deny_reason_draft);
    view.asks_hub.clear_deny_reason_draft();
    if reset {
        view.connection_reset();
    }
}

impl WorkspaceView {
    /// Whether this window has any use for `effect`, if it is one of those it is for.
    pub(super) fn wants(&self, effect: &WindowEffect, cx: &gpui::App) -> bool {
        match effect {
            // Output changes nothing in a window that searches nothing, and costs it no walk
            // of its tree.
            WindowEffect::ShowOutput(_) => self.win.find_bar.open,
            WindowEffect::FindAnswered { ticket, .. } => self.awaits_find(*ticket, cx),
            WindowEffect::ShowExactCommand { target, reply } => {
                self.win.exact_view.takes(*target, reply)
            }
            _ => true,
        }
    }

    pub(super) fn apply_window_effect(
        &mut self,
        effect: WindowEffect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match effect {
            WindowEffect::ConnectionChanged { connected, reset } => {
                // First: nothing here may read a selection of the old connection.
                leave_connection(
                    &mut self.win.control_plane,
                    &mut self.win.asks_hub_deny,
                    reset,
                );
                self.apply_daemon_build(window, cx);
                if connected {
                    self.win.notices.connected();
                } else {
                    // Blurred only: the draft outlives the connection.
                    self.blur_agent_composer();
                }
                self.win.asks_hub_action_guard_until = None;
                self.win.agent_view_expanded_ask_id = None;
                self.win.expanded_timeline_events.clear();
                self.refresh_hook_inspector_rows(cx);
                self.sync_all_pane_attention(cx);
                if !connected {
                    self.find_disconnected(cx);
                }
            }
            WindowEffect::KeepLayout => self.keep_layout(cx),
            WindowEffect::DropTree => self.drop_tree(window, cx),
            WindowEffect::Connected(connection) => self.show_connection(*connection, window, cx),
            WindowEffect::ListedPanes { panes, live } => {
                self.show_listed_panes(panes, &live, window, cx);
            }
            WindowEffect::OpenSpawned(spawned) => {
                let Spawned {
                    pane_id,
                    purpose,
                    initial_size,
                    initial_cwd,
                    ..
                } = *spawned;
                self.on_pane_spawned(pane_id, purpose, initial_size, initial_cwd, window, cx);
            }
            WindowEffect::ReplaceGone(pane_id) => self.replace_gone(pane_id, cx),
            WindowEffect::ShowAttached(attached) => self.show_attached(&attached, window, cx),
            WindowEffect::DropPane(dropped) => self.drop_closed_pane(&dropped, window, cx),
            WindowEffect::ShowOutput(pane_id) => {
                self.sync_find_summary_from_active_canvas(pane_id, cx);
            }
            WindowEffect::DetachUnplaced(pane_id) => {
                let windows = self.app.model.read(cx).windows();
                if windows.holder(pane_id).is_none() {
                    self.shared.read(cx).daemon.detach_pane(pane_id);
                }
            }
            WindowEffect::PaneMetadata(pane_id) => self.refresh_tab_metadata_for_pane(pane_id, cx),
            WindowEffect::SessionsChanged => self.show_sessions(cx),
            WindowEffect::Autosave => self.autosave_layout(cx),
            WindowEffect::SpawnNextRecall => self.spawn_next_recall(cx),
            WindowEffect::FindAnswered { ticket, reply } => self.find_answered(ticket, reply, cx),
            WindowEffect::AsksChanged { before, resolved } => {
                if let Some(resolved) = resolved {
                    self.win
                        .control_plane
                        .resolved(&self.shared.read(cx).control_plane, resolved);
                    self.expire_applied_feedback(cx);
                } else {
                    self.win
                        .control_plane
                        .asks_changed(&self.shared.read(cx).control_plane);
                }
                // shortcut: only with a second window, so that one window is as before.
                if self.app.model.read(cx).windows().len() > 1 {
                    let pending = &self.shared.read(cx).control_plane.pending_asks;
                    self.win.question_dismiss.close_stale_dialog(pending);
                }
                self.prune_agent_view_expanded_ask(cx);
                self.arm_asks_hub_action_guard_if_shifted(Some(&before), cx);
                let _ = self.sync_asks_hub_deny_reason_editing(cx);
            }
            WindowEffect::PaneAttention(Some(pane_id)) => self.sync_pane_attention(pane_id, cx),
            WindowEffect::PaneAttention(None) => self.sync_all_pane_attention(cx),
            WindowEffect::SeeQuestions => self.observe_mthop_questions(window, cx),
            WindowEffect::PeersRead => self.expire_peer_notice(cx),
            WindowEffect::QuotaReset => self.reset_quota_sheet(cx),
            WindowEffect::QuotaRead => self.follow_quota(cx),
            WindowEffect::ResumeSlow(_) => {
                // Said where the account was chosen, with that sheet open.
                if !self.win.quota.say_slow(STILL_RESUMING) {
                    if matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView) {
                        self.say_about_resume(STILL_RESUMING, cx);
                    } else {
                        self.win.notices.resume_slow = true;
                    }
                }
            }
            WindowEffect::ResumeAnswered(answer) => self.show_resume_answer(*answer, window, cx),
            WindowEffect::ForgetFinished(answer) => {
                let (_, plan, reply) = *answer;
                self.show_forget_report(plan, &reply, window, cx);
            }
            WindowEffect::WriteClipboard { pane_id, text } => {
                self.apply_clipboard_write(pane_id, text, window, cx);
            }
            WindowEffect::CopyText { outcome, .. } => self.apply_pane_text(outcome, cx),
            WindowEffect::ShowExactCommand { target, reply } => {
                self.win.exact_view.apply(target, reply);
            }
            WindowEffect::TimelineChanged => self.prune_expanded_timeline_events(cx),
            WindowEffect::HookRows => self.refresh_hook_inspector_rows(cx),
            WindowEffect::ReadDaemonSettings => self.read_daemon_settings(cx),
            WindowEffect::Notice(notice, _) => self.win.notices.daemon_failed(notice),
            WindowEffect::RedrawPane(_) | WindowEffect::Redraw => cx.notify(),
        }
    }

    fn show_connection(
        &mut self,
        connection: Connection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Connection {
            existing_panes,
            pane_tags,
            daemon,
            restarted,
        } = connection;
        let changed = !same_daemon(self.shared.read(cx).layout_daemon, daemon, restarted);
        let none_live = existing_panes.is_empty();
        // A tree with live terminals on the same daemon is kept as it is, and unsaved:
        // another window may have written a newer layout since.
        let rebuild = changed || none_live || !self.shared.read(cx).persisted_hydrated;
        let previous = self
            .tree(cx)
            .active_project()
            .map(|p| (p.name.clone(), p.root_path.clone()));
        let was_bare = Selection::held(&self.tree(cx)).is_some_and(|selected| selected.bare);
        let reloaded = rebuild.then(|| self.reload_layout(daemon, restarted, window, cx));
        // A failed read or a dropped layout is no reason to write: another window's file
        // may be, or is, newer.
        let unread = matches!(reloaded, Some(Err(_)));
        let (saved, hold_save) = match reloaded {
            Some(Ok(latest)) => (latest.state, latest.superseded),
            Some(Err(err)) => {
                tracing::warn!(
                    kind = err.kind(),
                    "could not read workspace-ui.json; keeping the layout in memory"
                );
                (None, true)
            }
            None => (None, false),
        };
        if rebuild {
            self.shared.read(cx).hold_autosave.set(hold_save);
        }
        self.shared
            .update(cx, |shared, _| shared.layout_daemon = daemon);
        // Set aside while the terminals are listed: a reconcile here would judge the
        // draft against a half-built tree.
        let pinned = self.win.agent_composer_target.take();
        let live: HashSet<PaneId> = existing_panes.iter().map(|p| p.pane_id).collect();
        self.shared.update(cx, |shared, _| {
            shared.resume.set_tags(pane_tags);
            shared.resume.retry_failed();
        });
        if !rebuild {
            self.follow_file(|pane| live.contains(&pane), cx);
        }
        self.sync_existing_panes(existing_panes, window, cx);
        if !unread && self.shared.read(cx).resume.opens_tabs() {
            // Read in this window's turn, the file is the newest there is, and it must
            // say what is opened from now on.
            self.shared.read(cx).hold_autosave.set(false);
        }
        self.drop_dead_pane_status(&live, cx);
        if rebuild {
            let reselected =
                previous.is_some_and(|(name, root)| self.reselect_workspace(&name, &root, cx));
            if !reselected && !changed {
                self.select_workspace_with_tabs(cx);
            }
            if was_bare && reselected {
                self.win.keyless_pane = self.tree(cx).active_pane();
            }
            self.sync_focus(window, cx);
        }
        let prev_pane = self.tree(cx).active_pane();
        self.carry_agent_composer_draft(pinned, !changed, &live, cx);
        if self.tree(cx).active_pane() != prev_pane {
            self.sync_find_after_pane_switch(prev_pane, cx);
            self.sync_focus(window, cx);
        }
        // No workspace at all: `sync_existing_panes` asked for the first terminal.
        let mut auto_spawn = none_live && self.no_workspaces(cx);
        // Saved tabs come back, and then no other terminal is needed.
        self.resume_recall(cx);
        if (changed || none_live)
            && let Some(project) = self.tree(cx).active_project()
            && project.tabs.is_empty()
            && !self.shared.read(cx).resume.has_recall(project.id)
        {
            let project_id = project.id;
            self.spawn_tab_in_project(project_id, cx);
            auto_spawn = true;
        }
        self.shared.update(cx, |shared, _| {
            shared.hold_spawn_save = hold_save && auto_spawn
        });
        let unsaved = self
            .ui_state_saver
            .as_deref()
            .is_some_and(UiStateSaver::has_unsaved);
        if rebuild
            && !hold_save
            && !self.no_workspaces(cx)
            && (unsaved || self.layout_snapshot(cx) != saved)
        {
            self.schedule_ui_state_save(cx);
        }
        self.save_if_due(cx);
        self.shared.read(cx).daemon.list_pane_pids();
        self.sync_control_plane_active(cx);
        // The list above may be older than the pane a lost resume opened.
        let unheard = self
            .shared
            .update(cx, |shared, _| std::mem::take(&mut shared.resume_unheard));
        if unheard {
            self.find_unheard_resume(cx);
        }
    }

    fn show_listed_panes(
        &mut self,
        panes: Vec<PaneSummary>,
        live: &HashSet<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_file(|pane| live.contains(&pane), cx);
        // Asked for to find panes that have no tab; the others stay as they are.
        let missing: Vec<PaneSummary> = panes
            .into_iter()
            .filter(|pane| !self.is_placed(pane.pane_id, cx))
            .collect();
        // An empty list would ask for a first terminal.
        if missing.is_empty() {
            self.adopt_recorded(&HashMap::new(), cx);
        } else {
            self.sync_existing_panes(missing, window, cx);
            self.shared.read(cx).daemon.list_pane_pids();
            self.autosave_layout(cx);
        }
        self.save_if_due(cx);
        self.spawn_next_recall(cx);
    }

    fn show_attached(
        &mut self,
        attached: &AttachedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = attached.pane_id;
        if !self.tree(cx).contains_pane(pane_id) {
            tracing::debug!(
                %pane_id,
                "ignoring PaneAttached for pane no longer present in workspace"
            );
            // Another window may have it by now, and draws from the same attachment.
            if !self.is_placed(pane_id, cx) {
                self.shared.read(cx).daemon.detach_pane(pane_id);
            }
            return;
        }
        self.shared
            .update(cx, |shared, _| shared.resume.pane_shown(pane_id));
        let seq = attached.seq;
        let cols = attached.frame.cols.max(1);
        let rows = attached.frame.rows.max(1);
        let status = attached.summary.status;
        let canvas_to_update = self.ensure_pane_entry(pane_id, cols, rows, window, cx);
        let needs_kitty_resync = canvas_to_update
            .as_ref()
            .is_some_and(|canvas| canvas.read(cx).viewport().needs_kitty_resync());
        let last_seq = self
            .shared
            .read(cx)
            .panes
            .get(&pane_id)
            .and_then(|entry| entry.last_applied_seq);
        let is_stale_seq = last_seq.is_some_and(|prev| seq <= prev);
        if is_stale_seq && !needs_kitty_resync {
            self.find_pane_attached(pane_id, cx);
            if self.tree(cx).active_pane() == Some(pane_id)
                && !self.has_modal_or_inline_focus()
                && matches!(self.win.control_plane.surface_mode, SurfaceMode::Terminal)
            {
                self.focus_active_canvas(window, cx);
            }
            return;
        }
        let effective_status = self.shared.update(cx, |shared, _| {
            if !is_stale_seq && let Some(entry) = shared.panes.get_mut(&pane_id) {
                entry.status = status;
                entry.title = attached.summary.title.clone();
                if attached.summary.cwd.is_some() {
                    entry.cwd = attached.summary.cwd.clone();
                }
                entry.last_applied_seq = Some(seq);
            }
            shared.effective_pane_status(pane_id)
        });
        if let Some(canvas) = canvas_to_update {
            canvas.update(cx, |canvas, cx| {
                if !is_stale_seq {
                    if let Err(err) =
                        canvas.apply_delta_with_modes(&attached.frame, attached.key_mode, cx)
                    {
                        tracing::debug!(
                            %pane_id,
                            error = %err,
                            "failed to apply initial viewport snapshot"
                        );
                    }
                    canvas.set_pane_status(effective_status, cx);
                }
                if needs_kitty_resync {
                    canvas.apply_kitty_resync(&attached.frame.kitty, cx);
                }
            });
        }
        if let Some(cwd) = attached.summary.cwd.as_deref() {
            self.watch_path(Path::new(cwd));
        }
        self.refresh_tab_metadata_for_pane(pane_id, cx);
        self.shared.read(cx).daemon.frame_ack(pane_id, seq);
        if !is_stale_seq
            && let Some(&live_size) = self.shared.read(cx).last_reported_sizes.get(&pane_id)
            && (live_size != attached.summary.size
                || live_size.cols != attached.frame.cols
                || live_size.rows != attached.frame.rows)
        {
            self.shared
                .read(cx)
                .daemon
                .resize_pane(pane_id, live_size, true);
        }
        if self.tree(cx).active_pane() == Some(pane_id)
            && !self.has_modal_or_inline_focus()
            && matches!(self.win.control_plane.surface_mode, SurfaceMode::Terminal)
        {
            self.focus_active_canvas(window, cx);
        }
        self.find_pane_attached(pane_id, cx);
    }

    fn drop_closed_pane(
        &mut self,
        dropped: &DroppedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = dropped.pane_id;
        let prev_pane = self.tree(cx).active_pane();
        self.cancel_or_commit_rename_before_close(None, None, Some(pane_id), window, cx);
        if let Some(canvas) = &dropped.canvas
            && self.tree(cx).contains_pane(pane_id)
        {
            canvas.update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
        }
        self.win.canvases.remove(&pane_id);
        let close_outcome = self.edit_tree(cx, |tree| tree.close_pane(pane_id));
        self.after_pane_forgotten(pane_id, &dropped.before, cx);
        if let Ok(ClosePaneOutcome::Promoted {
            new_active_pane, ..
        }) = close_outcome
        {
            self.refresh_tab_metadata_for_pane(new_active_pane, cx);
        }
        self.prune_stale_overlays(cx);
        self.evict_hidden_tab_images(Some(window), cx);
        self.resync_visible_kitty_images(cx);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
    }

    fn show_resume_answer(
        &mut self,
        answer: ResumeAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let windows = self.app.model.read(cx).windows();
        if answer.current && !windows.is_open(answer.pending.asked.window) {
            if let Some(pane) = answer.orphan(windows) {
                self.shared.read(cx).daemon.close_pane(pane, false);
            }
            // The answer still moves the queue of saved sessions on.
            return self.resume_next(cx);
        }
        let ResumeAnswer {
            pending,
            outcome,
            pane,
            current,
        } = answer;
        self.win.notices.resume_slow = false;
        self.win
            .peer_notice
            .take_if(|notice| notice.text.as_ref() == STILL_RESUMING);
        if current {
            match pending.slot {
                Some(slot) => {
                    self.finish_slot_resume(pending, slot, outcome, pane, window, cx);
                }
                None => {
                    self.finish_row_resume(pending, outcome, pane, window, cx);
                    self.resume_next(cx);
                }
            }
        } else {
            self.find_unheard_resume(cx);
        }
    }

    fn show_forget_report(
        &mut self,
        plan: ForgetPlan,
        reply: &MthopForgetReply,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let report = plan.report(reply, |raw| self.shared.read(cx).sanitize(raw));
        self.win.peer_forget.leaving = report
            .leaves_by_itself()
            .then(|| self.dismiss_peer_report_later(window, cx));
        self.win.peer_forget.report = Some(report);
    }
}

#[cfg(test)]
mod tests {
    use termoth_protocol::{PaneId, TerminalSize};
    use termoth_ui::layout::{ProjectId, TabId};

    use super::{Abandoned, ControlPlaneView, DenyField, Spawned, WindowEffect, leave_connection};
    use crate::app_model::Windows;
    use crate::runtime::SpawnPurpose;

    fn answer(asker: crate::app_model::WindowKey) -> WindowEffect {
        WindowEffect::OpenSpawned(Box::new(Spawned {
            pane_id: PaneId(7),
            purpose: SpawnPurpose::Initial,
            asker,
            initial_size: TerminalSize {
                cols: 80,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            },
            initial_cwd: None,
        }))
    }

    #[test]
    fn a_spawned_terminal_reaches_the_window_that_asked() {
        let mut windows = Windows::default();
        let (first, second) = (windows.open(()), windows.open(()));
        let audience = answer(second).audience();
        assert!(windows.receives(second, audience));
        assert!(!windows.receives(first, audience));
    }

    /// No window takes it, so it is ended, unless one holds it already.
    #[test]
    fn a_spawned_terminal_of_a_closed_window_is_closed() {
        let mut windows = Windows::default();
        let (first, second) = (windows.open(()), windows.open(()));
        let effect = answer(second);
        windows.close(second);
        assert!(!windows.receives(first, effect.audience()));
        let abandoned = Abandoned {
            pane_id: PaneId(7),
            recall: false,
        };
        assert_eq!(effect.abandoned(), Some(abandoned));
        assert!(abandoned.ends(&windows));
        // Held elsewhere: a list placed it before the answer came.
        let held = windows.edit_tree(first, |tree| {
            tree.add_project(ProjectId(1), "api", "/api", TabId(1), "sh", PaneId(7))
        });
        assert!(held.is_ok());
        assert!(!abandoned.ends(&windows));
    }

    /// The reset drops the draft, so the field takes it first.
    #[test]
    fn a_typed_deny_reason_survives_a_connection_change() {
        for reset in [true, false] {
            let mut view = ControlPlaneView::default();
            let mut deny = DenyField::default();
            deny.open("approval-1".to_owned(), None);
            view.asks_hub.deny_reason_draft = "not on this branch".to_owned();
            leave_connection(&mut view, &mut deny, reset);
            assert_eq!(view.asks_hub.deny_reason_draft, "");
            assert_eq!(
                deny.open("approval-1".to_owned(), None).as_deref(),
                Some("not on this branch")
            );
        }
    }
}
