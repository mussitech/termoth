//! What the daemon says about asks, peers, the timeline and hooks, taken into the shared state,
//! and the text of it made safe to draw.

use std::collections::HashSet;

use gpui::SharedString;
use termoth_protocol::{
    ApprovalRequest, MAX_HOOK_EVENTS, MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES,
    PendingAskPriority,
};

use super::shared_state::SharedState;
use super::window_effects::WindowEffect;
use super::{MAX_QUESTION_LINE_BYTES, QuestionText};
use crate::chrome::asks_hub::PAYLOAD_TRUNCATION_BYTE_THRESHOLD;
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, REDACTOR_UNAVAILABLE_PLACEHOLDER, bounded_utf8_prefix,
    sanitize_display_text_opt,
};
use crate::control_plane_state::{
    DEFAULT_HOOK_EVENTS_LIMIT, HookHistoryUpdate, agent_question_parties,
};
use crate::runtime::DaemonUiEvent;

impl SharedState {
    /// The part of [`Self::handle_daemon_event`] about asks, peers, the timeline and hooks.
    pub(super) fn handle_control_event(
        &mut self,
        event: DaemonUiEvent,
        effects: &mut Vec<WindowEffect>,
    ) {
        match event {
            DaemonUiEvent::ApprovalRequest {
                request,
                event_seq,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                let before = self.blocking_ask_order();
                let raw_detail_len = match (
                    request.redacted_command.is_empty(),
                    request.reason.is_empty(),
                ) {
                    (false, false) => request
                        .redacted_command
                        .len()
                        .saturating_add(request.reason.len())
                        .saturating_add(" — ".len()),
                    (false, true) => request.redacted_command.len(),
                    (true, false) => request.reason.len(),
                    (true, true) => 0,
                };
                let target_pane = (request.pane_id.0 != 0).then_some(request.pane_id);
                let sanitized = ApprovalRequest {
                    approval_id: request.approval_id,
                    pane_id: request.pane_id,
                    summary: self.sanitize_control_plane_multiline(&request.summary),
                    redacted_command: self
                        .sanitize_control_plane_multiline(&request.redacted_command),
                    payload_sha256: request.payload_sha256,
                    risk_level: request.risk_level,
                    reason: self
                        .sanitize_control_plane_text(&request.reason, MAX_PROTOCOL_TEXT_BYTES),
                };
                let was_waiting =
                    target_pane.is_some_and(|pane_id| self.pane_waiting(pane_id).is_some());
                if self
                    .control_plane
                    .on_approval_request(&sanitized, event_seq)
                {
                    if raw_detail_len >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD
                        || sanitized.redacted_command.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD
                        || sanitized.reason.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD
                    {
                        self.truncated_ask_ids
                            .insert(format!("approval-{}", request.approval_id.0));
                    }
                    self.prune_truncated_ask_ids();
                    effects.push(WindowEffect::AsksChanged {
                        before,
                        resolved: None,
                    });
                    if let Some(pane_id) = target_pane {
                        if !was_waiting {
                            self.note_waiting_started(pane_id);
                        }
                        effects.push(WindowEffect::PaneAttention(Some(pane_id)));
                    }
                }
            }
            DaemonUiEvent::ApprovalResolved {
                approval_id,
                applied,
                reason,
                event_seq,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                let before = self.blocking_ask_order();
                let safe_reason = reason.as_deref().map(|r| self.sanitize(r));
                let affected_pane = self.control_plane.pane_for_approval(approval_id);
                let resolved = self.control_plane.on_approval_resolved(
                    approval_id,
                    applied,
                    safe_reason,
                    Some(event_seq),
                );
                self.prune_truncated_ask_ids();
                effects.push(WindowEffect::AsksChanged {
                    before,
                    resolved: Some(resolved),
                });
                effects.push(WindowEffect::PaneAttention(affected_pane));
            }
            DaemonUiEvent::PendingAsksSnapshot {
                mut asks,
                snapshot_seq,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                let before = self.blocking_ask_order();
                let mut snapshot_truncated_ids: HashSet<String> = HashSet::new();
                for ask in &mut asks {
                    let raw_truncated = ask.detail.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD;
                    ask.title = self.sanitize_control_plane_multiline(&ask.title);
                    ask.detail = self.sanitize_control_plane_multiline(&ask.detail);
                    if raw_truncated || ask.detail.len() >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD {
                        snapshot_truncated_ids.insert(
                            bounded_utf8_prefix(&ask.ask_id, MAX_PROTOCOL_TAG_BYTES).to_owned(),
                        );
                    }
                }
                let prev_gen = self.control_plane.snapshot_generation;
                self.control_plane.apply_pending_asks(asks, snapshot_seq);
                if self.control_plane.snapshot_generation != prev_gen {
                    self.truncated_ask_ids.extend(snapshot_truncated_ids);
                    self.prune_truncated_ask_ids();
                    effects.push(WindowEffect::AsksChanged {
                        before,
                        resolved: None,
                    });
                    effects.push(WindowEffect::PaneAttention(None));
                    self.refresh_question_texts();
                    effects.push(WindowEffect::SeeQuestions);
                }
            }
            DaemonUiEvent::MthopPeersSnapshot {
                mut peers,
                places,
                accounts,
                can_forget,
                bus,
                read_ms,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                for peer in &mut peers {
                    peer.name =
                        self.sanitize_control_plane_text(&peer.name, MAX_PROTOCOL_TAG_BYTES);
                    peer.agent = peer
                        .agent
                        .as_deref()
                        .map(|a| self.sanitize_control_plane_text(a, MAX_PROTOCOL_TAG_BYTES));
                }
                self.control_plane.mthop_bus = bus;
                self.control_plane.apply_mthop_peers(peers);
                // The peers settle who a question's title names.
                self.refresh_question_texts();
                self.control_plane.mthop_places = places;
                self.mthop_questions.peers_read(read_ms);
                self.control_plane.mthop_accounts = accounts;
                self.control_plane.mthop_can_forget = can_forget;
                if self.observe_sessions() {
                    effects.push(WindowEffect::SessionsChanged);
                    effects.push(WindowEffect::Autosave);
                }
                // The card follows the sessions as soon as they are known.
                effects.push(WindowEffect::SeeQuestions);
                effects.push(WindowEffect::PeersRead);
            }
            DaemonUiEvent::TimelineSnapshot {
                pane_id,
                mut events,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                for ev in &mut events {
                    ev.kind = self.sanitize_control_plane_text(&ev.kind, MAX_PROTOCOL_TAG_BYTES);
                    ev.summary = self.sanitize_control_plane_multiline(&ev.summary);
                }
                if self.control_plane.apply_timeline_for(pane_id, events) {
                    effects.push(WindowEffect::TimelineChanged);
                }
            }
            DaemonUiEvent::HookHistorySnapshot {
                update,
                decisions,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                // New events alone cannot refill a history that was cleared.
                if matches!(update, HookHistoryUpdate::New { .. })
                    && !self.control_plane.hook_events_loaded
                {
                    let limit = if self.control_plane.holds_full_history() {
                        u32::try_from(MAX_HOOK_EVENTS).unwrap_or(u32::MAX)
                    } else {
                        DEFAULT_HOOK_EVENTS_LIMIT
                    };
                    self.daemon.reload_hook_events(Some(limit));
                    return;
                }
                self.control_plane.apply_decisions(decisions);
                if self.control_plane.apply_hook_history(update) {
                    effects.push(WindowEffect::HookRows);
                }
            }
            DaemonUiEvent::HookEventsFailed {
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                self.control_plane.hook_events_failed = true;
            }
            DaemonUiEvent::ApprovalResolutionOutcome {
                approval_id,
                kind,
                reason,
                event_seq,
                connection_generation,
            } => {
                if !self.control_plane.accepts_generation(connection_generation) {
                    return;
                }
                let before = self.blocking_ask_order();
                let safe_reason = reason.as_deref().map(|r| self.sanitize(r));
                let affected_pane = self.control_plane.pane_for_approval(approval_id);
                let resolved = self.control_plane.on_approval_resolution_outcome(
                    approval_id,
                    kind,
                    safe_reason,
                    event_seq,
                );
                self.prune_truncated_ask_ids();
                effects.push(WindowEffect::AsksChanged {
                    before,
                    resolved: Some(resolved),
                });
                effects.push(WindowEffect::PaneAttention(affected_pane));
            }
            // Taken by the caller. Listed, so that a new event cannot be lost here.
            DaemonUiEvent::ApprovalLevelSent
            | DaemonUiEvent::Connected { .. }
            | DaemonUiEvent::ConnectionFailed { .. }
            | DaemonUiEvent::AgentReports { .. }
            | DaemonUiEvent::Disconnected { .. }
            | DaemonUiEvent::Find { .. }
            | DaemonUiEvent::PaneList { .. }
            | DaemonUiEvent::PanePids { .. }
            | DaemonUiEvent::RecallFailed { .. }
            | DaemonUiEvent::PaneGone { .. }
            | DaemonUiEvent::PaneSpawned { .. }
            | DaemonUiEvent::PaneAttached { .. }
            | DaemonUiEvent::RenderDelta { .. }
            | DaemonUiEvent::KeyModeChanged { .. }
            | DaemonUiEvent::PaneStatusUpdate { .. }
            | DaemonUiEvent::PaneClosed { .. }
            | DaemonUiEvent::ClipboardWrite { .. }
            | DaemonUiEvent::DropLeftOut { .. }
            | DaemonUiEvent::PaneText { .. }
            | DaemonUiEvent::HookEventNotice { .. }
            | DaemonUiEvent::MthopForgetFinished { .. }
            | DaemonUiEvent::MthopResumeFinished { .. }
            | DaemonUiEvent::MthopResumeSlow { .. }
            | DaemonUiEvent::MthopQuotaRead { .. }
            | DaemonUiEvent::ExactCommand { .. }
            | DaemonUiEvent::Error { .. } => {}
        }
    }

    pub(super) fn sanitize(&self, raw: &str) -> String {
        sanitize_display_text_opt(self.redactor.as_deref(), raw, DEFAULT_MAX_DISPLAY_CHARS)
    }

    pub(super) fn sanitize_control_plane_text(&self, raw: &str, max_bytes: usize) -> String {
        if raw.is_empty() {
            return String::new();
        }
        match self.redactor.as_deref() {
            Some(redactor) => redactor.redact_and_sanitize(raw, true, max_bytes),
            None => REDACTOR_UNAVAILABLE_PLACEHOLDER.to_owned(),
        }
    }

    pub(super) fn sanitize_control_plane_multiline(&self, raw: &str) -> String {
        if raw.is_empty() {
            return String::new();
        }
        match self.redactor.as_deref() {
            Some(redactor) => redactor.redact_and_sanitize(raw, false, MAX_PROTOCOL_TEXT_BYTES),
            None => REDACTOR_UNAVAILABLE_PLACEHOLDER.to_owned(),
        }
    }

    pub(super) fn blocking_ask_order(&self) -> Vec<String> {
        self.control_plane
            .pending_asks
            .iter()
            .filter(|ask| {
                matches!(
                    ask.priority,
                    PendingAskPriority::P0Critical | PendingAskPriority::P1Approval
                )
            })
            .map(|ask| ask.ask_id.clone())
            .collect()
    }

    pub(super) fn prune_truncated_ask_ids(&mut self) {
        self.truncated_ask_ids.retain(|id| {
            self.control_plane
                .pending_asks
                .iter()
                .any(|ask| ask.ask_id == *id)
        });
    }

    pub(super) fn refresh_question_texts(&mut self) {
        let texts = self
            .control_plane
            .pending_asks
            .iter()
            .filter_map(|ask| {
                let (asker, asked) = agent_question_parties(ask, &self.control_plane.mthop_peers)?;
                let line = ask.detail.lines().find(|line| !line.trim().is_empty());
                // Redacted whole, then cut: a cut could split a secret past recognising.
                let line = self.sanitize(line.unwrap_or_default().trim());
                let cut = bounded_utf8_prefix(&line, MAX_QUESTION_LINE_BYTES);
                let first_line = if cut.len() < line.len() {
                    format!("{cut}…")
                } else {
                    line
                };
                let text = QuestionText {
                    asker: SharedString::from(self.sanitize(asker)),
                    asked: SharedString::from(self.sanitize(asked)),
                    first_line: SharedString::from(first_line),
                };
                Some((ask.ask_id.clone(), text))
            })
            .collect();
        self.question_texts = texts;
    }
}
