//! What one window shows of the control plane: its surface, its place in Pending Asks with the
//! reason typed there, Settings, the inspector and the timeline filter. The asks themselves are
//! in [`ControlPlaneState`], and every choice here is held by id: one that left the list is let
//! go of, never replaced by whatever took its place.

use termoth_protocol::{ApprovalDecision, ApprovalId, PaneId, PendingAskSource, PendingAskSummary};

use super::{
    ControlPlaneState, MAX_DENY_REASON_DRAFT_BYTES, PendingAsksHubState, PendingResolutionRequest,
    Resolution, ResolutionFeedback, ResolutionFeedbackKind, SettingsSection, SurfaceMode,
    is_ask_resolvable, truncate_utf8,
};
use crate::app_model::WindowKey;
use crate::chrome::card_preview::hides_text;
use crate::exact_view::ExactTarget;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ControlPlaneView {
    /// The window this is the view of.
    window: WindowKey,
    pub surface_mode: SurfaceMode,
    pub asks_hub: PendingAsksHubState,
    /// Settings has a tab.
    pub settings_open: bool,
    /// The Settings screen is what is on screen; never true while it has no tab.
    pub settings_shown: bool,
    pub settings_section: SettingsSection,
    pub inspector_open: bool,
    pub timeline_filter_pane: Option<PaneId>,
}

impl ControlPlaneView {
    #[must_use]
    pub fn for_window(window: WindowKey) -> Self {
        Self {
            window,
            ..Self::default()
        }
    }

    /// Lets go of what was of the connection that ended or was replaced.
    pub fn connection_reset(&mut self) {
        self.timeline_filter_pane = None;
        self.asks_hub.selected_ask_id = None;
        self.asks_hub.follow = None;
        self.asks_hub.followed = false;
        self.asks_hub.expanded_ask_id = None;
        self.asks_hub.deny_reason_draft.clear();
        self.asks_hub.last_feedback = None;
    }

    /// Takes in how an approval ended. One never shown or answered has nothing to report.
    pub fn resolved(&mut self, plane: &ControlPlaneState, resolution: Resolution) {
        let Resolution {
            approval_id,
            kind,
            detail,
            tracked,
            applied_before,
            answered_in,
        } = resolution;
        // An answer given in another window has its result there.
        let mine = answered_in.is_none_or(|window| window == self.window);
        let shown = self
            .asks_hub
            .last_feedback
            .as_ref()
            .filter(|fb| fb.approval_id == approval_id);
        if !mine {
            // A band of an earlier answer here would take the other window's result.
            if shown.is_some() {
                self.asks_hub.last_feedback = None;
            }
        } else if tracked || shown.is_some() {
            let already_applied = applied_before
                || shown.is_some_and(|fb| fb.kind == ResolutionFeedbackKind::Applied);
            let detail = match kind {
                ResolutionFeedbackKind::Failed => detail,
                // The same outcome said again without a reason keeps the one shown.
                _ => detail.or_else(|| {
                    shown
                        .filter(|fb| fb.kind == kind)
                        .and_then(|fb| fb.detail.clone())
                }),
            };
            if kind == ResolutionFeedbackKind::Applied || !already_applied {
                self.asks_hub.last_feedback = Some(ResolutionFeedback {
                    approval_id,
                    kind,
                    detail,
                });
            }
        }
        if mine && kind == ResolutionFeedbackKind::Failed {
            // The card is still there to be decided.
            self.asks_hub.follow = None;
        }
        self.asks_changed(plane);
    }

    /// Run after every change to the pending asks: a choice goes with its ask.
    pub fn asks_changed(&mut self, plane: &ControlPlaneState) {
        let listed = |id: &str| plane.pending_asks.iter().any(|ask| ask.ask_id == id);
        if !self.asks_hub.selected_ask_id.as_deref().is_some_and(listed) {
            if self.asks_hub.open {
                // CAS anti-trap invariant: while the hub is already open, never silently
                // auto-promote another ask under the user's cursor when the selected ask
                // disappears or while selection is empty and new asks arrive. The exception
                // is an ask the person just decided here: the next one follows it, and the
                // view's action guard keeps a second press off it.
                let selected = self.asks_hub.selected_ask_id.take();
                let follow = self
                    .asks_hub
                    .follow
                    .take_if(|(decided, _)| Some(decided.as_str()) == selected.as_deref());
                self.asks_hub.selected_ask_id = follow.and_then(|(_, next)| {
                    next.iter()
                        .find_map(|&id| {
                            plane
                                .pending_asks
                                .iter()
                                .find(|ask| ask.approval_id == Some(id) && is_ask_resolvable(ask))
                        })
                        .map(|ask| ask.ask_id.clone())
                });
                self.asks_hub.followed = self.asks_hub.selected_ask_id.is_some();
                self.asks_hub.deny_reason_draft.clear();
            } else {
                self.select_first(plane);
            }
        }

        if !self.asks_hub.expanded_ask_id.as_deref().is_some_and(listed) {
            self.asks_hub.expanded_ask_id = None;
        }
    }

    fn select_first(&mut self, plane: &ControlPlaneState) {
        let first = plane.pending_asks.first().map(|ask| ask.ask_id.clone());
        if self.asks_hub.selected_ask_id != first {
            self.asks_hub.selected_ask_id = first;
            self.asks_hub.deny_reason_draft.clear();
        }
    }

    /// Takes the questions the daemon reported closed, by id and time, off the list.
    pub fn drop_dismissed_questions(
        &mut self,
        plane: &mut ControlPlaneState,
        closed: &[(String, u64)],
    ) {
        plane.mark_questions_dismissed(closed);
        let next = self.question_nearest_a_leaving_selection(plane);
        plane.remove_dismissed_questions();
        self.asks_changed(plane);
        if let Some(next) = next {
            self.asks_hub.selected_ask_id = next;
            self.collapse_inspect_off_selection();
        }
    }

    /// `Some` when the selected ask is one that is leaving: the question nearest to it, or
    /// nothing. Never an approval, which the approve key would then act on.
    fn question_nearest_a_leaving_selection(
        &self,
        plane: &ControlPlaneState,
    ) -> Option<Option<String>> {
        let selected = self.asks_hub.selected_ask_id.as_deref()?;
        let from = plane
            .pending_asks
            .iter()
            .position(|ask| ask.ask_id == selected)?;
        if !plane.is_dismissed_question(plane.pending_asks.get(from)?) {
            return None;
        }
        let nearest = plane
            .pending_asks
            .iter()
            .enumerate()
            .filter(|(_, ask)| {
                ask.source == PendingAskSource::MthopMessage && !plane.is_dismissed_question(ask)
            })
            // The one after, when two are as near.
            .min_by_key(|&(at, _)| (at.abs_diff(from), at < from));
        Some(nearest.map(|(_, ask)| ask.ask_id.clone()))
    }

    /// Lets go of what was about a terminal the control plane has just dropped. Returns whether
    /// the timeline filter was on it.
    pub fn pane_gone(&mut self, plane: &ControlPlaneState, pane_id: PaneId) -> bool {
        let filtered = self.timeline_filter_pane == Some(pane_id);
        if filtered {
            self.timeline_filter_pane = None;
        }
        self.asks_changed(plane);
        filtered
    }

    /// Filters the timeline to `pane_id`, dropping the rows of the previous filter. Returns
    /// whether it changed, so the caller lists the timeline again.
    pub fn set_timeline_filter_pane(
        &mut self,
        plane: &mut ControlPlaneState,
        pane_id: Option<PaneId>,
    ) -> bool {
        if self.timeline_filter_pane == pane_id {
            return false;
        }
        self.timeline_filter_pane = pane_id;
        plane.set_window_timeline(self.window, pane_id);
        true
    }

    /// Validates and locks an interactive CAS approval resolution for `ask_id`, with the reason
    /// typed here for a deny.
    ///
    /// Returns `None` if `ask_id` is not pending, is not one that can be resolved, or has a
    /// resolution already in flight.
    #[must_use]
    pub fn begin_resolution(
        &mut self,
        plane: &mut ControlPlaneState,
        ask_id: &str,
        decision: ApprovalDecision,
    ) -> Option<PendingResolutionRequest> {
        let (approval_id, expected_payload_sha256) = plane.lock_resolution(ask_id, self.window)?;
        let selected = self.asks_hub.selected_ask_id.as_deref() == Some(ask_id);
        self.asks_hub.follow = plane
            .pending_asks
            .iter()
            .position(|ask| selected && ask.ask_id == ask_id)
            .map(|at| {
                let after = plane.pending_asks.iter().skip(at + 1);
                let wrapped = plane.pending_asks.iter().take(at);
                let next = after.chain(wrapped).filter_map(|ask| ask.approval_id);
                (ask_id.to_owned(), next.collect())
            });

        let reason = match decision {
            ApprovalDecision::Approve => None,
            ApprovalDecision::Deny => {
                let trimmed = self.asks_hub.deny_reason_draft.trim();
                (!trimmed.is_empty())
                    .then(|| truncate_utf8(trimmed, MAX_DENY_REASON_DRAFT_BYTES).to_owned())
            }
        };
        self.asks_hub.deny_reason_draft.clear();

        Some(PendingResolutionRequest {
            approval_id,
            expected_payload_sha256,
            decision,
            reason,
        })
    }

    /// Toggles the read-only expanded redacted-payload inspection state (`v` shortcut) for
    /// `ask_id`. Strictly inspection-only: it never approves or denies.
    pub fn toggle_inspect_ask(&mut self, plane: &ControlPlaneState, ask_id: &str) {
        if self.asks_hub.expanded_ask_id.as_deref() == Some(ask_id) {
            self.asks_hub.expanded_ask_id = None;
            return;
        }
        // The approve key acts on the selection, so the inspected ask becomes the selected one.
        if self.select_ask(plane, ask_id) {
            self.asks_hub.expanded_ask_id = Some(ask_id.to_owned());
        }
    }

    /// An inspected card closes when the selection moves off it.
    fn collapse_inspect_off_selection(&mut self) {
        if self.asks_hub.expanded_ask_id != self.asks_hub.selected_ask_id {
            self.asks_hub.expanded_ask_id = None;
        }
    }

    /// The approval whose card is open on screen, whose exact command may be shown. The Pending
    /// Asks Hub covers Agent View, so its card is the open one while it is up.
    #[must_use]
    pub fn exact_target(
        &self,
        plane: &ControlPlaneState,
        agent_view_expanded: Option<&str>,
    ) -> Option<ExactTarget> {
        let expanded = if self.asks_hub.open {
            // The selected card previews the exact command when its text hides part of it.
            self.asks_hub.expanded_ask_id.as_deref().or_else(|| {
                self.selected_ask(plane)
                    .filter(|ask| hides_text(&ask.detail))
                    .map(|ask| ask.ask_id.as_str())
            })
        } else if self.surface_mode == SurfaceMode::AgentView {
            agent_view_expanded
        } else {
            None
        }?;
        let ask = plane
            .pending_asks
            .iter()
            .find(|ask| ask.ask_id == expanded && is_ask_resolvable(ask))?;
        Some(ExactTarget {
            approval_id: ask.approval_id?,
            digest: ask.payload_sha256?,
            connection_generation: plane.active_connection_generation()?,
        })
    }

    /// The approval whose "Applied" band is up.
    #[must_use]
    pub fn applied_feedback(&self) -> Option<ApprovalId> {
        self.asks_hub
            .last_feedback
            .as_ref()
            .filter(|fb| fb.kind == ResolutionFeedbackKind::Applied)
            .map(|fb| fb.approval_id)
    }

    /// Takes that band down, `true` when it was still the one of `approval_id`.
    pub fn expire_applied_feedback(&mut self, approval_id: ApprovalId) -> bool {
        let expired = self.applied_feedback() == Some(approval_id);
        if expired {
            self.asks_hub.last_feedback = None;
        }
        expired
    }

    /// Returns the currently selected [`PendingAskSummary`], if any.
    #[must_use]
    pub fn selected_ask<'a>(&self, plane: &'a ControlPlaneState) -> Option<&'a PendingAskSummary> {
        let selected_id = self.asks_hub.selected_ask_id.as_deref()?;
        plane
            .pending_asks
            .iter()
            .find(|ask| ask.ask_id == selected_id)
    }

    /// Selects `ask_id` if it is pending, returning `true` when found. Clears any stale
    /// deny-reason draft when switching to a different ask.
    pub fn select_ask(&mut self, plane: &ControlPlaneState, ask_id: &str) -> bool {
        if !plane.pending_asks.iter().any(|ask| ask.ask_id == ask_id) {
            return false;
        }
        if self.asks_hub.selected_ask_id.as_deref() != Some(ask_id) {
            self.asks_hub.selected_ask_id = Some(ask_id.to_owned());
            self.asks_hub.deny_reason_draft.clear();
        }
        self.collapse_inspect_off_selection();
        true
    }

    /// Moves the selection to the next ask, wrapping around the list.
    pub fn select_next_ask(&mut self, plane: &ControlPlaneState) {
        self.step_selection(plane, true);
    }

    /// Moves the selection to the previous ask, wrapping around the list.
    pub fn select_prev_ask(&mut self, plane: &ControlPlaneState) {
        self.step_selection(plane, false);
    }

    fn step_selection(&mut self, plane: &ControlPlaneState, forward: bool) {
        let len = plane.pending_asks.len();
        if len == 0 {
            self.asks_hub.selected_ask_id = None;
            self.asks_hub.deny_reason_draft.clear();
            return;
        }
        let at = self
            .asks_hub
            .selected_ask_id
            .as_deref()
            .and_then(|id| plane.pending_asks.iter().position(|ask| ask.ask_id == id));
        let next = match at {
            Some(at) => (at + if forward { 1 } else { len - 1 }) % len,
            None if forward => 0,
            None => len - 1,
        };
        if let Some(ask) = plane.pending_asks.get(next)
            && self.asks_hub.selected_ask_id.as_deref() != Some(ask.ask_id.as_str())
        {
            self.asks_hub.selected_ask_id = Some(ask.ask_id.clone());
            self.asks_hub.deny_reason_draft.clear();
        }
        self.collapse_inspect_off_selection();
    }

    /// Opens the Pending Asks Hub.
    ///
    /// On a fresh open, selects the top highest-priority ask so a newly arrived blocking one is
    /// focused instead of a previously selected lower one. While already open, keeps the
    /// selection and never silently promotes another over one that disappeared.
    pub fn open_asks_hub(&mut self, plane: &ControlPlaneState) {
        let was_open = self.asks_hub.open;
        self.asks_hub.open = true;
        if !was_open {
            self.select_first(plane);
        }
        self.asks_changed(plane);
    }

    /// Closes the Pending Asks Hub and resets transient inspect/draft state.
    pub fn close_asks_hub(&mut self) {
        self.asks_hub.open = false;
        self.asks_hub.follow = None;
        self.asks_hub.followed = false;
        self.asks_hub.expanded_ask_id = None;
        self.asks_hub.deny_reason_draft.clear();
    }

    pub fn toggle_asks_hub(&mut self, plane: &ControlPlaneState) {
        if self.asks_hub.open {
            self.close_asks_hub();
        } else {
            self.open_asks_hub(plane);
        }
    }

    /// Toggles between [`SurfaceMode::Terminal`] and [`SurfaceMode::AgentView`].
    pub fn toggle_surface_mode(&mut self) {
        self.surface_mode = match self.surface_mode {
            SurfaceMode::Terminal => SurfaceMode::AgentView,
            SurfaceMode::AgentView => SurfaceMode::Terminal,
        };
    }

    /// Sets the active workspace surface explicitly.
    pub fn set_surface_mode(&mut self, mode: SurfaceMode) {
        self.surface_mode = mode;
    }

    /// Opens the Settings tab if needed and shows it on `section`.
    pub fn open_settings(&mut self, section: SettingsSection) {
        self.settings_open = true;
        self.settings_shown = true;
        self.settings_section = section;
    }

    /// Goes back to what is under Settings, keeping its tab.
    pub fn hide_settings(&mut self) {
        self.settings_shown = false;
    }

    /// Closes the Settings tab.
    pub fn close_settings(&mut self) {
        self.settings_open = false;
        self.settings_shown = false;
    }

    /// Returns `true` when any control-plane surface that benefits from the faster 5s background
    /// refresh cadence is currently open (Agent View, Pending Asks Hub, or Settings -> Hooks).
    #[must_use]
    pub const fn is_control_plane_active(&self) -> bool {
        matches!(self.surface_mode, SurfaceMode::AgentView)
            || self.asks_hub.open
            || self.inspector_open
            || (self.settings_shown && matches!(self.settings_section, SettingsSection::Agents))
    }
}
