//! What the daemon says about the connection and the terminals, taken into the shared state once
//! for the whole process. It knows no window.

use std::collections::HashSet;
use std::path::Path;

use gpui::{App, Entity};
use termoth_protocol::{PaneId, PaneStatus, PaneStatusUpdate};
use termoth_ui::TerminalCanvas;

use super::shared_state::SharedState;
use super::window_effects::{Connection, DroppedPane, ResumeAnswer, Spawned, WindowEffect};
use super::{DaemonNotice, daemon_error_notice, path_drop, quota, watch_path};
use crate::chrome::footer::DaemonConnectionState;
use crate::control_plane_state::DEFAULT_TIMELINE_LIMIT;
use crate::control_plane_state::PaneAttentionState;
use crate::runtime::{DaemonBuild, DaemonUiEvent, same_daemon};

impl SharedState {
    /// Takes a daemon event into the shared state and lists, in order, what it asks of the
    /// windows. It knows no window: [`super::daemon_pump`] does that part.
    pub(super) fn handle_daemon_event(
        &mut self,
        event: DaemonUiEvent,
        effects: &mut Vec<WindowEffect>,
        cx: &mut App,
    ) {
        match event {
            DaemonUiEvent::ApprovalLevelSent => effects.push(WindowEffect::ReadDaemonSettings),
            DaemonUiEvent::Connected {
                existing_panes,
                pane_tags,
                embedded,
                daemon_build,
                daemon,
                restarted,
                connection_generation,
            } => {
                if !self.daemon.accept_connection(connection_generation) {
                    return;
                }
                tracing::info!(
                    existing_panes = existing_panes.len(),
                    embedded,
                    connection_generation,
                    "connected to termothd"
                );
                self.daemon_state = DaemonConnectionState::Connected;
                self.daemon_embedded = embedded;
                self.daemon_error = None;
                self.daemon_build = daemon_build;
                self.truncated_ask_ids.clear();
                self.control_plane.on_connected(connection_generation);
                // Before the rest, which may ask whether a sheet is open.
                self.dismiss.connection_changed();
                effects.push(WindowEffect::QuotaReset);
                effects.push(WindowEffect::ConnectionChanged {
                    connected: true,
                    reset: true,
                });
                self.mthop_questions.reconnected();
                // A wait that went on while disconnected has no known start.
                self.waiting_seen_ms.clear();
                self.agent_bar.panes.forget_reports();
                self.reset_connection_tracking(cx);
                self.quota = quota::QuotaState::default();
                // Before the rest, as another daemon may give the same ids to other terminals.
                if existing_panes.is_empty() || !same_daemon(self.layout_daemon, daemon, restarted)
                {
                    effects.push(WindowEffect::KeepLayout);
                    effects.push(WindowEffect::DropTree);
                }
                effects.push(WindowEffect::Connected(Box::new(Connection {
                    existing_panes,
                    pane_tags,
                    daemon,
                    restarted,
                })));
            }
            DaemonUiEvent::ConnectionFailed {
                connection_generation,
                message,
                retry,
            } => {
                // Also while waiting, when no connection is active to compare against.
                if !self.daemon.is_current_generation(connection_generation) {
                    return;
                }
                self.daemon_state = DaemonConnectionState::Disconnected;
                self.daemon_embedded = false;
                self.daemon_build = DaemonBuild::Current;
                self.truncated_ask_ids.clear();
                self.daemon_error = Some(self.sanitize(&message));
                // A failed attempt of a connection never active resets nothing.
                let reset = self.control_plane.accepts_generation(connection_generation);
                if reset {
                    self.question_texts.clear();
                    self.control_plane.on_disconnected();
                }
                self.dismiss.connection_changed();
                effects.push(WindowEffect::ConnectionChanged {
                    connected: false,
                    reset,
                });
                self.reset_connection_tracking(cx);
                if retry {
                    self.daemon.wait_for_daemon(connection_generation);
                }
            }
            DaemonUiEvent::Disconnected {
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                self.daemon_state = DaemonConnectionState::Disconnected;
                self.daemon_embedded = false;
                self.daemon_build = DaemonBuild::Current;
                self.truncated_ask_ids.clear();
                self.control_plane.on_disconnected();
                self.dismiss.connection_changed();
                effects.push(WindowEffect::QuotaReset);
                effects.push(WindowEffect::ConnectionChanged {
                    connected: false,
                    reset: true,
                });
                self.resume.connection_lost();
                self.question_texts.clear();
                self.reset_connection_tracking(cx);
                self.quota = quota::QuotaState::default();
                self.daemon.wait_for_daemon(connection_generation);
            }
            DaemonUiEvent::Find {
                ticket,
                reply,
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    effects.push(WindowEffect::FindAnswered { ticket, reply });
                }
            }
            DaemonUiEvent::AgentReports {
                reports,
                waits,
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    self.apply_agent_reports(&reports, &waits, cx);
                }
            }
            DaemonUiEvent::PaneList {
                panes,
                pane_tags,
                asked_at,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                if self.resume.defer_pane_list(asked_at) {
                    return;
                }
                let live: HashSet<PaneId> = panes
                    .iter()
                    .filter(|pane| !matches!(pane.status, PaneStatus::Exited { .. }))
                    .map(|pane| pane.pane_id)
                    .collect();
                self.resume.set_tags(pane_tags);
                effects.push(WindowEffect::ListedPanes { panes, live });
            }
            DaemonUiEvent::PanePids {
                daemon_pid,
                panes,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                if let Some(monitor) = self.monitor.as_ref() {
                    monitor.update_pane_pids(daemon_pid, &panes);
                }
                self.pane_pids = (Some(daemon_pid), panes);
            }
            DaemonUiEvent::PaneSpawned {
                pane_id,
                purpose,
                asker,
                initial_size,
                initial_cwd,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                effects.push(WindowEffect::OpenSpawned(Box::new(Spawned {
                    pane_id,
                    purpose,
                    asker,
                    initial_size,
                    initial_cwd,
                })));
            }
            DaemonUiEvent::RecallFailed {
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    self.resume.recall_failed();
                    effects.push(WindowEffect::SpawnNextRecall);
                }
            }
            DaemonUiEvent::PaneGone {
                pane_id,
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    effects.push(WindowEffect::ReplaceGone(pane_id));
                }
            }
            DaemonUiEvent::PaneAttached {
                attached,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                effects.push(WindowEffect::ShowAttached(attached));
            }
            DaemonUiEvent::RenderDelta {
                pane_id,
                seq,
                delta,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                let canvas = {
                    let Some(entry) = self.panes.get_mut(&pane_id) else {
                        effects.push(WindowEffect::DetachUnplaced(pane_id));
                        return;
                    };
                    if entry.last_applied_seq.is_some_and(|prev| seq <= prev) {
                        return;
                    }
                    entry.last_applied_seq = Some(seq);
                    entry.canvas.clone()
                };
                let resized = canvas.update(cx, |canvas, cx| {
                    let grid = (canvas.viewport().cols(), canvas.viewport().rows());
                    if let Err(err) = canvas.apply_delta(&delta, cx) {
                        tracing::debug!(%pane_id, error = %err, "failed to apply render delta");
                    }
                    grid != (canvas.viewport().cols(), canvas.viewport().rows())
                });
                // The footer shows the grid, also of a terminal that something covers.
                if resized {
                    effects.push(WindowEffect::RedrawPane(pane_id));
                }
                self.daemon.frame_ack(pane_id, seq);
                effects.push(WindowEffect::ShowOutput(pane_id));
            }
            DaemonUiEvent::KeyModeChanged {
                pane_id,
                key_mode,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                if let Some(canvas) = self.panes.get(&pane_id).map(|e| e.canvas.clone()) {
                    canvas.update(cx, |canvas, cx| {
                        if let Err(err) = canvas.sync_key_modes(key_mode, cx) {
                            tracing::debug!(%pane_id, error = %err, "failed to sync key mode state");
                        }
                    });
                }
            }
            DaemonUiEvent::PaneStatusUpdate {
                update,
                connection_generation,
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                let pane_id = update.pane_id;
                self.apply_pane_status_update(update, cx);
                effects.push(WindowEffect::PaneMetadata(pane_id));
            }
            DaemonUiEvent::PaneClosed {
                pane_id,
                connection_generation,
                ..
            } => {
                if !self.daemon.is_accepted_generation(connection_generation) {
                    return;
                }
                let before = self.forget_pane(pane_id);
                let canvas = self.panes.remove(&pane_id).map(|entry| entry.canvas);
                self.last_reported_sizes.remove(&pane_id);
                self.daemon.list_pane_pids();
                effects.push(WindowEffect::DropPane(Box::new(DroppedPane {
                    pane_id,
                    canvas,
                    before,
                })));
                effects.push(WindowEffect::Autosave);
            }
            // The control plane refresh this notice triggers happens in the runtime.
            DaemonUiEvent::ClipboardWrite {
                pane_id,
                text,
                connection_generation,
            } => {
                if self.daemon.accept_connection(connection_generation) {
                    effects.push(WindowEffect::WriteClipboard { pane_id, text });
                }
            }
            DaemonUiEvent::DropLeftOut {
                left_out,
                total,
                program,
            } => {
                let notice = DaemonNotice {
                    text: path_drop::left_out_notice(left_out, total, program.as_deref()),
                    important: false,
                };
                effects.push(WindowEffect::Notice(notice, None));
            }
            DaemonUiEvent::PaneText {
                pane_id,
                outcome,
                connection_generation,
            } => {
                if self.daemon.accept_connection(connection_generation) {
                    effects.push(WindowEffect::CopyText { pane_id, outcome });
                }
            }
            DaemonUiEvent::HookEventNotice { .. } => {}
            DaemonUiEvent::MthopResumeSlow {
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    let asker = self.peer_resume.as_ref();
                    effects.push(WindowEffect::ResumeSlow(
                        asker.map(|pending| pending.asked.window),
                    ));
                }
            }
            DaemonUiEvent::MthopResumeFinished {
                outcome,
                pane,
                connection_generation,
            } => {
                let Some(pending) = self.peer_resume.take() else {
                    return;
                };
                let current = self.daemon.is_accepted_generation(connection_generation);
                effects.push(WindowEffect::ResumeAnswered(Box::new(ResumeAnswer {
                    pending,
                    outcome,
                    pane,
                    current,
                })));
            }
            DaemonUiEvent::MthopQuotaRead {
                quota,
                connection_generation,
            } => {
                if self.daemon.is_accepted_generation(connection_generation) {
                    self.take_quota(quota);
                    effects.push(WindowEffect::QuotaRead);
                }
            }
            DaemonUiEvent::MthopForgetFinished { reply } => {
                if let Some((asker, plan)) = self.forgetting.take() {
                    effects.push(WindowEffect::ForgetFinished(Box::new((asker, plan, reply))));
                    // Forgetting also deletes messages, which may have been open questions.
                    self.daemon.list_mthop_peers_and_asks();
                }
            }
            event @ (DaemonUiEvent::ApprovalRequest { .. }
            | DaemonUiEvent::ApprovalResolved { .. }
            | DaemonUiEvent::PendingAsksSnapshot { .. }
            | DaemonUiEvent::MthopPeersSnapshot { .. }
            | DaemonUiEvent::TimelineSnapshot { .. }
            | DaemonUiEvent::HookHistorySnapshot { .. }
            | DaemonUiEvent::HookEventsFailed { .. }
            | DaemonUiEvent::ApprovalResolutionOutcome { .. }) => {
                self.handle_control_event(event, effects)
            }
            DaemonUiEvent::ExactCommand { target, reply } => {
                effects.push(WindowEffect::ShowExactCommand { target, reply });
            }
            DaemonUiEvent::Error {
                context,
                message,
                reason,
                asker,
            } => {
                let safe_message = self.sanitize(&message);
                tracing::warn!(context, error = %safe_message, "daemon RPC reported error");
                // No first terminal is coming, so the next tab opened by hand is saved.
                if context == "spawn_pane" {
                    self.hold_spawn_save = false;
                }
                let notice = DaemonNotice {
                    text: daemon_error_notice(context, reason),
                    important: context == "restart_daemon",
                };
                effects.push(WindowEffect::Notice(notice, asker));
            }
        }
    }

    pub(super) fn apply_pane_status_update(&mut self, update: PaneStatusUpdate, cx: &mut App) {
        let pane_id = update.pane_id;
        let status = update.status;
        let last_exit_code = update.last_exit_code;
        let new_cwd = update.cwd.clone();
        // A pane that already waited keeps its start, known or not.
        let started_waiting =
            status == PaneStatus::NeedsYou && self.pane_waiting(pane_id).is_none();
        let target_canvas = if let Some(entry) = self.panes.get_mut(&pane_id) {
            entry.status = status;
            if status != PaneStatus::NeedsYou {
                self.agent_bar.panes.end_wait(pane_id);
            }
            if update.title.is_some() {
                entry.title = update.title;
            }
            if update.cwd.is_some() {
                entry.told_cwd |= entry.cwd.is_some() && entry.cwd != update.cwd;
                entry.cwd = update.cwd;
            }
            if last_exit_code.is_some() {
                entry.last_exit_code = last_exit_code;
            }
            Some(entry.canvas.clone())
        } else {
            None
        };
        if started_waiting {
            self.note_waiting_started(pane_id);
        }
        let effective_status = self.effective_pane_status(pane_id);
        if let Some(canvas) = target_canvas {
            canvas.update(cx, |canvas, cx| {
                canvas.set_pane_status(effective_status, cx);
            });
        }
        if let Some(cwd) = new_cwd.as_deref() {
            watch_path(self.git.as_deref(), Path::new(cwd));
        }
    }

    pub(super) fn effective_pane_status(&self, pane_id: PaneId) -> PaneStatus {
        let base = self
            .panes
            .get(&pane_id)
            .map_or(PaneStatus::Idle, |entry| entry.status);
        // Without the daemon a live state is only the last one heard.
        if !matches!(self.daemon_state, DaemonConnectionState::Connected)
            && !matches!(base, PaneStatus::Exited { .. })
        {
            return PaneStatus::Idle;
        }
        match self.control_plane.pane_attention_override(pane_id) {
            Some(PaneAttentionState::Stuck) => PaneStatus::Stuck,
            Some(PaneAttentionState::NeedsYou) => match base {
                PaneStatus::Stuck => PaneStatus::Stuck,
                PaneStatus::Exited { code } if code != 0 && code != crate::chrome::UNKNOWN_EXIT => {
                    PaneStatus::Exited { code }
                }
                _ => PaneStatus::NeedsYou,
            },
            None => base,
        }
    }

    pub(super) fn reset_connection_tracking(&mut self, cx: &mut App) {
        self.last_reported_sizes.clear();
        let canvases: Vec<Entity<TerminalCanvas>> = self
            .panes
            .values_mut()
            .map(|entry| {
                entry.last_applied_seq = None;
                entry.canvas.clone()
            })
            .collect();
        for canvas in canvases {
            canvas.update(cx, |canvas, cx| {
                canvas.reset_reported_size();
                cx.notify();
            });
        }
        if let Some(monitor) = self.monitor.as_ref() {
            monitor.clear_targets();
        }
        self.pane_pids = (None, Vec::new());
    }

    /// Takes out what is shared and hangs on a terminal that is gone or being replaced. Returns
    /// the order of the blocking asks from before.
    pub(super) fn forget_pane(&mut self, pane_id: PaneId) -> Vec<String> {
        let before = self.blocking_ask_order();
        self.resume.pane_closed(pane_id);
        if self.control_plane.on_pane_closed(pane_id) {
            self.daemon.list_timeline(None, DEFAULT_TIMELINE_LIMIT);
        }
        self.prune_truncated_ask_ids();
        self.waiting_seen_ms.remove(&pane_id);
        self.agent_bar.forget(pane_id);
        before
    }
}
