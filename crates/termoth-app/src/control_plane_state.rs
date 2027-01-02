use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::sync::OnceLock;

use termoth_protocol::{
    ApprovalDecider, ApprovalDecision, ApprovalDecisionRecord, ApprovalId, ApprovalRequest,
    ApprovalRiskLevel, HookDetailKind, HookEventSummary, HookHistoryEntry, MAX_HOOK_EVENTS,
    MAX_MTHOP_PEERS, MAX_PENDING_ASKS, MAX_PROTOCOL_TAG_BYTES, MAX_PROTOCOL_TEXT_BYTES,
    MAX_TIMELINE_EVENTS, MthopBusState, MthopPeerLocation, MthopPeerSummary, MthopResumable,
    MthopSessionAccount, PaneId, PaneStatus, PendingAskPriority, PendingAskSource,
    PendingAskSummary, TimelineEventSummary,
};
use termoth_redact::Redactor;
use termoth_theme::CursorState;

use crate::chrome::card_preview::hides_text;
use crate::exact_view::ExactTarget;

/// Transparent alias for [`PendingAskPriority`] used across control-plane state helpers.
pub type AskPriority = PendingAskPriority;

/// Maximum UTF-8 byte length stored for an interactive deny-reason draft in the Pending Asks Hub.
///
/// Matches [`MAX_PROTOCOL_TEXT_BYTES`] (8 KiB); drafts exceeding this limit are redacted before
/// truncation so a secret spanning byte 8192 is never sliced into an unredacted prefix.
pub const MAX_DENY_REASON_DRAFT_BYTES: usize = MAX_PROTOCOL_TEXT_BYTES;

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

pub use crate::chrome::settings::SettingsSection;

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
    /// Terminal outcome: approval was already resolved, superseded, or expired on the daemon.
    NotApplied,
    /// Non-terminal RPC or validation failure (e.g. digest mismatch, transport error, or timeout).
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
    /// The selected ask the person decided here, and the approvals after it then (wrapped): the
    /// first of them still there takes the selection.
    follow: Option<(String, Vec<ApprovalId>)>,
    /// The selection moved to the next ask and that card has not been drawn yet.
    pub followed: bool,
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
    /// Replaces the deny-reason draft, storing inputs up to [`MAX_DENY_REASON_DRAFT_BYTES`]
    /// directly without regex overhead and redacting before truncating oversized (>8 KiB) pastes
    /// so a secret spanning byte 8192 is never sliced into an unredacted prefix.
    pub fn set_deny_reason_draft(&mut self, draft: &str) {
        if draft.len() <= MAX_DENY_REASON_DRAFT_BYTES {
            self.deny_reason_draft.clear();
            self.deny_reason_draft.push_str(draft);
            return;
        }
        self.deny_reason_draft = match oversized_draft_redactor() {
            Some(redactor) => {
                redactor.redact_and_sanitize(draft, true, MAX_DENY_REASON_DRAFT_BYTES)
            }
            None => String::new(),
        };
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedTombstone {
    seq: u64,
    applied: bool,
}

/// What the daemon left out of the hook history the app holds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HistoryCut {
    #[default]
    None,
    /// Older events are left out; the kept approvals are all there.
    Events,
    /// Older approvals are left out too.
    Approvals,
}

/// A reply about the hook history, newest event first.
#[derive(Clone, PartialEq, Eq)]
pub enum HookHistoryUpdate {
    /// Replaces what the app holds.
    Full {
        /// `None` from a daemon too old to say which run recorded an event.
        instance_id: Option<u64>,
        events: Vec<HookHistoryEntry>,
        cut: HistoryCut,
        /// Rows that were asked for.
        limit: u32,
    },
    /// Events recorded since the previous reply.
    New { events: Vec<HookHistoryEntry> },
}

impl HookHistoryUpdate {
    /// The reply of a daemon that lists events without their tool, risk or detail kind.
    #[must_use]
    pub fn legacy(events: Vec<HookEventSummary>, limit: u32) -> Self {
        let full = usize::try_from(limit).is_ok_and(|limit| events.len() >= limit);
        Self::Full {
            instance_id: None,
            cut: if full {
                HistoryCut::Events
            } else {
                HistoryCut::None
            },
            events: events
                .into_iter()
                .map(|event| HookHistoryEntry {
                    event,
                    instance_id: None,
                    tool: None,
                    risk_level: None,
                    detail_kind: HookDetailKind::Unknown,
                })
                .collect(),
            limit,
        }
    }

    pub fn events_mut(&mut self) -> &mut Vec<HookHistoryEntry> {
        match self {
            Self::Full { events, .. } | Self::New { events } => events,
        }
    }
}

impl fmt::Debug for HookHistoryUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full { events, cut, .. } => f
                .debug_struct("Full")
                .field("count", &events.len())
                .field("cut", cut)
                .finish_non_exhaustive(),
            Self::New { events } => f.debug_struct("New").field("count", &events.len()).finish(),
        }
    }
}

const fn history_order(entry: &HookHistoryEntry) -> (u64, u64) {
    (entry.event.created_at_ms, entry.event.hook_event_id)
}

/// Pane numbers restart with the daemon, so a stored one names a live pane only in an event
/// known to be from the current run.
pub(crate) fn same_run(recorded_by: Option<u64>, instance: Option<u64>) -> bool {
    recorded_by.is_some() && recorded_by == instance
}

fn bound_hook_entry(entry: &mut HookHistoryEntry) {
    let event = &mut entry.event;
    truncate_string_in_place(&mut event.hook_name, MAX_PROTOCOL_TAG_BYTES);
    truncate_string_in_place(&mut event.agent_kind, MAX_PROTOCOL_TAG_BYTES);
    truncate_string_in_place(&mut event.detail, MAX_PROTOCOL_TEXT_BYTES);
    if let Some(outcome) = event.outcome.as_mut() {
        truncate_string_in_place(outcome, MAX_PROTOCOL_TAG_BYTES);
    }
    if let Some(tool) = entry.tool.as_mut() {
        truncate_string_in_place(&mut tool.0, MAX_PROTOCOL_TAG_BYTES);
    }
}

/// The daemon's key for a peer and where it says the session runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerPlace {
    pub key: u64,
    pub location: MthopPeerLocation,
    /// For a closed one, from a daemon that can resume sessions.
    pub resume: Option<MthopResumable>,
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
    /// Settings has a tab.
    pub settings_open: bool,
    /// The Settings screen is what is on screen; never true while it has no tab.
    pub settings_shown: bool,
    pub settings_section: SettingsSection,
    pub inspector_open: bool,
    pub timeline_filter_pane: Option<PaneId>,
    pub pending_asks: Vec<PendingAskSummary>,
    pub mthop_peers: Vec<MthopPeerSummary>,
    /// Key and location of each of [`Self::mthop_peers`], by index; empty from an older daemon.
    pub mthop_places: Vec<PeerPlace>,
    /// Of the closed peers, from a daemon that can say.
    pub mthop_accounts: Vec<MthopSessionAccount>,
    /// Whether the daemon of the last snapshot can forget closed sessions.
    pub mthop_can_forget: bool,
    /// Why [`Self::mthop_peers`] is empty, when the daemon says.
    pub mthop_bus: Option<MthopBusState>,
    pub timeline: Vec<TimelineEventSummary>,
    /// Newest first.
    pub hook_events: Vec<HookHistoryEntry>,
    /// Who decided the approvals among them, by event id.
    pub hook_deciders: HashMap<u64, ApprovalDecider>,
    /// The daemon run that listed the history; `None` for a daemon too old to say.
    pub hook_instance: Option<u64>,
    pub hook_cut: HistoryCut,
    /// The Hook Inspector holds the whole history, not only the latest events.
    hook_history_full: bool,
    /// The whole history was asked for and has not arrived.
    pub hook_full_pending: bool,
    /// A hook history snapshot arrived on this connection.
    pub hook_events_loaded: bool,
    /// The latest attempt to list the hook history failed.
    pub hook_events_failed: bool,
    pub in_flight_resolutions: BTreeSet<ApprovalId>,
    pub snapshot_generation: u64,
    active_connection_generation: Option<u64>,
    latest_event_seq: u64,
    last_snapshot_seq: Option<u64>,
    optimistic_approvals: BTreeMap<ApprovalId, (u64, PendingAskSummary)>,
    /// Id and time of questions the daemon reported closed, which a list read earlier may still
    /// carry.
    /// In the order they were closed.
    dismissed_questions: VecDeque<(String, u64)>,
    resolved_tombstones: BTreeMap<ApprovalId, ResolvedTombstone>,
    /// Approvals this connection has shown as pending.
    listed_approvals: BTreeSet<ApprovalId>,
}

impl fmt::Debug for ControlPlaneState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlPlaneState")
            .field("surface_mode", &self.surface_mode)
            .field("asks_hub", &self.asks_hub)
            .field("settings_open", &self.settings_open)
            .field("settings_shown", &self.settings_shown)
            .field("inspector_open", &self.inspector_open)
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
            .field(
                "optimistic_approvals_count",
                &self.optimistic_approvals.len(),
            )
            .field("resolved_tombstones_count", &self.resolved_tombstones.len())
            .field(
                "active_connection_generation",
                &self.active_connection_generation,
            )
            .field("latest_event_seq", &self.latest_event_seq)
            .field("last_snapshot_seq", &self.last_snapshot_seq)
            .field("snapshot_generation", &self.snapshot_generation)
            .finish()
    }
}

/// `(asker, asked)` of a question between agents, read from the daemon's `asker -> asked` title.
/// A name may hold the arrow itself: the split whose `asked` is one of `peers` wins.
#[must_use]
pub fn agent_question_parties<'a>(
    ask: &'a PendingAskSummary,
    peers: &[MthopPeerSummary],
) -> Option<(&'a str, &'a str)> {
    const ARROW: &str = " -> ";
    if ask.source != PendingAskSource::MthopMessage {
        return None;
    }
    ask.title
        .match_indices(ARROW)
        .filter_map(|(at, _)| Some((ask.title.get(..at)?, ask.title.get(at + ARROW.len()..)?)))
        .find(|(_, asked)| peers.iter().any(|peer| peer.name == *asked))
        .or_else(|| ask.title.split_once(ARROW))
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
    /// Resets all connection-scoped state for a newly established daemon connection stamped with
    /// `generation`.
    pub fn on_connected(&mut self, generation: u64) {
        self.on_disconnected();
        self.active_connection_generation = Some(generation);
    }

    /// Returns the active daemon connection generation, if connected.
    #[must_use]
    pub const fn active_connection_generation(&self) -> Option<u64> {
        self.active_connection_generation
    }

    /// Returns `true` when `generation` matches the active daemon connection.
    ///
    /// Events arriving while disconnected (`None`) or from a superseded connection generation
    /// return `false` and must be dropped.
    #[must_use]
    pub const fn accepts_generation(&self, generation: u64) -> bool {
        match self.active_connection_generation {
            Some(active) => active == generation,
            None => false,
        }
    }

    /// Whether this connection has listed the pending asks yet.
    #[must_use]
    pub const fn has_snapshot(&self) -> bool {
        self.last_snapshot_seq.is_some()
    }

    /// Replaces the pending-asks list from an authoritative daemon snapshot captured at
    /// `snapshot_seq`, ignoring strictly older out-of-order snapshots, preserving daemon
    /// intra-tier ordering, blocking stale-snapshot resurrection of newer resolutions,
    /// merging newer optimistic asks without dropping active in-flight CAS locks, clamping
    /// incoming string bounds, and reconciling selection/inspect state.
    pub fn apply_pending_asks(&mut self, asks: Vec<PendingAskSummary>, snapshot_seq: u64) {
        if self
            .last_snapshot_seq
            .is_some_and(|prev| snapshot_seq < prev)
        {
            return;
        }
        self.latest_event_seq = self.latest_event_seq.max(snapshot_seq);
        self.last_snapshot_seq = Some(snapshot_seq);

        let snapshot_approval_ids: BTreeSet<ApprovalId> =
            asks.iter().filter_map(|ask| ask.approval_id).collect();

        let mut merged: Vec<PendingAskSummary> = asks
            .into_iter()
            .filter(|ask| !self.is_dismissed_question(ask))
            .filter(|ask| {
                !ask.approval_id.is_some_and(|id| {
                    self.resolved_tombstones
                        .get(&id)
                        .is_some_and(|tomb| tomb.seq >= snapshot_seq)
                })
            })
            .collect();

        self.resolved_tombstones.retain(|id, tomb| {
            tomb.seq > snapshot_seq
                || (tomb.seq == snapshot_seq && snapshot_approval_ids.contains(id))
        });

        self.optimistic_approvals.retain(|id, (opt_seq, _)| {
            *opt_seq > snapshot_seq && !self.resolved_tombstones.contains_key(id)
        });

        let mut unseen_optimistic: Vec<(u64, ApprovalId, &PendingAskSummary)> = self
            .optimistic_approvals
            .iter()
            .map(|(&id, (opt_seq, ask))| (*opt_seq, id, ask))
            .collect();
        unseen_optimistic.sort_by_key(|&(opt_seq, id, _)| (opt_seq, id));
        for (_, approval_id, opt_ask) in unseen_optimistic {
            let already_present = merged
                .iter()
                .any(|ask| ask.approval_id == Some(approval_id));
            if !already_present {
                merged.push(opt_ask.clone());
            }
        }

        sort_pending_asks(&mut merged);
        merged.truncate(MAX_PENDING_ASKS);
        for ask in &mut merged {
            bound_pending_ask_summary(ask);
        }
        for approval_id in merged.iter().filter_map(|ask| ask.approval_id) {
            self.record_listed_approval(approval_id);
        }
        self.pending_asks = merged;
        self.bump_generation();
        self.reconcile_selection_only();
    }

    fn is_dismissed_question(&self, ask: &PendingAskSummary) -> bool {
        ask.source == PendingAskSource::MthopMessage
            && !self.dismissed_questions.is_empty()
            && self
                .dismissed_questions
                .contains(&(ask.ask_id.clone(), ask.created_at_ms))
    }

    /// Takes the questions the daemon reported closed, by id and time, off the list.
    pub fn drop_dismissed_questions(&mut self, closed: &[(String, u64)]) {
        for question in closed {
            if !self.dismissed_questions.contains(question) {
                self.dismissed_questions.push_back(question.clone());
            }
        }
        while self.dismissed_questions.len() > MAX_PENDING_ASKS {
            self.dismissed_questions.pop_front();
        }
        let next = self.question_nearest_a_leaving_selection();
        let mut asks = std::mem::take(&mut self.pending_asks);
        asks.retain(|ask| !self.is_dismissed_question(ask));
        self.pending_asks = asks;
        self.bump_generation();
        self.reconcile_selection_only();
        if let Some(next) = next {
            self.asks_hub.selected_ask_id = next;
            self.collapse_inspect_off_selection();
        }
    }

    /// `Some` when the selected ask is one that is leaving: the question nearest to it, or
    /// nothing. Never an approval, which the approve key would then act on.
    fn question_nearest_a_leaving_selection(&self) -> Option<Option<String>> {
        let selected = self.asks_hub.selected_ask_id.as_deref()?;
        let from = self
            .pending_asks
            .iter()
            .position(|ask| ask.ask_id == selected)?;
        if !self.is_dismissed_question(self.pending_asks.get(from)?) {
            return None;
        }
        let nearest = self
            .pending_asks
            .iter()
            .enumerate()
            .filter(|(_, ask)| {
                ask.source == PendingAskSource::MthopMessage && !self.is_dismissed_question(ask)
            })
            // The one after, when two are as near.
            .min_by_key(|&(at, _)| (at.abs_diff(from), at < from));
        Some(nearest.map(|(_, ask)| ask.ask_id.clone()))
    }

    /// Replaces the discovered `mthop` peer list from an authoritative daemon snapshot,
    /// capped to [`MAX_MTHOP_PEERS`] with bounded string lengths.
    pub fn apply_mthop_peers(&mut self, mut peers: Vec<MthopPeerSummary>) {
        peers.truncate(MAX_MTHOP_PEERS);
        for peer in &mut peers {
            truncate_string_in_place(&mut peer.name, MAX_PROTOCOL_TAG_BYTES);
            if let Some(agent) = peer.agent.as_mut() {
                truncate_string_in_place(agent, MAX_PROTOCOL_TAG_BYTES);
            }
        }
        self.mthop_peers = peers;
        self.bump_generation();
    }

    /// Applies a timeline snapshot if and only if `pane_filter` matches the currently active
    /// [`Self::timeline_filter_pane`], retaining the newest [`MAX_TIMELINE_EVENTS`] entries
    /// with bounded string lengths.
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
        for event in &mut events {
            truncate_string_in_place(&mut event.event_id, MAX_PROTOCOL_TAG_BYTES);
            truncate_string_in_place(&mut event.kind, MAX_PROTOCOL_TAG_BYTES);
            truncate_string_in_place(&mut event.summary, MAX_PROTOCOL_TEXT_BYTES);
        }
        self.timeline = events;
        self.bump_generation();
    }

    /// Asks for the whole history to be held; the rows already here stay until it arrives.
    pub fn open_hook_history(&mut self) {
        self.hook_history_full = true;
        self.hook_full_pending = true;
    }

    /// Goes back to holding the latest events only.
    pub fn release_hook_history(&mut self) {
        self.hook_history_full = false;
        self.hook_full_pending = false;
        self.trim_hook_events();
    }

    /// Takes who decided, for the events of the reply about to be applied. A reply with only
    /// what is new names only its own, so these add to what is held.
    pub fn apply_decisions(&mut self, decisions: Vec<ApprovalDecisionRecord>) {
        self.hook_deciders.extend(
            decisions
                .into_iter()
                .map(|record| (record.hook_event_id, record.decider)),
        );
    }

    /// Applies a hook history reply. Returns whether the rows changed.
    pub fn apply_hook_history(&mut self, mut update: HookHistoryUpdate) -> bool {
        update.events_mut().iter_mut().for_each(bound_hook_entry);
        self.hook_events_loaded = true;
        self.hook_events_failed = false;
        match update {
            HookHistoryUpdate::Full {
                instance_id,
                events,
                cut,
                limit,
            } => {
                self.hook_instance = instance_id;
                self.hook_events = events;
                self.hook_cut = cut;
                self.hook_full_pending &=
                    usize::try_from(limit).is_ok_and(|limit| limit < MAX_HOOK_EVENTS);
            }
            HookHistoryUpdate::New { events } => {
                if events.is_empty() {
                    return false;
                }
                for entry in events {
                    let key = history_order(&entry);
                    let at = self
                        .hook_events
                        .partition_point(|held| history_order(held) > key);
                    if self.hook_events.get(at).map(history_order) != Some(key) {
                        self.hook_events.insert(at, entry);
                    }
                }
            }
        }
        self.trim_hook_events();
        if !self.hook_deciders.is_empty() {
            let held: BTreeSet<u64> = self
                .hook_events
                .iter()
                .map(|entry| entry.event.hook_event_id)
                .collect();
            self.hook_deciders.retain(|id, _| held.contains(id));
        }
        self.bump_generation();
        true
    }

    /// Keeps the newest events. The whole history keeps as many approvals and as many other
    /// events as the daemon does, so that a flood of notices cannot push approvals out.
    fn trim_hook_events(&mut self) {
        if !self.hook_history_full {
            let limit = usize::try_from(DEFAULT_HOOK_EVENTS_LIMIT).unwrap_or(usize::MAX);
            self.hook_events.truncate(limit);
            return;
        }
        let (mut approvals, mut notices) = (0_usize, 0_usize);
        let mut cut = self.hook_cut;
        self.hook_events.retain(|entry| {
            let (count, dropped) = if entry.event.outcome.is_some() {
                (&mut approvals, HistoryCut::Approvals)
            } else {
                (&mut notices, HistoryCut::Events)
            };
            *count += 1;
            let keep = *count <= MAX_HOOK_EVENTS;
            if !keep {
                cut = cut.max(dropped);
            }
            keep
        });
        self.hook_cut = cut;
    }

    /// Updates [`Self::timeline_filter_pane`], clearing stale timeline rows when the filter
    /// changes and returning `true` so callers can trigger a fresh `list_timeline` RPC.
    pub fn set_timeline_filter_pane(&mut self, pane_id: Option<PaneId>) -> bool {
        if self.timeline_filter_pane == pane_id {
            return false;
        }
        self.timeline_filter_pane = pane_id;
        self.timeline.clear();
        self.bump_generation();
        true
    }

    /// Optimistically inserts a live pushed [`ApprovalRequest`] stamped at `event_seq` into
    /// [`Self::pending_asks`] immediately (zero round-trip wait) using the daemon's canonical
    /// `approval-{id}` identifier and priority mapping so subsequent snapshots reconcile cleanly.
    ///
    /// Returns `false` (without inserting or elevating attention) when `event_seq` has already
    /// been superseded by an authoritative snapshot (`event_seq <= last_snapshot_seq`), when
    /// `req.payload_sha256` is all zeroes, or when `req.approval_id` was already resolved on
    /// this connection.
    pub fn on_approval_request(&mut self, req: &ApprovalRequest, event_seq: u64) -> bool {
        self.latest_event_seq = self.latest_event_seq.max(event_seq);

        if self.last_snapshot_seq.is_some_and(|s| event_seq <= s) {
            return false;
        }
        if req.payload_sha256 == [0u8; 32] {
            return false;
        }
        if self.resolved_tombstones.contains_key(&req.approval_id) {
            return false;
        }

        if let Some(existing) = self
            .pending_asks
            .iter()
            .find(|ask| ask.approval_id == Some(req.approval_id))
            .cloned()
        {
            self.record_optimistic_approval(req.approval_id, event_seq, existing);
            self.reconcile_selection_only();
            self.bump_generation();
            return true;
        }

        let ask_id = format!("approval-{}", req.approval_id.0);

        let priority = if req.risk_level == ApprovalRiskLevel::Critical {
            PendingAskPriority::P0Critical
        } else {
            PendingAskPriority::P1Approval
        };
        let pane_id = (req.pane_id.0 != 0).then_some(req.pane_id);
        let title = if req.summary.is_empty() {
            format!("Approval #{}", req.approval_id.0)
        } else {
            truncate_utf8(&req.summary, MAX_PROTOCOL_TEXT_BYTES).to_owned()
        };
        let raw_detail = match (req.redacted_command.is_empty(), req.reason.is_empty()) {
            (false, false) => format!("{} — {}", req.redacted_command, req.reason),
            (false, true) => req.redacted_command.clone(),
            (true, false) => req.reason.clone(),
            (true, true) => String::new(),
        };
        let detail = truncate_utf8(&raw_detail, MAX_PROTOCOL_TEXT_BYTES).to_owned();
        let created_at_ms = self
            .pending_asks
            .iter()
            .map(|ask| ask.created_at_ms)
            .max()
            .unwrap_or(0)
            .saturating_add(1);

        let ask = PendingAskSummary {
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
        };

        self.record_optimistic_approval(req.approval_id, event_seq, ask.clone());
        self.pending_asks.push(ask);
        sort_pending_asks(&mut self.pending_asks);
        self.pending_asks.truncate(MAX_PENDING_ASKS);
        self.reconcile_selection_only();
        self.bump_generation();
        self.record_listed_approval(req.approval_id);
        true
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
        let selected = self.asks_hub.selected_ask_id.as_deref() == Some(ask_id);
        self.asks_hub.follow = self
            .pending_asks
            .iter()
            .position(|ask| selected && ask.ask_id == ask_id)
            .map(|at| {
                let after = self.pending_asks.iter().skip(at + 1);
                let wrapped = self.pending_asks.iter().take(at);
                let next = after.chain(wrapped).filter_map(|ask| ask.approval_id);
                (ask_id.to_owned(), next.collect())
            });

        let reason = match decision {
            ApprovalDecision::Approve => {
                self.asks_hub.deny_reason_draft.clear();
                None
            }
            ApprovalDecision::Deny => {
                let trimmed = self.asks_hub.deny_reason_draft.trim();
                let extracted = (!trimmed.is_empty())
                    .then(|| truncate_utf8(trimmed, MAX_DENY_REASON_DRAFT_BYTES).to_owned());
                self.asks_hub.deny_reason_draft.clear();
                extracted
            }
        };

        self.bump_generation();
        Some(PendingResolutionRequest {
            approval_id,
            expected_payload_sha256,
            decision,
            reason,
        })
    }

    /// Reconciles local state when a daemon broadcast reports that an approval was
    /// resolved, superseded, or expired.
    ///
    /// Always clears `approval_id` from [`Self::in_flight_resolutions`] so the UI never wedges.
    /// Both `applied: true` and terminal `applied: false` outcomes remove matching ask(s)
    /// immediately and record a sequence tombstone so older in-flight snapshots cannot resurrect
    /// the card.
    pub fn on_approval_resolved(
        &mut self,
        approval_id: ApprovalId,
        applied: bool,
        reason: Option<String>,
        event_seq: Option<u64>,
    ) {
        let kind = if applied {
            ResolutionFeedbackKind::Applied
        } else {
            ResolutionFeedbackKind::NotApplied
        };
        // A request that was never shown or answered here has nothing to report.
        let ours = self.listed_approvals.contains(&approval_id)
            || self.in_flight_resolutions.contains(&approval_id)
            || self
                .asks_hub
                .last_feedback
                .as_ref()
                .is_some_and(|fb| fb.approval_id == approval_id);
        let previous = self.asks_hub.last_feedback.clone();
        self.apply_resolution_outcome(approval_id, kind, reason, event_seq);
        if !ours {
            self.asks_hub.last_feedback = previous;
        }
    }

    /// Remembers that `approval_id` was shown, dropping the oldest beyond the ask limit.
    fn record_listed_approval(&mut self, approval_id: ApprovalId) {
        self.listed_approvals.insert(approval_id);
        while self.listed_approvals.len() > MAX_PENDING_ASKS {
            self.listed_approvals.pop_first();
        }
    }

    /// Reconciles local state when a client-initiated CAS `resolve_approval` RPC finishes,
    /// distinguishing terminal `Applied`/`NotApplied` outcomes from non-terminal `Failed`
    /// outcomes while never overwriting an already-`Applied` banner for `approval_id`.
    pub fn on_approval_resolution_outcome(
        &mut self,
        approval_id: ApprovalId,
        kind: ResolutionFeedbackKind,
        reason: Option<String>,
        event_seq: Option<u64>,
    ) {
        self.apply_resolution_outcome(approval_id, kind, reason, event_seq);
    }

    fn apply_resolution_outcome(
        &mut self,
        approval_id: ApprovalId,
        kind: ResolutionFeedbackKind,
        reason: Option<String>,
        event_seq: Option<u64>,
    ) {
        if let Some(seq) = event_seq {
            self.latest_event_seq = self.latest_event_seq.max(seq);
        }
        self.in_flight_resolutions.remove(&approval_id);

        let bounded_reason = reason
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| truncate_utf8(text, MAX_PROTOCOL_TEXT_BYTES).to_owned());

        let already_applied = self
            .resolved_tombstones
            .get(&approval_id)
            .is_some_and(|tomb| tomb.applied)
            || self.asks_hub.last_feedback.as_ref().is_some_and(|fb| {
                fb.approval_id == approval_id && fb.kind == ResolutionFeedbackKind::Applied
            });

        match kind {
            ResolutionFeedbackKind::Applied => {
                self.optimistic_approvals.remove(&approval_id);
                self.pending_asks
                    .retain(|ask| ask.approval_id != Some(approval_id));
                let tomb_seq = event_seq.unwrap_or(self.latest_event_seq);
                self.record_resolved_tombstone(approval_id, tomb_seq, true);

                let preserved_detail = self
                    .asks_hub
                    .last_feedback
                    .as_ref()
                    .filter(|fb| {
                        fb.approval_id == approval_id && fb.kind == ResolutionFeedbackKind::Applied
                    })
                    .and_then(|fb| fb.detail.clone());
                self.asks_hub.last_feedback = Some(ResolutionFeedback {
                    approval_id,
                    kind: ResolutionFeedbackKind::Applied,
                    detail: bounded_reason.or(preserved_detail),
                });
            }
            ResolutionFeedbackKind::NotApplied => {
                self.optimistic_approvals.remove(&approval_id);
                self.pending_asks
                    .retain(|ask| ask.approval_id != Some(approval_id));
                let tomb_seq = event_seq.unwrap_or(self.latest_event_seq);
                self.record_resolved_tombstone(approval_id, tomb_seq, false);

                if !already_applied {
                    let preserved_detail = self
                        .asks_hub
                        .last_feedback
                        .as_ref()
                        .filter(|fb| {
                            fb.approval_id == approval_id
                                && fb.kind == ResolutionFeedbackKind::NotApplied
                        })
                        .and_then(|fb| fb.detail.clone());
                    self.asks_hub.last_feedback = Some(ResolutionFeedback {
                        approval_id,
                        kind: ResolutionFeedbackKind::NotApplied,
                        detail: bounded_reason.or(preserved_detail),
                    });
                }
            }
            ResolutionFeedbackKind::Failed => {
                // The card is still there to be decided.
                self.asks_hub.follow = None;
                if !already_applied {
                    self.asks_hub.last_feedback = Some(ResolutionFeedback {
                        approval_id,
                        kind: ResolutionFeedbackKind::Failed,
                        detail: bounded_reason,
                    });
                }
            }
        }

        self.reconcile_selection_only();
        self.bump_generation();
    }

    /// Prunes pane-scoped `HookApproval` asks, optimistic entries, in-flight resolution locks,
    /// and any active timeline filter targeting `pane_id` when a pane closes or restarts,
    /// tombstoning pruned approval IDs so an in-flight pre-close snapshot cannot flash them back.
    ///
    /// Returns `true` when [`Self::timeline_filter_pane`] was cleared to `None` so callers can
    /// trigger an unfiltered `list_timeline` refresh.
    pub fn on_pane_closed(&mut self, pane_id: PaneId) -> bool {
        let mut removed_approvals: BTreeSet<ApprovalId> = BTreeSet::new();
        self.pending_asks.retain(|ask| {
            let matches_pane =
                ask.source == PendingAskSource::HookApproval && ask.pane_id == Some(pane_id);
            if matches_pane && let Some(id) = ask.approval_id {
                removed_approvals.insert(id);
            }
            !matches_pane
        });
        self.optimistic_approvals.retain(|&id, (_, ask)| {
            let matches_pane =
                ask.source == PendingAskSource::HookApproval && ask.pane_id == Some(pane_id);
            if matches_pane {
                removed_approvals.insert(id);
            }
            !matches_pane
        });
        let tomb_seq = self.latest_event_seq;
        for approval_id in removed_approvals {
            self.in_flight_resolutions.remove(&approval_id);
            self.record_resolved_tombstone(approval_id, tomb_seq, false);
        }

        let timeline_filter_cleared = if self.timeline_filter_pane == Some(pane_id) {
            self.timeline_filter_pane = None;
            self.timeline.clear();
            true
        } else {
            false
        };

        self.reconcile_selection_only();
        self.bump_generation();
        timeline_filter_cleared
    }

    /// Clears all remote control-plane snapshots, optimistic/tombstone tracking, selection,
    /// feedback banners, timeline pane filter, connection generation, and in-flight CAS
    /// resolution locks when the daemon IPC connection drops or resets.
    pub fn on_disconnected(&mut self) {
        self.timeline_filter_pane = None;
        self.pending_asks.clear();
        self.optimistic_approvals.clear();
        self.dismissed_questions.clear();
        self.resolved_tombstones.clear();
        self.mthop_peers.clear();
        self.mthop_places.clear();
        self.mthop_accounts.clear();
        self.mthop_can_forget = false;
        self.mthop_bus = None;
        self.timeline.clear();
        self.hook_events.clear();
        self.hook_deciders.clear();
        self.hook_instance = None;
        self.hook_cut = HistoryCut::None;
        self.hook_full_pending = self.hook_history_full;
        self.listed_approvals.clear();
        self.hook_events_loaded = false;
        self.hook_events_failed = false;
        self.in_flight_resolutions.clear();
        self.active_connection_generation = None;
        self.latest_event_seq = 0;
        self.last_snapshot_seq = None;
        self.asks_hub.selected_ask_id = None;
        self.asks_hub.follow = None;
        self.asks_hub.followed = false;
        self.asks_hub.expanded_ask_id = None;
        self.asks_hub.deny_reason_draft.clear();
        self.asks_hub.last_feedback = None;
        self.bump_generation();
    }

    /// Toggles the read-only expanded redacted-payload inspection state (`v` shortcut) for
    /// `ask_id`. Strictly inspection-only: never modifies [`Self::in_flight_resolutions`] and
    /// never triggers an approval or denial.
    pub fn toggle_inspect_ask(&mut self, ask_id: &str) {
        if self.asks_hub.expanded_ask_id.as_deref() == Some(ask_id) {
            self.asks_hub.expanded_ask_id = None;
            return;
        }
        // The approve key acts on the selection, so the inspected ask becomes the selected one.
        if self.select_ask(ask_id) {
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
    pub fn exact_target(&self, agent_view_expanded: Option<&str>) -> Option<ExactTarget> {
        let expanded = if self.asks_hub.open {
            // The selected card previews the exact command when its text hides part of it.
            self.asks_hub.expanded_ask_id.as_deref().or_else(|| {
                self.selected_ask()
                    .filter(|ask| hides_text(&ask.detail))
                    .map(|ask| ask.ask_id.as_str())
            })
        } else if self.surface_mode == SurfaceMode::AgentView {
            agent_view_expanded
        } else {
            None
        }?;
        let ask = self
            .pending_asks
            .iter()
            .find(|ask| ask.ask_id == expanded && is_ask_resolvable(ask))?;
        Some(ExactTarget {
            approval_id: ask.approval_id?,
            digest: ask.payload_sha256?,
            connection_generation: self.active_connection_generation?,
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
            self.bump_generation();
        }
        expired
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
        self.collapse_inspect_off_selection();
        true
    }

    /// Moves Pending Asks Hub selection to the next ask (wrapping cleanly around the list).
    pub fn select_next_ask(&mut self) {
        let len = self.pending_asks.len();
        if len == 0 {
            self.asks_hub.selected_ask_id = None;
            self.asks_hub.deny_reason_draft.clear();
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
        self.collapse_inspect_off_selection();
    }

    /// Moves Pending Asks Hub selection to the previous ask (wrapping cleanly around the list).
    pub fn select_prev_ask(&mut self) {
        let len = self.pending_asks.len();
        if len == 0 {
            self.asks_hub.selected_ask_id = None;
            self.asks_hub.deny_reason_draft.clear();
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
        self.collapse_inspect_off_selection();
    }

    /// Opens the Pending Asks Hub.
    ///
    /// On a fresh open (`!was_open`), resets selection to the top highest-priority ask
    /// (`pending_asks.first()`, clearing any stale deny-reason draft when selection changes) so a
    /// newly arrived blocking `P0`/`P1` ask is immediately focused instead of a previously
    /// hydrated lower-priority item. While already open, preserves the current selection and
    /// never silently auto-promotes a disappeared ask.
    pub fn open_asks_hub(&mut self) {
        let was_open = self.asks_hub.open;
        self.asks_hub.open = true;
        if !was_open {
            let next_selection = self.pending_asks.first().map(|ask| ask.ask_id.clone());
            if self.asks_hub.selected_ask_id != next_selection {
                self.asks_hub.selected_ask_id = next_selection;
                self.asks_hub.deny_reason_draft.clear();
            }
        }
        self.reconcile_selection_only();
    }

    /// Closes the Pending Asks Hub and resets transient inspect/draft state.
    pub fn close_asks_hub(&mut self) {
        self.asks_hub.open = false;
        self.asks_hub.follow = None;
        self.asks_hub.followed = false;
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

    /// Asks the person can act on: everything but the questions between agents.
    fn actionable_asks(&self) -> impl Iterator<Item = &PendingAskSummary> {
        self.pending_asks
            .iter()
            .filter(|ask| ask.source != PendingAskSource::MthopMessage)
    }

    #[must_use]
    pub fn actionable_ask_count(&self) -> usize {
        self.actionable_asks().count()
    }

    /// Returns the highest-urgency priority tier among the asks the person can act on.
    #[must_use]
    pub fn highest_priority(&self) -> Option<PendingAskPriority> {
        self.actionable_asks().map(|ask| ask.priority).min()
    }

    /// Whether the app still holds this approval from its push, not yet from a daemon snapshot.
    #[must_use]
    pub fn is_optimistic_approval(&self, approval_id: ApprovalId) -> bool {
        self.optimistic_approvals.contains_key(&approval_id)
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

    fn record_optimistic_approval(
        &mut self,
        approval_id: ApprovalId,
        event_seq: u64,
        ask: PendingAskSummary,
    ) {
        if !self.optimistic_approvals.contains_key(&approval_id)
            && self.optimistic_approvals.len() >= MAX_PENDING_ASKS
            && let Some(oldest_id) = self
                .optimistic_approvals
                .iter()
                .min_by_key(|&(&id, (seq, _))| (*seq, id))
                .map(|(&id, _)| id)
        {
            self.optimistic_approvals.remove(&oldest_id);
        }
        self.optimistic_approvals
            .entry(approval_id)
            .and_modify(|(existing_seq, existing_ask)| {
                *existing_seq = (*existing_seq).max(event_seq);
                *existing_ask = ask.clone();
            })
            .or_insert((event_seq, ask));
    }

    fn record_resolved_tombstone(&mut self, approval_id: ApprovalId, seq: u64, applied: bool) {
        if !self.resolved_tombstones.contains_key(&approval_id)
            && self.resolved_tombstones.len() >= MAX_PENDING_ASKS
            && let Some(oldest_id) = self
                .resolved_tombstones
                .iter()
                .min_by_key(|&(&id, tomb)| (tomb.seq, id))
                .map(|(&id, _)| id)
        {
            self.resolved_tombstones.remove(&oldest_id);
        }
        self.resolved_tombstones
            .entry(approval_id)
            .and_modify(|existing| {
                existing.seq = existing.seq.max(seq);
                existing.applied |= applied;
            })
            .or_insert(ResolvedTombstone { seq, applied });
    }

    fn reconcile_selection_only(&mut self) {
        let selected_still_present = self
            .asks_hub
            .selected_ask_id
            .as_deref()
            .is_some_and(|id| self.pending_asks.iter().any(|ask| ask.ask_id == id));
        if !selected_still_present {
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
                            self.pending_asks
                                .iter()
                                .find(|ask| ask.approval_id == Some(id) && is_ask_resolvable(ask))
                        })
                        .map(|ask| ask.ask_id.clone())
                });
                self.asks_hub.followed = self.asks_hub.selected_ask_id.is_some();
                self.asks_hub.deny_reason_draft.clear();
            } else {
                let next_selection = self.pending_asks.first().map(|ask| ask.ask_id.clone());
                if self.asks_hub.selected_ask_id != next_selection {
                    self.asks_hub.selected_ask_id = next_selection;
                    self.asks_hub.deny_reason_draft.clear();
                }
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
    // Asks for the person come first, ordered P0 -> P3; questions between agents come last,
    // since there is nothing there to approve. The sort is stable, keeping the daemon's order
    // within a tier (P0/P1 oldest first, P2 overdue/deadline first, P3 file/line order).
    asks.sort_by_key(|ask| (ask.source == PendingAskSource::MthopMessage, ask.priority));
}

fn oversized_draft_redactor() -> Option<&'static Redactor> {
    static REDACTOR: OnceLock<Option<Redactor>> = OnceLock::new();
    REDACTOR.get_or_init(|| Redactor::new().ok()).as_ref()
}

fn bound_pending_ask_summary(ask: &mut PendingAskSummary) {
    truncate_string_in_place(&mut ask.ask_id, MAX_PROTOCOL_TAG_BYTES);
    truncate_string_in_place(&mut ask.title, MAX_PROTOCOL_TEXT_BYTES);
    truncate_string_in_place(&mut ask.detail, MAX_PROTOCOL_TEXT_BYTES);
}

fn truncate_string_in_place(input: &mut String, max_bytes: usize) {
    if input.len() > max_bytes {
        let cut = input.floor_char_boundary(max_bytes);
        input.truncate(cut);
    }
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
    fn stable_priority_sorting_preserves_daemon_p2_p3_order_and_selection() {
        let mut state = ControlPlaneState::default();

        // Daemon orders P2 overdue/deadline-first (even with newer `created_at_ms`) and P3 in
        // deterministic file/line order; client sort must strictly preserve intra-tier order.
        let p3_line_10 = make_ask(
            "decision-z-line10",
            PendingAskPriority::P3Decision,
            PendingAskSource::DecisionFile,
            None,
            None,
            None,
            500,
        );
        let p3_line_20 = make_ask(
            "decision-a-line20",
            PendingAskPriority::P3Decision,
            PendingAskSource::DecisionFile,
            None,
            None,
            None,
            10,
        );
        let p2_overdue_newer = make_ask(
            "mthop-overdue",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(PaneId(2)),
            None,
            None,
            900,
        );
        let p2_normal_older = make_ask(
            "mthop-normal",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(PaneId(2)),
            None,
            None,
            100,
        );
        let p1_first = make_ask(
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

        state.apply_pending_asks(
            vec![
                p3_line_10.clone(),
                p2_overdue_newer.clone(),
                p1_first.clone(),
                p3_line_20.clone(),
                p2_normal_older.clone(),
                p0.clone(),
            ],
            1,
        );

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
                "decision-z-line10",
                "decision-a-line20",
                "mthop-overdue",
                "mthop-normal",
            ]
        );
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-99")
        );

        // Explicit selection survives refreshes while present, falls back when removed, and clears on empty.
        assert!(state.select_ask("mthop-overdue"));
        state.apply_pending_asks(vec![p2_overdue_newer, p0], 2);
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("mthop-overdue")
        );
        state.apply_pending_asks(vec![p3_line_10, p2_normal_older], 3);
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("decision-z-line10")
        );
        state.apply_pending_asks(Vec::new(), 4);
        assert_eq!(state.asks_hub.selected_ask_id, None);
    }

    #[test]
    fn cas_resolution_guard_enforces_digest_terminal_outcomes_and_generation_disconnect()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ControlPlaneState::default();
        assert!(!state.accepts_generation(1));
        state.on_connected(7);
        assert!(state.accepts_generation(7));
        assert!(!state.accepts_generation(6));
        assert!(!state.accepts_generation(0));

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
        let valid_p1_second = make_ask(
            "approval-45",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(4)),
            Some(ApprovalId(45)),
            Some(sample_digest(0xcd)),
            101,
        );
        let missing_sha = make_ask(
            "approval-42",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(4)),
            Some(ApprovalId(42)),
            None,
            102,
        );
        let zero_sha = make_ask(
            "approval-43",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(4)),
            Some(ApprovalId(43)),
            Some([0u8; 32]),
            103,
        );
        let p2_read_only = make_ask(
            "mthop-5",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(PaneId(4)),
            None,
            None,
            104,
        );
        let p3_read_only = make_ask(
            "decision-9",
            PendingAskPriority::P3Decision,
            PendingAskSource::DecisionFile,
            None,
            None,
            None,
            105,
        );

        state.apply_pending_asks(
            vec![
                valid_p1.clone(),
                valid_p1_second,
                missing_sha,
                zero_sha,
                p2_read_only,
                p3_read_only,
            ],
            1,
        );

        // Read-only asks and asks without a valid non-zero 32-byte digest are rejected without bumping gen.
        let gen_before_reject = state.snapshot_generation;
        for rejected in ["mthop-5", "decision-9", "approval-42", "approval-43"] {
            assert!(
                state
                    .begin_resolution(rejected, ApprovalDecision::Approve)
                    .is_none()
            );
        }
        assert!(state.in_flight_resolutions.is_empty());
        assert_eq!(state.snapshot_generation, gen_before_reject);

        // Valid CAS ask succeeds once, bumps snapshot_generation, and blocks duplicates while in flight.
        state.asks_hub.set_deny_reason_draft("Needs manual check");
        let gen_before_begin = state.snapshot_generation;
        let req = state
            .begin_resolution("approval-41", ApprovalDecision::Deny)
            .ok_or("expected valid CAS resolution request")?;
        assert!(state.snapshot_generation > gen_before_begin);
        assert_eq!(req.approval_id, ApprovalId(41));
        assert_eq!(req.expected_payload_sha256, digest);
        assert_eq!(req.reason.as_deref(), Some("Needs manual check"));
        assert!(state.is_resolution_in_flight(ApprovalId(41)));
        assert!(
            state
                .begin_resolution("approval-41", ApprovalDecision::Deny)
                .is_none()
        );

        // Non-terminal `Failed` clears `in_flight_resolutions` and RETAINS the ask for inspection/retry.
        state.on_approval_resolution_outcome(
            ApprovalId(41),
            ResolutionFeedbackKind::Failed,
            Some("daemon RPC timed out".to_owned()),
            None,
        );
        assert!(!state.is_resolution_in_flight(ApprovalId(41)));
        assert!(
            state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(41)))
        );
        assert_eq!(
            state.asks_hub.last_feedback.as_ref().map(|fb| fb.kind),
            Some(ResolutionFeedbackKind::Failed)
        );

        // Terminal `NotApplied` clears `in_flight_resolutions`, REMOVES the dead ask, and tombstones
        // against stale snapshots so superseded/expired cards cannot resurrect.
        assert!(
            state
                .begin_resolution("approval-41", ApprovalDecision::Approve)
                .is_some()
        );
        state.on_approval_resolved(
            ApprovalId(41),
            false,
            Some("superseded by terminal input".to_owned()),
            Some(2),
        );
        assert!(!state.is_resolution_in_flight(ApprovalId(41)));
        assert!(
            !state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(41)))
        );
        assert_eq!(
            state.asks_hub.last_feedback.as_ref().map(|fb| fb.kind),
            Some(ResolutionFeedbackKind::NotApplied)
        );
        state.apply_pending_asks(vec![valid_p1], 1);
        assert!(
            !state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(41)))
        );

        // `Applied` removes the ask, and a late `Failed`/`NotApplied` RPC outcome never overwrites it.
        let valid_p1_second_again = make_ask(
            "approval-45",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(4)),
            Some(ApprovalId(45)),
            Some(sample_digest(0xcd)),
            101,
        );
        let p2_keep = make_ask(
            "mthop-5",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(PaneId(4)),
            None,
            None,
            104,
        );
        state.apply_pending_asks(vec![valid_p1_second_again, p2_keep], 2);
        assert!(
            state
                .begin_resolution("approval-45", ApprovalDecision::Approve)
                .is_some()
        );
        state.on_approval_resolved(ApprovalId(45), true, None, Some(3));
        assert!(!state.is_resolution_in_flight(ApprovalId(45)));
        assert!(
            !state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(45)))
        );
        assert_eq!(
            state.asks_hub.last_feedback.as_ref().map(|fb| fb.kind),
            Some(ResolutionFeedbackKind::Applied)
        );

        state.on_approval_resolution_outcome(
            ApprovalId(45),
            ResolutionFeedbackKind::Failed,
            Some("late rpc timeout".to_owned()),
            None,
        );
        assert_eq!(
            state.asks_hub.last_feedback.as_ref().map(|fb| fb.kind),
            Some(ResolutionFeedbackKind::Applied)
        );
        state.on_approval_resolution_outcome(
            ApprovalId(45),
            ResolutionFeedbackKind::NotApplied,
            Some("duplicate".to_owned()),
            Some(4),
        );
        assert_eq!(
            state.asks_hub.last_feedback.as_ref().map(|fb| fb.kind),
            Some(ResolutionFeedbackKind::Applied)
        );

        // A resolution for a request that was never shown or answered says nothing.
        let shown = state.asks_hub.last_feedback.clone();
        state.on_approval_resolved(ApprovalId(99), false, None, Some(5));
        assert_eq!(state.asks_hub.last_feedback, shown);

        // `on_disconnected` clears snapshots, feedback, connection generation, snapshot seq, and in-flight.
        state.apply_mthop_peers(vec![MthopPeerSummary {
            name: "peer-1".to_owned(),
            agent: None,
            status: MthopPeerStatus::Online,
            pending_messages: 0,
            needs_reply_count: 0,
            last_used_at_ms: 1,
        }]);
        state.apply_timeline(
            None,
            vec![TimelineEventSummary {
                event_id: "ev-1".to_owned(),
                pane_id: Some(PaneId(4)),
                actor: TimelineActor::Claude,
                kind: "tool".to_owned(),
                summary: "ran".to_owned(),
                diff_origin: None,
                timestamp_ms: 1,
            }],
        );
        state.apply_hook_history(legacy(vec![HookEventSummary {
            hook_event_id: 1,
            pane_id: Some(PaneId(4)),
            hook_name: "pre".to_owned(),
            agent_kind: "claude".to_owned(),
            detail: "ok".to_owned(),
            outcome: None,
            exit_code: Some(0),
            duration_ms: Some(1),
            created_at_ms: 1,
        }]));
        state.toggle_inspect_ask("mthop-5");
        assert_eq!(state.asks_hub.expanded_ask_id.as_deref(), Some("mthop-5"));
        let active_req = ApprovalRequest {
            approval_id: ApprovalId(44),
            pane_id: PaneId(4),
            summary: "Pending before disconnect".to_owned(),
            redacted_command: "echo test".to_owned(),
            payload_sha256: digest,
            risk_level: ApprovalRiskLevel::Elevated,
            reason: String::new(),
        };
        assert!(state.on_approval_request(&active_req, 5));
        assert!(
            state
                .begin_resolution("approval-44", ApprovalDecision::Approve)
                .is_some()
        );
        assert!(state.is_resolution_in_flight(ApprovalId(44)));
        assert!(state.set_timeline_filter_pane(Some(PaneId(4))));
        let gen_before = state.snapshot_generation;
        state.on_disconnected();
        assert_eq!(state.timeline_filter_pane, None);
        assert!(state.pending_asks.is_empty());
        assert!(state.optimistic_approvals.is_empty());
        assert!(state.resolved_tombstones.is_empty());
        assert!(state.mthop_peers.is_empty());
        assert!(state.timeline.is_empty());
        assert!(state.hook_events.is_empty());
        assert!(state.in_flight_resolutions.is_empty());
        assert_eq!(state.asks_hub.selected_ask_id, None);
        assert_eq!(state.asks_hub.expanded_ask_id, None);
        assert_eq!(state.asks_hub.last_feedback, None);
        assert_eq!(state.last_snapshot_seq, None);
        assert_eq!(state.active_connection_generation(), None);
        assert!(!state.accepts_generation(7));
        assert!(state.snapshot_generation > gen_before);

        Ok(())
    }

    #[test]
    fn stale_snapshot_races_preserve_optimistic_in_flight_block_resurrection_and_reject_zero_sha()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ControlPlaneState::default();
        let pane_id = PaneId(12);

        // Zero-SHA256 ApprovalRequest is rejected without inserting, elevating attention, or bumping gen.
        let gen_initial = state.snapshot_generation;
        let bad_req = ApprovalRequest {
            approval_id: ApprovalId(59),
            pane_id,
            summary: "Bad digest".to_owned(),
            redacted_command: "echo hi".to_owned(),
            payload_sha256: [0u8; 32],
            risk_level: ApprovalRiskLevel::Critical,
            reason: "malformed".to_owned(),
        };
        assert!(!state.on_approval_request(&bad_req, 1));
        assert!(state.pending_asks.is_empty());
        assert_eq!(state.pane_attention_override(pane_id), None);
        assert_eq!(state.snapshot_generation, gen_initial);

        // 1a: Optimistic ask + active in-flight lock at event_seq=2 survives stale snapshot_seq=1.
        let req = ApprovalRequest {
            approval_id: ApprovalId(60),
            pane_id,
            summary: "a".repeat(MAX_PROTOCOL_TEXT_BYTES + 128),
            redacted_command: "b".repeat(MAX_PROTOCOL_TEXT_BYTES + 128),
            payload_sha256: sample_digest(0x60),
            risk_level: ApprovalRiskLevel::Elevated,
            reason: "reason".to_owned(),
        };
        assert!(state.on_approval_request(&req, 2));
        let inserted = state
            .pending_asks
            .first()
            .ok_or("expected optimistic ask")?;
        assert!(inserted.title.len() <= MAX_PROTOCOL_TEXT_BYTES);
        assert!(inserted.detail.len() <= MAX_PROTOCOL_TEXT_BYTES);
        assert!(
            state
                .begin_resolution("approval-60", ApprovalDecision::Approve)
                .is_some()
        );

        state.apply_pending_asks(Vec::new(), 1);
        assert_eq!(state.total_pending_asks(), 1);
        assert!(state.is_resolution_in_flight(ApprovalId(60)));
        assert!(
            state
                .begin_resolution("approval-60", ApprovalDecision::Approve)
                .is_none()
        );

        // 1b: Resolved ask at event_seq=3 is NOT resurrected by stale snapshot_seq=2 containing it.
        state.on_approval_resolved(ApprovalId(60), true, None, Some(3));
        assert!(state.pending_asks.is_empty());
        assert!(!state.is_resolution_in_flight(ApprovalId(60)));

        let stale_ask = make_ask(
            "approval-60",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(pane_id),
            Some(ApprovalId(60)),
            Some(sample_digest(0x60)),
            200,
        );
        state.apply_pending_asks(vec![stale_ask], 2);
        assert!(state.pending_asks.is_empty());
        assert_eq!(state.pane_attention_override(pane_id), None);

        // Authoritative snapshot at snapshot_seq=3 without approval-60 prunes the tombstone cleanly.
        state.apply_pending_asks(Vec::new(), 3);
        assert!(state.resolved_tombstones.is_empty());

        // Strictly older out-of-order snapshot (snapshot_seq < last_snapshot_seq) is ignored
        // immediately so it can never resurrect a pruned ask.
        let resurrected_candidate = make_ask(
            "approval-60",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(pane_id),
            Some(ApprovalId(60)),
            Some(sample_digest(0x60)),
            200,
        );
        state.apply_pending_asks(vec![resurrected_candidate], 2);
        assert!(state.pending_asks.is_empty());

        // A tombstone strictly older than snapshot_seq is unconditionally pruned even when the
        // snapshot carries that approval ID, so an ID never lives in both pending_asks and
        // resolved_tombstones simultaneously.
        state.on_approval_resolved(ApprovalId(62), false, None, Some(3));
        let newer_snapshot_ask = make_ask(
            "approval-62",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(pane_id),
            Some(ApprovalId(62)),
            Some(sample_digest(0x62)),
            210,
        );
        state.apply_pending_asks(vec![newer_snapshot_ask], 4);
        assert!(
            state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(62)))
        );
        assert!(!state.resolved_tombstones.contains_key(&ApprovalId(62)));
        state.apply_pending_asks(Vec::new(), 4);

        // Late ApprovalRequest with event_seq <= last_snapshot_seq is ignored after tombstone pruning
        // so a delayed push can never resurrect a resolved ask.
        assert!(!state.on_approval_request(&req, 3));
        assert!(!state.on_approval_request(&req, 2));
        assert!(state.pending_asks.is_empty());

        // Matching in on_approval_request is strictly by approval_id (never by ask_id string alone).
        let colliding_p2 = make_ask(
            "approval-61",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(pane_id),
            None,
            None,
            250,
        );
        state.apply_pending_asks(vec![colliding_p2], 4);
        let real_req = ApprovalRequest {
            approval_id: ApprovalId(61),
            pane_id,
            summary: "Real approval".to_owned(),
            redacted_command: "cargo test".to_owned(),
            payload_sha256: sample_digest(0x61),
            risk_level: ApprovalRiskLevel::Elevated,
            reason: String::new(),
        };
        assert!(state.on_approval_request(&real_req, 5));
        assert!(
            state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(61)))
        );

        Ok(())
    }

    #[test]
    fn pane_close_prunes_hook_asks_in_flight_and_timeline_filter() {
        let mut state = ControlPlaneState::default();
        let closed_pane = PaneId(7);
        let surviving_pane = PaneId(8);

        let ask_closed = make_ask(
            "approval-70",
            PendingAskPriority::P0Critical,
            PendingAskSource::HookApproval,
            Some(closed_pane),
            Some(ApprovalId(70)),
            Some(sample_digest(0x70)),
            100,
        );
        let ask_surviving = make_ask(
            "approval-71",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(surviving_pane),
            Some(ApprovalId(71)),
            Some(sample_digest(0x71)),
            110,
        );
        let p2_mthop_same_pane = make_ask(
            "mthop-7",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(closed_pane),
            None,
            None,
            120,
        );
        state.apply_pending_asks(
            vec![
                ask_closed.clone(),
                ask_surviving.clone(),
                p2_mthop_same_pane.clone(),
            ],
            1,
        );
        assert!(
            state
                .begin_resolution("approval-70", ApprovalDecision::Approve)
                .is_some()
        );
        assert!(state.set_timeline_filter_pane(Some(closed_pane)));
        state.apply_timeline(
            Some(closed_pane),
            vec![TimelineEventSummary {
                event_id: "tl-1".to_owned(),
                pane_id: Some(closed_pane),
                actor: TimelineActor::Claude,
                kind: "cmd".to_owned(),
                summary: "work".to_owned(),
                diff_origin: None,
                timestamp_ms: 1,
            }],
        );
        state.toggle_inspect_ask("approval-70");

        let gen_before = state.snapshot_generation;
        assert!(state.on_pane_closed(closed_pane));
        assert!(state.snapshot_generation > gen_before);
        assert_eq!(state.timeline_filter_pane, None);
        assert!(state.timeline.is_empty());
        assert!(!state.is_resolution_in_flight(ApprovalId(70)));
        assert_eq!(state.asks_hub.expanded_ask_id, None);
        let remaining_ids: Vec<&str> = state
            .pending_asks
            .iter()
            .map(|a| a.ask_id.as_str())
            .collect();
        assert_eq!(remaining_ids, vec!["approval-71", "mthop-7"]);

        // An in-flight pre-close snapshot containing approval-70 cannot briefly flash it back.
        state.apply_pending_asks(
            vec![
                ask_closed,
                ask_surviving.clone(),
                p2_mthop_same_pane.clone(),
            ],
            1,
        );
        assert!(
            !state
                .pending_asks
                .iter()
                .any(|ask| ask.approval_id == Some(ApprovalId(70)))
        );
        // Post-close snapshot without approval-70 prunes the tombstone cleanly.
        state.apply_pending_asks(vec![ask_surviving, p2_mthop_same_pane], 1);
        assert!(state.resolved_tombstones.is_empty());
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
        state.apply_pending_asks(vec![ask], 1);

        state.toggle_inspect_ask("approval-7");
        assert_eq!(
            state.asks_hub.expanded_ask_id.as_deref(),
            Some("approval-7")
        );
        assert!(state.in_flight_resolutions.is_empty());

        state.toggle_inspect_ask("approval-7");
        assert_eq!(state.asks_hub.expanded_ask_id, None);
        assert!(state.in_flight_resolutions.is_empty());

        state.toggle_inspect_ask("approval-7");
        state.apply_pending_asks(Vec::new(), 2);
        assert_eq!(state.asks_hub.expanded_ask_id, None);
        assert!(state.in_flight_resolutions.is_empty());
    }

    #[test]
    fn inspecting_an_ask_selects_it_and_moving_the_selection_closes_the_card() {
        let mut state = ControlPlaneState::default();
        let asks = [7, 8].map(|id| {
            make_ask(
                &format!("approval-{id}"),
                PendingAskPriority::P1Approval,
                PendingAskSource::HookApproval,
                Some(PaneId(1)),
                Some(ApprovalId(id)),
                Some(sample_digest(0x77)),
                100 + id,
            )
        });
        state.apply_pending_asks(asks.to_vec(), 1);

        state.toggle_inspect_ask("approval-8");
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-8")
        );
        state.select_next_ask();
        assert_eq!(state.asks_hub.expanded_ask_id, None);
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
        assert!(state.on_approval_request(&p1_req, 1));
        assert_eq!(
            state.pane_attention_override(pane_id),
            Some(PaneAttentionState::NeedsYou)
        );

        let authoritative = make_ask(
            "approval-50",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(pane_id),
            Some(ApprovalId(50)),
            Some(sample_digest(0x50)),
            1_767_158_400_000,
        );
        state.apply_pending_asks(vec![authoritative], 1);
        assert_eq!(state.total_pending_asks(), 1);

        let p0_req = ApprovalRequest {
            approval_id: ApprovalId(51),
            pane_id,
            summary: "Recursive delete".to_owned(),
            redacted_command: "rm -rf /tmp/demo".to_owned(),
            payload_sha256: sample_digest(0x51),
            risk_level: ApprovalRiskLevel::Critical,
            reason: "Destructive command".to_owned(),
        };
        assert!(state.on_approval_request(&p0_req, 2));
        assert_eq!(
            state.pane_attention_override(pane_id),
            Some(PaneAttentionState::Stuck)
        );

        state.on_approval_resolved(ApprovalId(51), true, None, Some(3));
        assert_eq!(
            state.pane_attention_override(pane_id),
            Some(PaneAttentionState::NeedsYou)
        );
        state.on_approval_resolved(ApprovalId(50), true, None, Some(4));
        assert_eq!(state.pane_attention_override(pane_id), None);
    }

    fn legacy(events: Vec<HookEventSummary>) -> HookHistoryUpdate {
        HookHistoryUpdate::legacy(events, DEFAULT_HOOK_EVENTS_LIMIT)
    }

    #[test]
    fn debug_formatting_redacts_all_sensitive_payload_and_reason_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ControlPlaneState::default();
        let canary_ask_id = "canary-ask-id-9f2a";
        let canary_title = "canary-summary-title-4b8c";
        let canary_detail = "canary-command-detail-7e1d";
        let canary_opt = "canary-optimistic-cmd-2a7f";
        let canary_draft = "canary-deny-draft-3c6f";
        let canary_feedback = "canary-feedback-reason-8a2e";
        let canary_peer = "canary-peer-name-5d9b";
        let canary_timeline = "canary-timeline-summary-1f4a";
        let canary_hook = "canary-hook-detail-6c3e";
        let digest = sample_digest(0x5a);

        state.apply_pending_asks(
            vec![PendingAskSummary {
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
            }],
            1,
        );
        assert!(state.on_approval_request(
            &ApprovalRequest {
                approval_id: ApprovalId(89),
                pane_id: PaneId(3),
                summary: canary_opt.to_owned(),
                redacted_command: canary_opt.to_owned(),
                payload_sha256: digest,
                risk_level: ApprovalRiskLevel::Elevated,
                reason: String::new(),
            },
            2,
        ));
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
        state.apply_hook_history(legacy(vec![HookEventSummary {
            hook_event_id: 1,
            pane_id: Some(PaneId(3)),
            hook_name: "canary-hook-name".to_owned(),
            agent_kind: "claude".to_owned(),
            detail: canary_hook.to_owned(),
            outcome: Some("canary-outcome".to_owned()),
            exit_code: Some(0),
            duration_ms: Some(4),
            created_at_ms: 1003,
        }]));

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
            canary_opt,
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

    #[test]
    fn oversized_deny_draft_redacts_spanning_secret_and_snapshots_clamp_string_bounds()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ControlPlaneState::default();

        // Normal drafts (<= 8 KiB) are stored verbatim without regex overhead.
        state.asks_hub.set_deny_reason_draft("Needs confirmation");
        assert_eq!(state.asks_hub.deny_reason_draft, "Needs confirmation");

        // Oversized (> 8 KiB) paste with a secret spanning byte 8192 is redacted before truncation.
        let synthetic_key = ["AKIA", "0123456789ABCDEF"].concat();
        let prefix = format!("{} ", "x".repeat(MAX_PROTOCOL_TEXT_BYTES - 11));
        let oversized = format!("{prefix}{synthetic_key} tail");
        assert!(oversized.len() > MAX_PROTOCOL_TEXT_BYTES);
        state.asks_hub.set_deny_reason_draft(&oversized);
        let key_prefix = synthetic_key.get(..10).ok_or("missing synthetic prefix")?;
        assert!(state.asks_hub.deny_reason_draft.len() <= MAX_PROTOCOL_TEXT_BYTES);
        assert!(!state.asks_hub.deny_reason_draft.contains(&synthetic_key));
        assert!(!state.asks_hub.deny_reason_draft.contains(key_prefix));
        assert!(state.asks_hub.deny_reason_draft.contains("[REDACTED:"));

        // Client-side byte bounds clamp oversized incoming snapshot strings.
        let long_tag = "t".repeat(MAX_PROTOCOL_TAG_BYTES + 32);
        let long_text = "z".repeat(MAX_PROTOCOL_TEXT_BYTES + 64);
        state.apply_pending_asks(
            vec![PendingAskSummary {
                ask_id: long_tag.clone(),
                priority: PendingAskPriority::P2Reply,
                source: PendingAskSource::MthopMessage,
                pane_id: None,
                approval_id: None,
                payload_sha256: None,
                title: long_text.clone(),
                detail: long_text.clone(),
                risk_level: ApprovalRiskLevel::Normal,
                created_at_ms: 1,
            }],
            1,
        );
        let ask = state.pending_asks.first().ok_or("expected bounded ask")?;
        assert_eq!(ask.ask_id.len(), MAX_PROTOCOL_TAG_BYTES);
        assert_eq!(ask.title.len(), MAX_PROTOCOL_TEXT_BYTES);
        assert_eq!(ask.detail.len(), MAX_PROTOCOL_TEXT_BYTES);

        state.apply_mthop_peers(vec![MthopPeerSummary {
            name: long_tag.clone(),
            agent: Some(long_tag.clone()),
            status: MthopPeerStatus::Online,
            pending_messages: 0,
            needs_reply_count: 0,
            last_used_at_ms: 1,
        }]);
        let peer = state.mthop_peers.first().ok_or("expected bounded peer")?;
        assert_eq!(peer.name.len(), MAX_PROTOCOL_TAG_BYTES);
        assert_eq!(
            peer.agent.as_deref().map(str::len),
            Some(MAX_PROTOCOL_TAG_BYTES)
        );

        state.apply_timeline(
            None,
            vec![TimelineEventSummary {
                event_id: long_tag.clone(),
                pane_id: None,
                actor: TimelineActor::Claude,
                kind: long_tag.clone(),
                summary: long_text.clone(),
                diff_origin: None,
                timestamp_ms: 1,
            }],
        );
        let tl = state.timeline.first().ok_or("expected bounded timeline")?;
        assert_eq!(tl.event_id.len(), MAX_PROTOCOL_TAG_BYTES);
        assert_eq!(tl.kind.len(), MAX_PROTOCOL_TAG_BYTES);
        assert_eq!(tl.summary.len(), MAX_PROTOCOL_TEXT_BYTES);

        state.apply_hook_history(legacy(vec![HookEventSummary {
            hook_event_id: 1,
            pane_id: None,
            hook_name: long_tag.clone(),
            agent_kind: long_tag.clone(),
            detail: long_text,
            outcome: Some(long_tag),
            exit_code: Some(0),
            duration_ms: Some(1),
            created_at_ms: 1,
        }]));
        let hook = &state
            .hook_events
            .first()
            .ok_or("expected bounded hook")?
            .event;
        assert_eq!(hook.hook_name.len(), MAX_PROTOCOL_TAG_BYTES);
        assert_eq!(hook.agent_kind.len(), MAX_PROTOCOL_TAG_BYTES);
        assert_eq!(hook.detail.len(), MAX_PROTOCOL_TEXT_BYTES);
        assert_eq!(
            hook.outcome.as_deref().map(str::len),
            Some(MAX_PROTOCOL_TAG_BYTES)
        );

        Ok(())
    }

    #[test]
    fn open_asks_hub_blocks_silent_auto_promotion_and_approve_clears_deny_draft()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut state = ControlPlaneState::default();
        let ask_a = make_ask(
            "approval-101",
            PendingAskPriority::P0Critical,
            PendingAskSource::HookApproval,
            Some(PaneId(1)),
            Some(ApprovalId(101)),
            Some(sample_digest(0x11)),
            100,
        );
        let ask_b = make_ask(
            "approval-102",
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(PaneId(1)),
            Some(ApprovalId(102)),
            Some(sample_digest(0x22)),
            200,
        );
        let ask_c = make_ask(
            "approval-103",
            PendingAskPriority::P0Critical,
            PendingAskSource::HookApproval,
            Some(PaneId(2)),
            Some(ApprovalId(103)),
            Some(sample_digest(0x33)),
            300,
        );

        let first = ask_a.clone();
        state.apply_pending_asks(vec![ask_a, ask_b.clone()], 1);
        state.open_asks_hub();
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-101")
        );

        // When the selected ask disappears while the hub is open, selection clears to `None`
        // (no silent auto-promotion to `approval-102`) and the deny-reason draft is wiped.
        state.asks_hub.set_deny_reason_draft("do not run");
        state.apply_pending_asks(vec![ask_b.clone()], 2);
        assert_eq!(state.asks_hub.selected_ask_id, None);
        assert!(state.asks_hub.deny_reason_draft.is_empty());

        // New asks arriving while open with `selected_ask_id == None` must stay unselected until
        // explicit user navigation.
        state.apply_pending_asks(vec![ask_b.clone(), ask_c], 3);
        assert_eq!(state.asks_hub.selected_ask_id, None);

        // Explicit keyboard navigation from `None` picks first (`next`) or last (`prev`).
        state.select_next_ask();
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-103")
        );
        state.asks_hub.selected_ask_id = None;
        state.select_prev_ask();
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-102")
        );

        // `begin_resolution(..., Approve)` unconditionally clears any leftover deny-reason draft.
        state.asks_hub.set_deny_reason_draft("stale deny text");
        let req = state
            .begin_resolution("approval-102", ApprovalDecision::Approve)
            .ok_or("expected valid CAS approve request")?;
        assert_eq!(req.reason, None);
        assert!(state.asks_hub.deny_reason_draft.is_empty());

        // A card the person decided here hands the selection to the next one.
        let mut decided = ControlPlaneState::default();
        decided.apply_pending_asks(vec![first.clone(), ask_b.clone()], 1);
        decided.open_asks_hub();
        decided
            .begin_resolution("approval-101", ApprovalDecision::Approve)
            .ok_or("expected valid CAS approve request")?;
        let applied = ResolutionFeedbackKind::Applied;
        decided.on_approval_resolution_outcome(ApprovalId(101), applied, None, None);
        assert_eq!(
            decided.asks_hub.selected_ask_id.as_deref(),
            Some("approval-102")
        );

        // Re-opening after closing with `None` selection explicitly selects the first ask.
        state.close_asks_hub();
        state.asks_hub.selected_ask_id = None;
        state.open_asks_hub();
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-103")
        );

        // When a lower-priority P2 ask is hydrated while closed and a P0 blocking ask arrives
        // before opening, fresh `open_asks_hub()` focuses P0 (`first()`) and clears any stale
        // deny-reason draft, while calling `open_asks_hub()` while already open preserves the
        // user's selection (and never promotes `None`).
        state.close_asks_hub();
        let p2_mthop = make_ask(
            "mthop-201",
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            Some(PaneId(2)),
            None,
            None,
            400,
        );
        let p0_blocking = make_ask(
            "approval-202",
            PendingAskPriority::P0Critical,
            PendingAskSource::HookApproval,
            Some(PaneId(2)),
            Some(ApprovalId(202)),
            Some(sample_digest(0x44)),
            500,
        );
        state.apply_pending_asks(vec![p2_mthop.clone()], 4);
        assert_eq!(state.asks_hub.selected_ask_id.as_deref(), Some("mthop-201"));
        state.asks_hub.set_deny_reason_draft("stale closed draft");
        state.apply_pending_asks(vec![p2_mthop, p0_blocking], 5);
        assert_eq!(state.asks_hub.selected_ask_id.as_deref(), Some("mthop-201"));
        state.open_asks_hub();
        assert_eq!(
            state.asks_hub.selected_ask_id.as_deref(),
            Some("approval-202")
        );
        assert!(state.asks_hub.deny_reason_draft.is_empty());

        assert!(state.select_ask("mthop-201"));
        state.open_asks_hub();
        assert_eq!(state.asks_hub.selected_ask_id.as_deref(), Some("mthop-201"));
        state.asks_hub.selected_ask_id = None;
        state.open_asks_hub();
        assert_eq!(state.asks_hub.selected_ask_id, None);

        Ok(())
    }

    #[test]
    fn hiding_settings_keeps_its_tab_and_closing_it_leaves_the_surface_underneath() {
        let mut state = ControlPlaneState::default();
        state.set_surface_mode(SurfaceMode::AgentView);
        state.open_settings(SettingsSection::Keyboard);

        state.hide_settings();
        assert!(state.settings_open && !state.settings_shown);
        assert_eq!(state.settings_section, SettingsSection::Keyboard);

        state.open_settings(state.settings_section);
        state.close_settings();
        assert!(!state.settings_open && !state.settings_shown);
        assert_eq!(state.surface_mode, SurfaceMode::AgentView);
    }
}
