use std::collections::BTreeSet;
use std::fmt;

use termoth_protocol::{
    ApprovalDecision, ApprovalId, ApprovalRequest, ApprovalRiskLevel, HookEventSummary,
    MAX_HOOK_EVENTS, MAX_MTHOP_PEERS, MAX_PENDING_ASKS, MAX_PROTOCOL_TEXT_BYTES,
    MAX_TIMELINE_EVENTS, MthopPeerSummary, PaneId, PaneStatus, PendingAskPriority,
    PendingAskSource, PendingAskSummary, TimelineEventSummary,
};
use termoth_theme::CursorState;

/// Transparent alias for [`PendingAskPriority`] used across control-plane state helpers.
pub type AskPriority = PendingAskPriority;

/// Maximum UTF-8 byte length stored for an interactive deny-reason draft in the Pending Asks Hub.
pub const MAX_DENY_REASON_DRAFT_BYTES: usize = 1024;

/// Default page limit requested when querying the daemon control-plane timeline.
pub const DEFAULT_TIMELINE_LIMIT: u32 = 200;

/// Default page limit requested when querying persisted daemon hook events.
pub const DEFAULT_HOOK_EVENTS_LIMIT: u32 = 200;

/// Active top-level surface displayed in the Termoth window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SurfaceMode {
    /// Primary 120Hz terminal workspace surface (default).
    #[default]
    Terminal,
    /// Secondary control-plane Agent View surface.
    AgentView,
}

/// Active section inside the Settings dock.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    #[default]
    General,
    Hooks,
    Shortcuts,
}

/// Control-plane attention elevation derived from unresolved asks targeting a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneAttentionState {
    /// Pane has an unresolved P1 approval or P2 reply ask awaiting user action.
    NeedsYou,
    /// Pane has an unresolved P0 critical ask requiring immediate intervention.
    Stuck,
}

impl PaneAttentionState {
    /// Converts this attention elevation into the corresponding daemon [`PaneStatus`].
    #[must_use]
    pub const fn as_pane_status(self) -> PaneStatus {
        match self {
            Self::NeedsYou => PaneStatus::NeedsYou,
            Self::Stuck => PaneStatus::Stuck,
        }
    }

    /// Converts this attention elevation into the canonical Termoth [`CursorState`].
    #[must_use]
    pub const fn as_cursor_state(self) -> CursorState {
        match self {
            Self::NeedsYou => CursorState::NeedsYou,
            Self::Stuck => CursorState::Stuck,
        }
    }
}

/// Outcome category for the most recent approval resolution banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolutionFeedbackKind {
    /// Compare-and-swap resolution succeeded and reached the waiting requester.
    Applied,
    /// Approval was already resolved, superseded, expired, or matched a stale digest.
    NotApplied,
    /// Resolution failed before reaching the daemon or timed out.
    Failed,
}

/// Short user-facing status banner describing the most recent approval resolution outcome.
///
/// Raw detail text is omitted from [`fmt::Debug`] (printing byte length only) so logs never
/// leak command text or user-entered reasons.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolutionFeedback {
    pub approval_id: ApprovalId,
    pub kind: ResolutionFeedbackKind,
    pub detail: Option<String>,
}

impl fmt::Debug for ResolutionFeedback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolutionFeedback")
            .field("approval_id", &self.approval_id)
            .field("kind", &self.kind)
            .field("detail_len", &self.detail.as_ref().map(String::len))
            .finish()
    }
}

/// Validated compare-and-swap approval resolution payload returned by
/// [`ControlPlaneState::begin_resolution`].
///
/// Digest bytes and optional deny reason text are omitted from [`fmt::Debug`] so logs never
/// leak SHA-256 digests or user text.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingResolutionRequest {
    pub approval_id: ApprovalId,
    pub expected_payload_sha256: [u8; 32],
    pub decision: ApprovalDecision,
    pub reason: Option<String>,
}

impl fmt::Debug for PendingResolutionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingResolutionRequest")
            .field("approval_id", &self.approval_id)
            .field(
                "expected_payload_sha256_len",
                &self.expected_payload_sha256.len(),
            )
            .field("decision", &self.decision)
            .field("reason_len", &self.reason.as_ref().map(String::len))
            .finish()
    }
}

/// UI-agnostic state for the Pending Asks Hub (`Cmd+J` / `Ctrl+J`).
///
/// Identifier, deny-reason draft, and feedback detail text are redacted in [`fmt::Debug`]
/// (printing byte lengths only) so structured logs never leak sensitive payloads.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct PendingAsksHubState {
    pub open: bool,
    pub selected_ask_id: Option<String>,
    pub expanded_ask_id: Option<String>,
    pub deny_reason_draft: String,
    pub last_feedback: Option<ResolutionFeedback>,
}

impl fmt::Debug for PendingAsksHubState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingAsksHubState")
            .field("open", &self.open)
            .field(
                "selected_ask_id_len",
                &self.selected_ask_id.as_ref().map(String::len),
            )
            .field(
                "expanded_ask_id_len",
                &self.expanded_ask_id.as_ref().map(String::len),
            )
            .field("deny_reason_draft_len", &self.deny_reason_draft.len())
            .field("last_feedback", &self.last_feedback)
            .finish()
    }
}

impl PendingAsksHubState {
    /// Replaces the deny-reason draft, clamping safely on a UTF-8 character boundary to
    /// [`MAX_DENY_REASON_DRAFT_BYTES`].
    pub fn set_deny_reason_draft(&mut self, draft: &str) {
        self.deny_reason_draft = truncate_utf8(draft, MAX_DENY_REASON_DRAFT_BYTES).to_owned();
    }

    /// Clears the deny-reason draft buffer.
    pub fn clear_deny_reason_draft(&mut self) {
        self.deny_reason_draft.clear();
    }

    /// Dismisses the most recent resolution feedback banner.
    pub fn clear_feedback(&mut self) {
        self.last_feedback = None;
    }
}

/// Pure-Rust, UI-agnostic mirror of the `termoth-daemon` M3 control plane.
///
/// Tracks pending user-attention asks (P0..P3), discovered read-only `mthop` peers,
/// redacted timeline activity, persisted hook events, in-flight CAS approval resolutions,
/// and modal/surface navigation flags without any GPUI dependency.
///
/// All free-text payloads are omitted from [`fmt::Debug`] (printing counts and metadata only)
/// so structured logs never leak command previews, summaries, or user reasons.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct ControlPlaneState {
    pub surface_mode: SurfaceMode,
    pub asks_hub: PendingAsksHubState,
    pub settings_open: bool,
    pub settings_section: SettingsSection,
    pub timeline_filter_pane: Option<PaneId>,
    pub pending_asks: Vec<PendingAskSummary>,
    pub mthop_peers: Vec<MthopPeerSummary>,
    pub timeline: Vec<TimelineEventSummary>,
    pub hook_events: Vec<HookEventSummary>,
    pub in_flight_resolutions: BTreeSet<ApprovalId>,
    pub snapshot_generation: u64,
    pub last_refreshed_at_ms: Option<u64>,
}

impl fmt::Debug for ControlPlaneState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlPlaneState")
            .field("surface_mode", &self.surface_mode)
            .field("asks_hub", &self.asks_hub)
            .field("settings_open", &self.settings_open)
            .field("settings_section", &self.settings_section)
            .field("timeline_filter_pane", &self.timeline_filter_pane)
            .field("pending_asks_count", &self.pending_asks.len())
            .field("mthop_peers_count", &self.mthop_peers.len())
            .field("timeline_count", &self.timeline.len())
            .field("hook_events_count", &self.hook_events.len())
            .field(
                "in_flight_resolutions_count",
                &self.in_flight_resolutions.len(),
            )
            .field("snapshot_generation", &self.snapshot_generation)
            .field("last_refreshed_at_ms", &self.last_refreshed_at_ms)
            .finish()
    }
}

/// Returns `true` when `ask` is an interactive CAS-resolvable approval with both an
/// [`ApprovalId`] and a non-zero 32-byte SHA-256 payload digest.
#[must_use]
pub fn is_ask_resolvable(ask: &PendingAskSummary) -> bool {
    matches!(ask.source, PendingAskSource::HookApproval)
        && matches!(
            ask.priority,
            PendingAskPriority::P0Critical | PendingAskPriority::P1Approval
        )
        && ask.approval_id.is_some()
        && ask.payload_sha256.is_some_and(|digest| digest != [0u8; 32])
}

impl ControlPlaneState {
    /// Replaces the pending-asks list from an authoritative daemon snapshot, enforcing
    /// deterministic P0..P3 sorting, [`MAX_PENDING_ASKS`] bounding, selection/inspect
    /// reconciliation, and pruning of stale in-flight resolution guards.
    pub fn apply_pending_asks(&mut self, mut asks: Vec<PendingAskSummary>) {
        sort_pending_asks(&mut asks);
        asks.truncate(MAX_PENDING_ASKS);
        self.pending_asks = asks;
        self.bump_generation();
        self.reconcile_selection_and_in_flight();
    }

    /// Replaces the discovered `mthop` peer list from an authoritative daemon snapshot,
    /// capped to [`MAX_MTHOP_PEERS`].
    pub fn apply_mthop_peers(&mut self, mut peers: Vec<MthopPeerSummary>) {
        peers.truncate(MAX_MTHOP_PEERS);
        self.mthop_peers = peers;
        self.bump_generation();
    }

    /// Applies a timeline snapshot if and only if `pane_filter` matches the currently active
    /// [`Self::timeline_filter_pane`], retaining the newest [`MAX_TIMELINE_EVENTS`] entries.
    pub fn apply_timeline(
        &mut self,
        pane_filter: Option<PaneId>,
        mut events: Vec<TimelineEventSummary>,
    ) {
        if pane_filter != self.timeline_filter_pane {
            return;
        }
        if events.len() > MAX_TIMELINE_EVENTS {
            let excess = events.len() - MAX_TIMELINE_EVENTS;
            events.drain(..excess);
        }
        self.timeline = events;
        self.bump_generation();
    }

    /// Replaces the persisted hook-events list from an authoritative daemon snapshot (newest
    /// first), capped to [`MAX_HOOK_EVENTS`].
    pub fn apply_hook_events(&mut self, mut events: Vec<HookEventSummary>) {
        events.truncate(MAX_HOOK_EVENTS);
        self.hook_events = events;
        self.bump_generation();
    }

    /// Updates [`Self::timeline_filter_pane`], clearing stale timeline rows when the filter
    /// changes and returning `true` so callers can trigger a fresh `list_timeline` RPC.
    pub fn set_timeline_filter_pane(&mut self, pane_id: Option<PaneId>) -> bool {
        if self.timeline_filter_pane == pane_id {
            return false;
        }
        self.timeline_filter_pane = pane_id;
        self.timeline.clear();
        true
    }

    /// Optimistically inserts a live pushed [`ApprovalRequest`] into [`Self::pending_asks`]
    /// immediately (zero round-trip wait) using the daemon's canonical `approval-{id}` identifier
    /// and priority mapping so a subsequent authoritative snapshot reconciles seamlessly.
    pub fn on_approval_request(&mut self, req: &ApprovalRequest) {
        let ask_id = format!("approval-{}", req.approval_id.0);
        if self
            .pending_asks
            .iter()
            .any(|ask| ask.approval_id == Some(req.approval_id) || ask.ask_id == ask_id)
        {
            self.reconcile_selection_only();
            return;
        }

        let priority = if req.risk_level == ApprovalRiskLevel::Critical {
            PendingAskPriority::P0Critical
        } else {
            PendingAskPriority::P1Approval
        };
        let pane_id = (req.pane_id.0 != 0).then_some(req.pane_id);
        let title = if req.summary.is_empty() {
            format!("Approval #{}", req.approval_id.0)
        } else {
            req.summary.clone()
        };
        let detail = match (req.redacted_command.is_empty(), req.reason.is_empty()) {
            (false, false) => format!("{} — {}", req.redacted_command, req.reason),
            (false, true) => req.redacted_command.clone(),
            (true, false) => req.reason.clone(),
            (true, true) => String::new(),
        };
        let created_at_ms = self
            .pending_asks
            .iter()
            .map(|ask| ask.created_at_ms)
            .max()
            .unwrap_or(0)
            .saturating_add(1);

        self.pending_asks.push(PendingAskSummary {
            ask_id,
            priority,
            source: PendingAskSource::HookApproval,
            pane_id,
            approval_id: Some(req.approval_id),
            payload_sha256: Some(req.payload_sha256),
            title,
            detail,
            risk_level: req.risk_level,
            created_at_ms,
        });
        sort_pending_asks(&mut self.pending_asks);
        self.pending_asks.truncate(MAX_PENDING_ASKS);
        self.reconcile_selection_and_in_flight();
    }

    /// Validates and locks an interactive CAS approval resolution for `ask_id`.
    ///
    /// Returns `None` if:
    /// - `ask_id` is not present in [`Self::pending_asks`],
    /// - the ask is a read-only item (e.g. P2 `mthop` reply or P3 decision file) or lacks both
    ///   `approval_id` and a non-zero 32-byte `payload_sha256`, or
    /// - a resolution for that `approval_id` is already in flight.
    #[must_use]
    pub fn begin_resolution(
        &mut self,
        ask_id: &str,
        decision: ApprovalDecision,
    ) -> Option<PendingResolutionRequest> {
        let ask = self.pending_asks.iter().find(|ask| ask.ask_id == ask_id)?;
        if !is_ask_resolvable(ask) {
            return None;
        }
        let approval_id = ask.approval_id?;
        let expected_payload_sha256 = ask.payload_sha256?;
        if !self.in_flight_resolutions.insert(approval_id) {
            return None;
        }

        let reason = match decision {
            ApprovalDecision::Approve => None,
            ApprovalDecision::Deny => {
                let trimmed = self.asks_hub.deny_reason_draft.trim();
                let extracted = (!trimmed.is_empty())
                    .then(|| truncate_utf8(trimmed, MAX_DENY_REASON_DRAFT_BYTES).to_owned());
                self.asks_hub.deny_reason_draft.clear();
                extracted
            }
        };

        Some(PendingResolutionRequest {
            approval_id,
            expected_payload_sha256,
            decision,
            reason,
        })
    }

    /// Reconciles local state when an approval resolution completes or a daemon broadcast
    /// reports that an approval was resolved/superseded/expired.
    ///
    /// Always clears `approval_id` from [`Self::in_flight_resolutions`] so the UI never wedges.
    /// When `applied` is `true`, removes matching ask(s) immediately; when `applied` is `false`,
    /// records feedback and lets the authoritative `PendingAsksSnapshot` refresh confirm state.
    pub fn on_approval_resolved(
        &mut self,
        approval_id: ApprovalId,
        applied: bool,
        reason: Option<String>,
    ) {
        self.in_flight_resolutions.remove(&approval_id);
        let bounded_reason = reason
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| truncate_utf8(text, MAX_PROTOCOL_TEXT_BYTES).to_owned());

        let kind = if applied {
            self.pending_asks
                .retain(|ask| ask.approval_id != Some(approval_id));
            ResolutionFeedbackKind::Applied
        } else {
            ResolutionFeedbackKind::NotApplied
        };

        self.asks_hub.last_feedback = Some(ResolutionFeedback {
            approval_id,
            kind,
            detail: bounded_reason,
        });
        self.reconcile_selection_only();
    }

    /// Clears all in-flight CAS resolution locks when the daemon IPC connection drops or
    /// resets so interactive buttons never stay permanently wedged across restarts.
    pub fn on_disconnected(&mut self) {
        self.in_flight_resolutions.clear();
    }

    /// Toggles the read-only expanded redacted-payload inspection state (`v` shortcut) for
    /// `ask_id`. Strictly inspection-only: never modifies [`Self::in_flight_resolutions`] and
    /// never triggers an approval or denial.
    pub fn toggle_inspect_ask(&mut self, ask_id: &str) {
        if self.asks_hub.expanded_ask_id.as_deref() == Some(ask_id) {
            self.asks_hub.expanded_ask_id = None;
            return;
        }
        if self.pending_asks.iter().any(|ask| ask.ask_id == ask_id) {
            self.asks_hub.expanded_ask_id = Some(ask_id.to_owned());
        }
    }

    /// Returns the currently selected [`PendingAskSummary`], if any.
    #[must_use]
    pub fn selected_ask(&self) -> Option<&PendingAskSummary> {
        let selected_id = self.asks_hub.selected_ask_id.as_deref()?;
        self.pending_asks
            .iter()
            .find(|ask| ask.ask_id == selected_id)
    }

    /// Explicitly selects `ask_id` if present in [`Self::pending_asks`], returning `true` when
    /// found. Clears any stale deny-reason draft when switching to a different ask.
    pub fn select_ask(&mut self, ask_id: &str) -> bool {
        if !self.pending_asks.iter().any(|ask| ask.ask_id == ask_id) {
            return false;
        }
        if self.asks_hub.selected_ask_id.as_deref() != Some(ask_id) {
            self.asks_hub.selected_ask_id = Some(ask_id.to_owned());
            self.asks_hub.deny_reason_draft.clear();
        }
        true
    }

    /// Moves Pending Asks Hub selection to the next ask (wrapping cleanly around the list).
    pub fn select_next_ask(&mut self) {
        let len = self.pending_asks.len();
        if len == 0 {
            self.asks_hub.selected_ask_id = None;
            return;
        }
        let next_idx = self
            .asks_hub
            .selected_ask_id
            .as_deref()
            .and_then(|id| self.pending_asks.iter().position(|ask| ask.ask_id == id))
            .map_or(0, |idx| (idx + 1) % len);
        if let Some(ask) = self.pending_asks.get(next_idx)
            && self.asks_hub.selected_ask_id.as_deref() != Some(ask.ask_id.as_str())
        {
            self.asks_hub.selected_ask_id = Some(ask.ask_id.clone());
            self.asks_hub.deny_reason_draft.clear();
        }
    }

    /// Moves Pending Asks Hub selection to the previous ask (wrapping cleanly around the list).
    pub fn select_prev_ask(&mut self) {
        let len = self.pending_asks.len();
        if len == 0 {
            self.asks_hub.selected_ask_id = None;
            return;
        }
        let prev_idx = self
            .asks_hub
            .selected_ask_id
            .as_deref()
            .and_then(|id| self.pending_asks.iter().position(|ask| ask.ask_id == id))
            .map_or(len - 1, |idx| (idx + len - 1) % len);
        if let Some(ask) = self.pending_asks.get(prev_idx)
            && self.asks_hub.selected_ask_id.as_deref() != Some(ask.ask_id.as_str())
        {
            self.asks_hub.selected_ask_id = Some(ask.ask_id.clone());
            self.asks_hub.deny_reason_draft.clear();
        }
    }

    /// Opens the Pending Asks Hub and ensures selection points at a valid ask when non-empty.
    pub fn open_asks_hub(&mut self) {
        self.asks_hub.open = true;
        self.reconcile_selection_only();
    }

    /// Closes the Pending Asks Hub and resets transient inspect/draft state.
    pub fn close_asks_hub(&mut self) {
        self.asks_hub.open = false;
        self.asks_hub.expanded_ask_id = None;
        self.asks_hub.deny_reason_draft.clear();
    }

    /// Toggles the Pending Asks Hub open or closed.
    pub fn toggle_asks_hub(&mut self) {
        if self.asks_hub.open {
            self.close_asks_hub();
        } else {
            self.open_asks_hub();
        }
    }

    /// Toggles the active workspace surface between [`SurfaceMode::Terminal`] and
    /// [`SurfaceMode::AgentView`].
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

    /// Toggles the Settings dock open or closed.
    pub fn toggle_settings(&mut self) {
        self.settings_open = !self.settings_open;
    }

    /// Opens the Settings dock directly on `section`.
    pub fn open_settings(&mut self, section: SettingsSection) {
        self.settings_open = true;
        self.settings_section = section;
    }

    /// Closes the Settings dock.
    pub fn close_settings(&mut self) {
        self.settings_open = false;
    }

    /// Returns `true` when any control-plane surface that benefits from the faster 5s background
    /// refresh cadence is currently open (Agent View, Pending Asks Hub, or Settings -> Hooks).
    #[must_use]
    pub const fn is_control_plane_active(&self) -> bool {
        matches!(self.surface_mode, SurfaceMode::AgentView)
            || self.asks_hub.open
            || (self.settings_open && matches!(self.settings_section, SettingsSection::Hooks))
    }

    /// Returns `true` if a CAS resolution RPC is currently in flight for `approval_id`.
    #[must_use]
    pub fn is_resolution_in_flight(&self, approval_id: ApprovalId) -> bool {
        self.in_flight_resolutions.contains(&approval_id)
    }

    /// Returns the pane targeted by `approval_id`, if currently tracked in [`Self::pending_asks`].
    #[must_use]
    pub fn pane_for_approval(&self, approval_id: ApprovalId) -> Option<PaneId> {
        self.pending_asks
            .iter()
            .find(|ask| ask.approval_id == Some(approval_id))
            .and_then(|ask| ask.pane_id)
    }

    /// Returns the total number of pending user-attention asks across P0..P3.
    #[must_use]
    pub fn total_pending_asks(&self) -> usize {
        self.pending_asks.len()
    }

    /// Returns the count of blocking asks (P0 critical + P1 approval).
    #[must_use]
    pub fn blocking_ask_count(&self) -> usize {
        self.pending_asks
            .iter()
            .filter(|ask| {
                matches!(
                    ask.priority,
                    PendingAskPriority::P0Critical | PendingAskPriority::P1Approval
                )
            })
            .count()
    }

    /// Returns the highest-urgency priority tier currently present in [`Self::pending_asks`].
    #[must_use]
    pub fn highest_priority(&self) -> Option<PendingAskPriority> {
        self.pending_asks.iter().map(|ask| ask.priority).min()
    }

    /// Computes the control-plane attention override for `pane_id`:
    /// - `Some(PaneAttentionState::Stuck)` when `pane_id` has any unresolved P0 ask,
    /// - `Some(PaneAttentionState::NeedsYou)` when `pane_id` has any unresolved P1 or P2 ask,
    /// - `None` otherwise so the pane falls back cleanly to its VT/PTY status.
    #[must_use]
    pub fn pane_attention_override(&self, pane_id: PaneId) -> Option<PaneAttentionState> {
        let mut has_needs_you = false;
        for ask in &self.pending_asks {
            if ask.pane_id != Some(pane_id) {
                continue;
            }
            match ask.priority {
                PendingAskPriority::P0Critical => return Some(PaneAttentionState::Stuck),
                PendingAskPriority::P1Approval | PendingAskPriority::P2Reply => {
                    has_needs_you = true;
                }
                PendingAskPriority::P3Decision => {}
            }
        }
        has_needs_you.then_some(PaneAttentionState::NeedsYou)
    }

    fn bump_generation(&mut self) {
        self.snapshot_generation = self.snapshot_generation.saturating_add(1);
    }

    fn reconcile_selection_and_in_flight(&mut self) {
        self.reconcile_selection_only();
        self.in_flight_resolutions.retain(|approval_id| {
            self.pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(*approval_id))
        });
    }

    fn reconcile_selection_only(&mut self) {
        let selected_still_present = self
            .asks_hub
            .selected_ask_id
            .as_deref()
            .is_some_and(|id| self.pending_asks.iter().any(|ask| ask.ask_id == id));
        if !selected_still_present {
            let next_selection = self.pending_asks.first().map(|ask| ask.ask_id.clone());
            if self.asks_hub.selected_ask_id != next_selection {
                self.asks_hub.selected_ask_id = next_selection;
                self.asks_hub.deny_reason_draft.clear();
            }
        }

        let expanded_still_present = self
            .asks_hub
            .expanded_ask_id
            .as_deref()
            .is_some_and(|id| self.pending_asks.iter().any(|ask| ask.ask_id == id));
        if !expanded_still_present {
            self.asks_hub.expanded_ask_id = None;
        }
    }
}

fn sort_pending_asks(asks: &mut [PendingAskSummary]) {
    asks.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
            .then_with(|| a.ask_id.cmp(&b.ask_id))
    });
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let cut = input.floor_char_boundary(max_bytes);
    input.get(..cut).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use termoth_protocol::{MthopPeerStatus, TimelineActor, TimelineDiffOrigin};

    use super::*;

    fn sample_digest(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    fn make_ask(
        ask_id: &str,
        priority: PendingAskPriority,
        source: PendingAskSource,
        pane_id: Option<PaneId>,
        approval_id: Option<ApprovalId>,
        payload_sha256: Option<[u8; 32]>,
        created_at_ms: u64,
    ) -> PendingAskSummary {
        PendingAskSummary {
            ask_id: ask_id.to_owned(),
            priority,
            source,
            pane_id,
            approval_id,
            payload_sha256,
            title: format!("Title for {ask_id}"),
            detail: format!("Detail for {ask_id}"),
            risk_level: match priority {
                PendingAskPriority::P0Critical => ApprovalRiskLevel::Critical,
                PendingAskPriority::P1Approval => ApprovalRiskLevel::Elevated,
                PendingAskPriority::P2Reply | PendingAskPriority::P3Decision => {
                    ApprovalRiskLevel::Normal
                }
            },
            created_at_ms,
        }
    }

    #[test]
    fn deterministic_priority_sorting_and_selection_preservation_across_refreshes() {
        let mut state = ControlPlaneState::default();

        let p3 = make_ask(
            "decision-1",
            PendingAskPriority::P3Decision,
            PendingAskSource::DecisionFile,
            None,
            None,
            None,
            50,
        );
        let p2 = make_ask(
            "mthop-1",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(PaneId(2)),
            None,
            None,
            100,
        );
        let p1_newer = make_ask(
            "approval-12",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(1)),
            Some(ApprovalId(12)),
            Some(sample_digest(0x12)),
            200,
        );
        let p1_older_b = make_ask(
            "approval-11",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(1)),
            Some(ApprovalId(11)),
            Some(sample_digest(0x11)),
            150,
        );
        let p1_older_a = make_ask(
            "approval-10",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(1)),
            Some(ApprovalId(10)),
            Some(sample_digest(0x10)),
            150,
        );
        let p0 = make_ask(
            "approval-99",
            PendingAskPriority::P0Critical,
            PendingAskSource::HookApproval,
            Some(PaneId(3)),
            Some(ApprovalId(99)),
            Some(sample_digest(0x99)),
            300,
        );

        state.apply_pending_asks(vec![
            p3.clone(),
            p1_newer.clone(),
            p2.clone(),
            p1_older_b.clone(),
            p0.clone(),
            p1_older_a.clone(),
        ]);

        let ordered_ids: Vec<&str> = state
            .pending_asks
            .iter()
            .map(|a| a.ask_id.as_str())
            .collect();
        assert_eq!(
            ordered_ids,
            vec![
                "approval-99",
                "approval-10",
                "approval-11",
                "approval-12",
                "mthop-1",
                "decision-1",
            ]
        );
        assert_eq!(state.total_pending_asks(), 6);
        assert_eq!(state.blocking_ask_count(), 4);
        assert_eq!(
            state.highest_priority(),
            Some(PendingAskPriority::P0Critical)
        );
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-99")
        );

        // Explicit selection survives refreshes when the selected ask remains present.
        assert!(state.select_ask("approval-11"));
        state.apply_pending_asks(vec![p2.clone(), p1_older_b, p0]);
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-11")
        );

        // When the selected ask disappears, selection falls back deterministically to the first ask.
        state.apply_pending_asks(vec![p3, p2]);
        assert_eq!(state.asks_hub.selected_ask_id.as_deref(), Some("mthop-1"));
        assert_eq!(state.highest_priority(), Some(PendingAskPriority::P2Reply));

        // Navigation wraps cleanly across remaining asks.
        state.select_next_ask();
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("decision-1")
        );
        state.select_prev_ask();
        assert_eq!(state.asks_hub.selected_ask_id.as_deref(), Some("mthop-1"));

        // Empty snapshot clears selection cleanly.
        state.apply_pending_asks(Vec::new());
        assert_eq!(state.asks_hub.selected_ask_id, None);
        assert_eq!(state.highest_priority(), None);
    }

    #[test]
    fn cas_resolution_guard_enforces_digest_blocks_duplicates_and_clears_on_outcome_and_disconnect()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ControlPlaneState::default();
        let digest = sample_digest(0xab);

        let valid_p1 = make_ask(
            "approval-41",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(4)),
            Some(ApprovalId(41)),
            Some(digest),
            100,
        );
        let missing_sha = make_ask(
            "approval-42",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(4)),
            Some(ApprovalId(42)),
            None,
            101,
        );
        let zero_sha = make_ask(
            "approval-43",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(4)),
            Some(ApprovalId(43)),
            Some([0u8; 32]),
            102,
        );
        let p2_read_only = make_ask(
            "mthop-5",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(PaneId(4)),
            None,
            None,
            103,
        );
        let p3_read_only = make_ask(
            "decision-9",
            PendingAskPriority::P3Decision,
            PendingAskSource::DecisionFile,
            None,
            None,
            None,
            104,
        );

        state.apply_pending_asks(vec![
            valid_p1,
            missing_sha,
            zero_sha,
            p2_read_only,
            p3_read_only,
        ]);

        // Read-only asks and asks without a valid non-zero 32-byte digest are rejected.
        assert!(
            state
                .begin_resolution("mthop-5", ApprovalDecision::Approve)
                .is_none()
        );
        assert!(
            state
                .begin_resolution("decision-9", ApprovalDecision::Deny)
                .is_none()
        );
        assert!(
            state
                .begin_resolution("approval-42", ApprovalDecision::Approve)
                .is_none()
        );
        assert!(
            state
                .begin_resolution("approval-43", ApprovalDecision::Approve)
                .is_none()
        );
        assert!(state.in_flight_resolutions.is_empty());

        // Valid CAS ask succeeds once and blocks duplicate submission while in flight.
        state.asks_hub.set_deny_reason_draft("Needs manual check");
        let req = state
            .begin_resolution("approval-41", ApprovalDecision::Deny)
            .ok_or("expected valid CAS resolution request")?;
        assert_eq!(req.approval_id, ApprovalId(41));
        assert_eq!(req.expected_payload_sha256, digest);
        assert_eq!(req.decision, ApprovalDecision::Deny);
        assert_eq!(req.reason.as_deref(), Some("Needs manual check"));
        assert!(state.asks_hub.deny_reason_draft.is_empty());
        assert!(state.is_resolution_in_flight(ApprovalId(41)));
        assert!(
            state
                .begin_resolution("approval-41", ApprovalDecision::Deny)
                .is_none()
        );

        // `applied = false` clears in_flight and records feedback without dropping the ask before snapshot.
        state.on_approval_resolved(
            ApprovalId(41),
            false,
            Some("stale payload digest".to_owned()),
        );
        assert!(!state.is_resolution_in_flight(ApprovalId(41)));
        assert!(
            state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(41)))
        );
        let feedback = state
            .asks_hub
            .last_feedback
            .as_ref()
            .ok_or("expected resolution feedback")?;
        assert_eq!(feedback.kind, ResolutionFeedbackKind::NotApplied);

        // Re-submitting after `applied = false` works; `on_disconnected` clears in_flight cleanly.
        assert!(
            state
                .begin_resolution("approval-41", ApprovalDecision::Approve)
                .is_some()
        );
        assert!(state.is_resolution_in_flight(ApprovalId(41)));
        state.on_disconnected();
        assert!(state.in_flight_resolutions.is_empty());

        // `applied = true` clears in_flight AND removes the resolved ask immediately.
        assert!(
            state
                .begin_resolution("approval-41", ApprovalDecision::Approve)
                .is_some()
        );
        state.on_approval_resolved(ApprovalId(41), true, None);
        assert!(!state.is_resolution_in_flight(ApprovalId(41)));
        assert!(
            !state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(41)))
        );
        assert_eq!(
            state.asks_hub.last_feedback.as_ref().map(|fb| fb.kind),
            Some(ResolutionFeedbackKind::Applied)
        );

        Ok(())
    }

    #[test]
    fn inspect_toggle_never_triggers_resolution_or_mutates_in_flight() {
        let mut state = ControlPlaneState::default();
        let ask = make_ask(
            "approval-7",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(1)),
            Some(ApprovalId(7)),
            Some(sample_digest(0x77)),
            100,
        );
        state.apply_pending_asks(vec![ask]);

        state.toggle_inspect_ask("approval-7");
        assert_eq!(
            state.asks_hub.expanded_ask_id.as_deref(),
            Some("approval-7")
        );
        assert!(state.in_flight_resolutions.is_empty());
        assert_eq!(state.total_pending_asks(), 1);

        state.toggle_inspect_ask("approval-7");
        assert_eq!(state.asks_hub.expanded_ask_id, None);
        assert!(state.in_flight_resolutions.is_empty());

        // Expanding and then removing the ask on refresh clears `expanded_ask_id`.
        state.toggle_inspect_ask("approval-7");
        state.apply_pending_asks(Vec::new());
        assert_eq!(state.asks_hub.expanded_ask_id, None);
        assert!(state.in_flight_resolutions.is_empty());
    }

    #[test]
    fn optimistic_approval_request_elevates_pane_attention_and_reconciles_with_snapshot_and_resolution()
     {
        let mut state = ControlPlaneState::default();
        let pane_id = PaneId(9);
        assert_eq!(state.pane_attention_override(pane_id), None);

        let p1_req = ApprovalRequest {
            approval_id: ApprovalId(50),
            pane_id,
            summary: "Run migration command".to_owned(),
            redacted_command: "sqlx migrate run".to_owned(),
            payload_sha256: sample_digest(0x50),
            risk_level: ApprovalRiskLevel::Elevated,
            reason: "Mutates database schema".to_owned(),
        };
        state.on_approval_request(&p1_req);

        assert_eq!(state.total_pending_asks(), 1);
        assert_eq!(
            state.pane_attention_override(pane_id),
            Some(PaneAttentionState::NeedsYou)
        );
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-50")
        );

        // Authoritative snapshot with matching `approval-50` reconciles without duplicating.
        let authoritative = make_ask(
            "approval-50",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(pane_id),
            Some(ApprovalId(50)),
            Some(sample_digest(0x50)),
            1_767_158_400_000,
        );
        state.apply_pending_asks(vec![authoritative]);
        assert_eq!(state.total_pending_asks(), 1);
        assert_eq!(
            state.pane_attention_override(pane_id),
            Some(PaneAttentionState::NeedsYou)
        );

        // A second critical P0 request on the same pane escalates override to Stuck.
        let p0_req = ApprovalRequest {
            approval_id: ApprovalId(51),
            pane_id,
            summary: "Recursive delete".to_owned(),
            redacted_command: "rm -rf /tmp/demo".to_owned(),
            payload_sha256: sample_digest(0x51),
            risk_level: ApprovalRiskLevel::Critical,
            reason: "Destructive command".to_owned(),
        };
        state.on_approval_request(&p0_req);
        assert_eq!(
            state.pane_attention_override(pane_id),
            Some(PaneAttentionState::Stuck)
        );

        // Resolving P0 drops override back to NeedsYou (P1 still pending); resolving P1 clears it.
        state.on_approval_resolved(ApprovalId(51), true, None);
        assert_eq!(
            state.pane_attention_override(pane_id),
            Some(PaneAttentionState::NeedsYou)
        );
        state.on_approval_resolved(ApprovalId(50), true, None);
        assert_eq!(state.pane_attention_override(pane_id), None);
    }

    #[test]
    fn debug_formatting_redacts_all_sensitive_payload_and_reason_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ControlPlaneState::default();
        let canary_ask_id = "canary-ask-id-9f2a";
        let canary_title = "canary-summary-title-4b8c";
        let canary_detail = "canary-command-detail-7e1d";
        let canary_draft = "canary-deny-draft-3c6f";
        let canary_feedback = "canary-feedback-reason-8a2e";
        let canary_peer = "canary-peer-name-5d9b";
        let canary_timeline = "canary-timeline-summary-1f4a";
        let canary_hook = "canary-hook-detail-6c3e";
        let digest = sample_digest(0x5a);

        state.apply_pending_asks(vec![PendingAskSummary {
            ask_id: canary_ask_id.to_owned(),
            priority: PendingAskPriority::P1Approval,
            source: PendingAskSource::HookApproval,
            pane_id: Some(PaneId(3)),
            approval_id: Some(ApprovalId(88)),
            payload_sha256: Some(digest),
            title: canary_title.to_owned(),
            detail: canary_detail.to_owned(),
            risk_level: ApprovalRiskLevel::Elevated,
            created_at_ms: 1000,
        }]);
        state.apply_mthop_peers(vec![MthopPeerSummary {
            name: canary_peer.to_owned(),
            agent: Some("canary-agent-kind".to_owned()),
            status: MthopPeerStatus::Online,
            pending_messages: 1,
            needs_reply_count: 1,
            last_used_at_ms: 1001,
        }]);
        state.apply_timeline(
            None,
            vec![TimelineEventSummary {
                event_id: "canary-event-id".to_owned(),
                pane_id: Some(PaneId(3)),
                actor: TimelineActor::Claude,
                kind: "canary-kind".to_owned(),
                summary: canary_timeline.to_owned(),
                diff_origin: Some(TimelineDiffOrigin::ToolExact),
                timestamp_ms: 1002,
            }],
        );
        state.apply_hook_events(vec![HookEventSummary {
            hook_event_id: 1,
            pane_id: Some(PaneId(3)),
            hook_name: "canary-hook-name".to_owned(),
            agent_kind: "claude".to_owned(),
            detail: canary_hook.to_owned(),
            outcome: Some("canary-outcome".to_owned()),
            exit_code: Some(0),
            duration_ms: Some(4),
            created_at_ms: 1003,
        }]);

        state.open_asks_hub();
        state.toggle_inspect_ask(canary_ask_id);
        state.asks_hub.set_deny_reason_draft(canary_draft);
        state.asks_hub.last_feedback = Some(ResolutionFeedback {
            approval_id: ApprovalId(88),
            kind: ResolutionFeedbackKind::NotApplied,
            detail: Some(canary_feedback.to_owned()),
        });

        let state_debug = format!("{state:?}");
        let hub_debug = format!("{:?}", state.asks_hub);
        let req = state
            .begin_resolution(canary_ask_id, ApprovalDecision::Deny)
            .ok_or("expected valid CAS resolution request")?;
        let req_debug = format!("{req:?}");

        for canary in [
            canary_ask_id,
            canary_title,
            canary_detail,
            canary_draft,
            canary_feedback,
            canary_peer,
            canary_timeline,
            canary_hook,
            "90, 90",
        ] {
            assert!(
                !state_debug.contains(canary),
                "ControlPlaneState Debug leaked {canary}: {state_debug}"
            );
            assert!(
                !hub_debug.contains(canary),
                "PendingAsksHubState Debug leaked {canary}: {hub_debug}"
            );
            assert!(
                !req_debug.contains(canary),
                "PendingResolutionRequest Debug leaked {canary}: {req_debug}"
            );
        }

        assert!(hub_debug.contains("deny_reason_draft_len:"));
        assert!(req_debug.contains("expected_payload_sha256_len: 32"));

        Ok(())
    }
}
