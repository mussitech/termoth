use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Pixels, ScrollHandle, SharedString, Size, StatefulInteractiveElement, Styled, div, px,
};
use termoth_protocol::{
    MAX_PROTOCOL_TEXT_BYTES, MthopPeerStatus, PaneId, PendingAskPriority, PendingAskSummary,
    TimelineActor, TimelineDiffOrigin,
};
use termoth_redact::{is_unsafe_invisible_or_control, strip_terminal_escapes_and_invisibles};
use termoth_theme::CursorState;
use termoth_ui::{MAX_PASTE_BYTES, SessionBadgeKind, TermothTheme, mono_font};

use crate::chrome::asks_hub::{
    AsksHubAskItem, AsksHubFeedback, MAX_INSPECT_LINES, analyze_inspect_payload_truncation,
    is_ask_escalated, priority_badge_spec, risk_badge_spec, source_id_tag, source_label,
};
use crate::chrome::settings_sheet::format_hook_timing;
use crate::chrome::{
    UiAction, UiCallback, bounded_utf8_prefix, caption_font, chrome_hairline, footer_font,
    format_primary_shortcut, format_secondary_shift_shortcut, is_disallowed_ui_char,
    mono_metric_font, overlay_hairline, session_badge_with_status, srgb, ui_body_font,
    ui_label_font, ui_semibold_font,
};
use crate::control_plane_state::{ResolutionFeedbackKind, is_ask_resolvable};

/// Maximum UTF-8 byte length stored in the Agent View bottom composer draft buffer.
pub const MAX_COMPOSER_DRAFT_BYTES: usize = 4096;

/// Available content width threshold (in logical pixels) at or above which Agent View renders its
/// two-column layout (`268px` roster + `flex_1` stream); below this threshold the roster stacks
/// above the stream with a bounded height so narrow `640×420` windows never clip or overflow.
pub const AGENT_VIEW_WIDE_BREAKPOINT_PX: f32 = 880.0;

const COMPACT_HEADER_WIDTH_PX: f32 = 680.0;
const ULTRA_COMPACT_COMPOSER_WIDTH_PX: f32 = 500.0;
const ROSTER_WIDE_WIDTH_PX: f32 = 268.0;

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

/// Appends sanitized single-line input to `draft` while respecting [`MAX_COMPOSER_DRAFT_BYTES`]
/// on a valid UTF-8 character boundary. Returns `true` when at least one byte was appended.
pub fn append_composer_input(draft: &mut String, raw: &str) -> bool {
    let remaining = MAX_COMPOSER_DRAFT_BYTES.saturating_sub(draft.len());
    if remaining == 0 {
        return false;
    }
    let sanitized = sanitize_composer_input(raw, remaining);
    if sanitized.is_empty() {
        return false;
    }
    draft.push_str(&sanitized);
    true
}

/// Filters daemon pending asks down to CAS-resolvable blocking approvals (`P0`/`P1`
/// `HookApproval` entries with both an `approval_id` and a non-zero 32-byte SHA-256 digest)
/// eligible for inline approval cards inside Agent View.
///
/// Read-only `P2` `mthop` messages, `P3` decision files, and zero-digest asks are strictly
/// excluded so inline Approve/Deny controls never mount on non-resolvable items.
#[must_use]
pub fn filter_inline_approvals<'a>(asks: &'a [PendingAskSummary]) -> Vec<&'a PendingAskSummary> {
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
    pub last_used_at_ms: u64,
}

impl fmt::Debug for AgentPeerItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentPeerItem")
            .field("name_len", &self.name.len())
            .field("agent_len", &self.agent.as_deref().map(str::len))
            .field("status", &self.status)
            .field("pending_messages", &self.pending_messages)
            .field("needs_reply_count", &self.needs_reply_count)
            .field("last_used_at_ms", &self.last_used_at_ms)
            .finish()
    }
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
    pub total_pending_asks: usize,
    pub blocking_asks_count: usize,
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
    pub composer_focused: bool,
    pub composer_can_send: bool,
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
            .field("composer_focused", &self.composer_focused)
            .field("composer_can_send", &self.composer_can_send)
            .field("daemon_connected", &self.daemon_connected)
            .finish()
    }
}

/// Interactive callbacks wired from Page 2 Agent View back into `WorkspaceView`.
pub struct AgentViewActions {
    pub on_refresh: UiAction,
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
    pub on_send_composer: UiAction,
}

impl fmt::Debug for AgentViewActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentViewActions").finish_non_exhaustive()
    }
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
    let ghost_hover_bg = theme.colors.papel.alpha(0.08);
    let ghost_hover_fg = theme.colors.papel;
    let seg_hover_bg = theme.colors.papel.alpha(0.06);
    let seg_hover_fg = theme.colors.texto;

    let all_active = model.timeline_filter_pane.is_none();
    let pane_filter_active = model.timeline_filter_pane.is_some();

    let on_filter_all = Rc::clone(&actions.on_set_timeline_filter);
    let mut all_btn = div()
        .id("agent-view-filter-all")
        .h(px(20.0))
        .px(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .font(cap_font.clone())
        .text_size(px(11.0))
        .line_height(px(14.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_filter_all(None, window, cx);
        })
        .child("All panes");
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
        None => SharedString::from("Focused pane"),
    };
    let mut focused_btn = div()
        .id("agent-view-filter-pane")
        .h(px(20.0))
        .max_w(px(128.0))
        .px(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .font(cap_font.clone())
        .text_size(px(11.0))
        .line_height(px(14.0))
        .child(div().truncate().child(second_label));

    if pane_filter_active {
        focused_btn = focused_btn
            .bg(theme.colors.grafite)
            .text_color(theme.colors.papel);
    } else if let Some(target_pid) = model.focused_pane_id {
        let on_filter_focused = Rc::clone(&actions.on_set_timeline_filter);
        focused_btn = focused_btn
            .text_color(theme.colors.apagado)
            .cursor_pointer()
            .hover(move |s| s.bg(seg_hover_bg).text_color(seg_hover_fg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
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
        .flex_shrink_0()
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
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .overflow_hidden()
        .child(
            div()
                .flex_shrink_0()
                .font(heading_font)
                .text_size(heading_size)
                .line_height(heading_lh)
                .text_color(theme.colors.papel)
                .child("Agent View"),
        );

    if !compact_bar {
        left_cluster = left_cluster.child(
            div()
                .flex_shrink_1()
                .min_w(px(0.0))
                .truncate()
                .font(summary_font)
                .text_size(px(11.5))
                .line_height(px(15.0))
                .text_color(theme.colors.apagado)
                .child(SharedString::from(format!(
                    "{} sessions · {} mthop · {} asks",
                    model.total_panes, model.total_peers, model.total_pending_asks
                ))),
        );
    }

    left_cluster = left_cluster.child(filter_pill);

    let on_refresh = Rc::clone(&actions.on_refresh);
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
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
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

    let (asks_bg, asks_border, asks_fg, asks_hover_bg) = if model.total_pending_asks > 0 {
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
        if model.total_pending_asks > 0 {
            SharedString::from(format!("Asks ({})", model.total_pending_asks))
        } else {
            SharedString::from("Asks")
        }
    } else if model.total_pending_asks > 0 {
        SharedString::from(format!(
            "Asks Hub · {} ({})",
            model.total_pending_asks,
            format_primary_shortcut("J")
        ))
    } else {
        SharedString::from(format!("Asks Hub ({})", format_primary_shortcut("J")))
    };
    let on_open_asks = Rc::clone(&actions.on_open_asks_hub);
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
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_open_asks(window, cx);
        })
        .child(asks_label);

    let return_label = if compact_bar {
        SharedString::from("Terminal")
    } else {
        SharedString::from(format!(
            "Terminal ({})",
            format_secondary_shift_shortcut("V")
        ))
    };
    let on_return = Rc::clone(&actions.on_return_to_terminal);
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
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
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
                .child(asks_btn)
                .child(return_btn),
        )
}

fn render_roster_column(
    theme: &TermothTheme,
    model: &AgentViewModel,
    is_wide: bool,
    stacked_max_h: f32,
    scroll_handle: &ScrollHandle,
    actions: &AgentViewActions,
) -> Div {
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
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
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
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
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
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .font(cap_font.clone())
                                .text_size(px(10.5))
                                .line_height(px(14.0))
                                .text_color(theme.colors.apagado)
                                .child("MTHOP PEERS"),
                        )
                        .child(
                            div()
                                .px(px(4.0))
                                .py(px(0.5))
                                .rounded(theme.geometry.radius_compact)
                                .bg(theme.colors.noite)
                                .border_1()
                                .border_color(chrome_hairline(theme))
                                .font(metric_font.clone())
                                .text_size(px(9.5))
                                .line_height(px(12.0))
                                .text_color(theme.colors.apagado)
                                .child("v5 · read-only"),
                        ),
                )
                .child(
                    div()
                        .font(metric_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child(SharedString::from(model.peers.len().to_string())),
                ),
        );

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
                .child("No active mthop peers"),
        );
    } else {
        for peer in &model.peers {
            let dot_color = peer_status_dot_color(theme, peer.status);
            let alive = matches!(
                peer.status,
                MthopPeerStatus::Online | MthopPeerStatus::Listening
            );

            let mut name_row = div()
                .flex_1()
                .min_w(px(0.0))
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
                        .bg(dot_color),
                )
                .child(
                    div()
                        .flex_shrink_1()
                        .min_w(px(0.0))
                        .truncate()
                        .font(label_font.clone())
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(if alive {
                            theme.colors.papel
                        } else {
                            theme.colors.texto
                        })
                        .child(peer.name.clone()),
                );

            if let Some(agent) = peer.agent.as_ref().filter(|s| !s.trim().is_empty()) {
                name_row = name_row.child(
                    div()
                        .flex_shrink_0()
                        .px(px(4.0))
                        .py(px(0.5))
                        .rounded(theme.geometry.radius_compact)
                        .bg(theme.colors.carvao)
                        .border_1()
                        .border_color(chrome_hairline(theme))
                        .font(metric_font.clone())
                        .text_size(px(9.5))
                        .line_height(px(12.0))
                        .text_color(theme.colors.apagado)
                        .child(agent.clone()),
                );
            }

            let counter_pill = if peer.needs_reply_count > 0 {
                let text = if peer.pending_messages > peer.needs_reply_count {
                    SharedString::from(format!(
                        "{} reply · {}",
                        peer.needs_reply_count, peer.pending_messages
                    ))
                } else {
                    SharedString::from(format!("{} reply", peer.needs_reply_count))
                };
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.cursor.alpha(0.16))
                    .border_1()
                    .border_color(theme.colors.cursor.alpha(0.42))
                    .font(metric_font.clone())
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .text_color(theme.colors.cursor)
                    .child(text)
            } else if peer.pending_messages > 0 {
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
                    .text_color(theme.colors.apagado)
                    .child(SharedString::from(format!(
                        "{} unread",
                        peer.pending_messages
                    )))
            } else {
                div()
                    .flex_shrink_0()
                    .font(metric_font.clone())
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .text_color(theme.colors.apagado)
                    .child(peer_status_label(peer.status))
            };

            peers_section = peers_section.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .rounded(px(6.0))
                    .bg(theme.colors.noite)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .child(name_row)
                    .child(counter_pill),
            );
        }
    }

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

    if is_wide {
        div()
            .w(px(ROSTER_WIDE_WIDTH_PX))
            .h_full()
            .min_h(px(0.0))
            .flex_shrink_0()
            .bg(theme.colors.carvao)
            .border_r_1()
            .border_color(chrome_hairline(theme))
            .overflow_hidden()
            .child(scroll_list)
    } else {
        div()
            .w_full()
            .h(px(stacked_max_h))
            .min_h(px(0.0))
            .flex_shrink_0()
            .bg(theme.colors.carvao)
            .border_b_1()
            .border_color(chrome_hairline(theme))
            .overflow_hidden()
            .child(scroll_list)
    }
}

fn render_feedback_banner(
    theme: &TermothTheme,
    fb: &AsksHubFeedback,
    actions: &AgentViewActions,
) -> Div {
    let (body_font, _, _) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (badge_label, accent) = match fb.kind {
        ResolutionFeedbackKind::Applied => ("Applied", theme.colors.luz),
        ResolutionFeedbackKind::NotApplied => ("Not applied", theme.colors.cursor),
        ResolutionFeedbackKind::Failed => ("Failed", theme.colors.erro),
    };
    let on_dismiss = Rc::clone(&actions.on_dismiss_feedback);
    let ghost_hover_bg = theme.colors.papel.alpha(0.10);
    let ghost_hover_fg = theme.colors.papel;

    div()
        .w_full()
        .flex_shrink_0()
        .px(px(10.0))
        .py(px(7.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .rounded(px(6.0))
        .bg(accent.alpha(0.11))
        .border_1()
        .border_color(accent.alpha(0.32))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .overflow_hidden()
                .child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .flex_shrink_0()
                        .rounded(theme.geometry.radius_pill)
                        .bg(accent),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font(cap_font)
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(accent)
                        .child(badge_label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .font(body_font)
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.texto)
                        .child(fb.message.clone()),
                ),
        )
        .child(
            div()
                .id("agent-view-dismiss-feedback")
                .w(px(20.0))
                .h(px(20.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.0))
                .text_size(px(12.0))
                .text_color(theme.colors.apagado)
                .cursor_pointer()
                .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_dismiss(window, cx);
                })
                .child("×"),
        )
}

fn render_inline_approvals_strip(
    theme: &TermothTheme,
    approvals: &[AsksHubAskItem],
    actions: &AgentViewActions,
) -> Option<Div> {
    let resolvable_items: Vec<&AsksHubAskItem> =
        approvals.iter().filter(|item| item.resolvable).collect();
    if resolvable_items.is_empty() {
        return None;
    }

    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let any_escalated = resolvable_items
        .iter()
        .any(|item| is_ask_escalated(item.priority, item.risk_level));
    let header_accent = if any_escalated {
        theme.colors.erro
    } else {
        theme.colors.cursor
    };

    let approve_bg = theme.colors.dobra.alpha(0.78);
    let approve_hover_bg = theme.colors.dobra;
    let approve_border = theme.colors.asa.alpha(0.55);
    let deny_bg = theme.colors.erro.alpha(0.16);
    let deny_hover_bg = theme.colors.erro.alpha(0.28);
    let deny_border = theme.colors.erro.alpha(0.45);
    let subtle_hover_bg = theme.colors.papel.alpha(0.10);
    let subtle_hover_fg = theme.colors.papel;

    let on_open_hub_hdr = Rc::clone(&actions.on_open_asks_hub);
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
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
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
                                .font(cap_font.clone())
                                .text_size(px(10.5))
                                .line_height(px(14.0))
                                .text_color(header_accent)
                                .child("PENDING APPROVALS"),
                        )
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(theme.geometry.radius_compact)
                                .bg(header_accent.alpha(0.15))
                                .border_1()
                                .border_color(header_accent.alpha(0.38))
                                .font(metric_font.clone())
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
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_open_hub_hdr(window, cx);
                        })
                        .child(SharedString::from(format!(
                            "Open in Hub ({})",
                            format_primary_shortcut("J")
                        ))),
                ),
        );

    for item in resolvable_items {
        // Stable unique element identity keyed strictly on source + ask_id (never list index).
        let item_key = format!("{}-{}", source_id_tag(item.source), item.ask_id);
        let escalated = is_ask_escalated(item.priority, item.risk_level);
        let rail_accent = if escalated {
            theme.colors.erro
        } else {
            theme.colors.cursor
        };

        let (prio_label, prio_bg, prio_border, prio_fg) = priority_badge_spec(theme, item.priority);
        let (risk_label, risk_bg, risk_border, risk_fg) = risk_badge_spec(theme, item.risk_level);

        let badge_chip = |text: SharedString, bg: Hsla, border: Hsla, fg: Hsla| {
            div()
                .flex_shrink_0()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(theme.geometry.radius_compact)
                .bg(bg)
                .border_1()
                .border_color(border)
                .font(metric_font.clone())
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(fg)
                .child(text)
        };

        let mut meta_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .overflow_hidden()
            .child(badge_chip(
                SharedString::from(prio_label),
                prio_bg,
                prio_border,
                prio_fg,
            ))
            .child(badge_chip(
                SharedString::from(source_label(item.source)),
                theme.colors.noite,
                chrome_hairline(theme),
                theme.colors.texto,
            ))
            .child(badge_chip(
                SharedString::from(risk_label),
                risk_bg,
                risk_border,
                risk_fg,
            ));

        if let Some(pane_label) = item.pane_label.as_ref() {
            meta_row = meta_row.child(
                div()
                    .flex_shrink_1()
                    .min_w(px(0.0))
                    .truncate()
                    .font(cap_font.clone())
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(theme.colors.apagado)
                    .child(SharedString::from(format!("· {pane_label}"))),
            );
        }

        let mut content = div()
            .flex_1()
            .min_w(px(0.0))
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(meta_row)
            .child(
                div()
                    .w_full()
                    .font(label_font.clone())
                    .text_size(label_size)
                    .line_height(label_lh)
                    .text_color(theme.colors.papel)
                    .child(item.title.clone()),
            );

        if item.expanded {
            let payload_text = if item.expanded_detail.is_empty() {
                "(no payload preview)"
            } else {
                item.expanded_detail.as_ref()
            };
            let truncation = analyze_inspect_payload_truncation(
                payload_text,
                if item.payload_may_be_truncated {
                    MAX_PROTOCOL_TEXT_BYTES
                } else {
                    item.expanded_detail.len()
                },
            );
            let is_truncated = truncation.is_truncated();
            let warn_accent = if escalated {
                theme.colors.erro
            } else {
                theme.colors.cursor
            };

            let mut inspect_box = div()
                .id(SharedString::from(format!(
                    "agent-view-inspect-body-{item_key}"
                )))
                .w_full()
                .flex_shrink_0()
                .max_h(px(156.0))
                .overflow_y_scroll()
                .p(px(8.0))
                .rounded(px(6.0))
                .bg(theme.colors.noite)
                .border_1()
                .border_color(if escalated {
                    theme.colors.erro.alpha(0.32)
                } else if is_truncated {
                    theme.colors.cursor.alpha(0.40)
                } else {
                    chrome_hairline(theme)
                })
                .flex()
                .flex_col()
                .gap(px(4.0));

            if item.sha256_short_prefix.is_some() || is_truncated {
                let mut hdr = div()
                    .w_full()
                    .flex_shrink_0()
                    .pb(px(4.0))
                    .border_b_1()
                    .border_color(chrome_hairline(theme))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .font(cap_font.clone())
                            .text_size(px(10.5))
                            .line_height(px(14.0))
                            .text_color(if is_truncated {
                                warn_accent
                            } else {
                                theme.colors.apagado
                            })
                            .child(if is_truncated {
                                "CAS PAYLOAD · TRUNCATED PREVIEW"
                            } else {
                                "CAS VERIFIED PAYLOAD"
                            }),
                    );
                if let Some(prefix) = item.sha256_short_prefix.as_ref() {
                    hdr = hdr.child(
                        div()
                            .flex_shrink_0()
                            .font(metric_font.clone())
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .text_color(warn_accent)
                            .child(prefix.clone()),
                    );
                }
                inspect_box = inspect_box.child(hdr);
            }

            for line in payload_text.split('\n').take(MAX_INSPECT_LINES) {
                inspect_box = inspect_box.child(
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

            if is_truncated {
                let notice = if truncation.truncated_by_lines {
                    SharedString::from(format!(
                        "Showing {} of {} lines — payload truncated; inspect via `termoth asks list` before approving",
                        truncation.shown_lines, truncation.total_lines
                    ))
                } else {
                    SharedString::from(
                        "Payload truncated at protocol size limit — inspect via `termoth asks list` before approving",
                    )
                };
                inspect_box = inspect_box.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .mt(px(2.0))
                        .px(px(6.0))
                        .py(px(5.0))
                        .rounded(px(4.0))
                        .bg(warn_accent.alpha(0.12))
                        .border_1()
                        .border_color(warn_accent.alpha(0.42))
                        .font(cap_font.clone())
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(warn_accent)
                        .child(notice),
                );
            }

            content = content.child(inspect_box);
        } else if !item.summary_detail.is_empty() {
            content = content.child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .bg(theme.colors.noite)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .truncate()
                    .font(metric_font.clone())
                    .text_size(metric_size)
                    .line_height(metric_lh)
                    .text_color(theme.colors.texto)
                    .child(item.summary_detail.clone()),
            );
        }

        // Fixed-width zero-CLS action row (`72 + 6 + 68 + 6 + 68 = 220px` in-flight match).
        let primary_actions = if item.in_flight {
            div()
                .w(px(220.0))
                .h(px(24.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .bg(theme.colors.noite)
                .border_1()
                .border_color(chrome_hairline(theme))
                .font(cap_font.clone())
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child("Resolving…")
        } else {
            let approve_id = item.ask_id.clone();
            let on_approve = Rc::clone(&actions.on_approve_ask);
            let inspect_id = item.ask_id.clone();
            let on_inspect = Rc::clone(&actions.on_toggle_inspect_ask);
            let deny_id = item.ask_id.clone();
            let on_deny = Rc::clone(&actions.on_deny_ask);

            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "agent-view-approve-btn-{item_key}"
                        )))
                        .w(px(72.0))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .bg(approve_bg)
                        .border_1()
                        .border_color(approve_border)
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.papel)
                        .cursor_pointer()
                        .hover(move |s| s.bg(approve_hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_approve(approve_id.clone(), window, cx);
                        })
                        .child("Approve"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "agent-view-inspect-btn-{item_key}"
                        )))
                        .w(px(68.0))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .bg(if item.expanded {
                            theme.colors.noite
                        } else {
                            theme.colors.grafite
                        })
                        .border_1()
                        .border_color(if item.expanded {
                            theme.colors.asa.alpha(0.55)
                        } else {
                            overlay_hairline(theme)
                        })
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(if item.expanded {
                            theme.colors.papel
                        } else {
                            theme.colors.texto
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(subtle_hover_bg).text_color(subtle_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_inspect(inspect_id.clone(), window, cx);
                        })
                        .child(if item.expanded { "Hide" } else { "Inspect" }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "agent-view-deny-btn-{item_key}"
                        )))
                        .w(px(68.0))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .bg(deny_bg)
                        .border_1()
                        .border_color(deny_border)
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.erro)
                        .cursor_pointer()
                        .hover(move |s| s.bg(deny_hover_bg).text_color(subtle_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_deny(deny_id.clone(), window, cx);
                        })
                        .child("Deny"),
                )
        };

        let mut secondary_actions = div().flex().flex_row().items_center().gap(px(6.0));
        if let Some(pane_id) = item.pane_id {
            let on_jump = Rc::clone(&actions.on_jump_to_pane);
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
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_jump(pane_id, window, cx);
                    })
                    .child("Open pane ↵"),
            );
        }

        content = content.child(
            div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(primary_actions)
                .child(secondary_actions),
        );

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

    Some(strip)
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
                            "{} events",
                            model.timeline.len()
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
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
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

    for (fallback_idx, item) in model.timeline.iter().enumerate() {
        let rail_color = timeline_rail_color(theme, item);
        let row_key = if item.event_id.is_empty() {
            format!("anon-{}-{fallback_idx}", item.timestamp_ms)
        } else {
            item.event_id.clone()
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
                    .flex_shrink_0()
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
                    .child(item.kind.clone()),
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
            right_meta = right_meta.child(
                div()
                    .id(SharedString::from(format!(
                        "agent-view-timeline-jump-{row_key}"
                    )))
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
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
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
            let mut detail_box = div()
                .id(SharedString::from(format!(
                    "agent-view-timeline-detail-{row_key}"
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
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                });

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

            row_body = row_body.child(detail_box);
        }

        // Flat `2px` left vertical rail (editorial stream separation, zero heavy boxed cards).
        let mut row = div()
            .id(SharedString::from(format!(
                "agent-view-timeline-row-{row_key}"
            )))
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
            row = row
                .cursor_pointer()
                .hover(move |s| s.bg(row_hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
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
    let input_enabled = has_target && model.daemon_connected;
    let ghost_hover_bg = theme.colors.papel.alpha(0.08);
    let ghost_hover_fg = theme.colors.papel;
    let send_hover_bg = theme.colors.dobra;

    let target_chip = match model.composer_target_label.as_ref() {
        Some(label) => div()
            .max_w(px(136.0))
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

    let placeholder: SharedString = if !model.daemon_connected {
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
        input_box = input_box.on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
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

    if model.composer_can_send {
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
                on_send(window, cx);
            });
    } else {
        send_btn = send_btn
            .bg(theme.colors.noite)
            .border_color(chrome_hairline(theme))
            .text_color(theme.colors.apagado.alpha(0.55))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            });
    }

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
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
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
                .font(cap_font)
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.texto)
                .cursor_pointer()
                .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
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

    bar
}

/// Renders the Page 2 **Agent View** surface inside the main workspace region (sharing Termoth's
/// `40px` command header, `244px` collapsible sidebar, and `26px` status footer with zero
/// duplicate chrome).
#[must_use]
pub fn render_agent_view(
    theme: &TermothTheme,
    model: &AgentViewModel,
    content_size: Size<Pixels>,
    roster_scroll_handle: &ScrollHandle,
    stream_scroll_handle: &ScrollHandle,
    actions: &AgentViewActions,
) -> AnyElement {
    let content_w = f32::from(content_size.width);
    let content_h = f32::from(content_size.height);
    let is_wide = !content_w.is_finite() || content_w >= AGENT_VIEW_WIDE_BREAKPOINT_PX;
    let stacked_roster_h = if content_h.is_finite() {
        ((content_h - 84.0) * 0.36).clamp(84.0, 168.0)
    } else {
        136.0
    };

    let context_bar = render_context_bar(theme, model, content_w, actions);
    let roster_col = render_roster_column(
        theme,
        model,
        is_wide,
        stacked_roster_h,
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

    if let Some(fb) = model.feedback.as_ref() {
        stream_inner = stream_inner.child(render_feedback_banner(theme, fb, actions));
    }

    if let Some(approvals_strip) =
        render_inline_approvals_strip(theme, &model.inline_approvals, actions)
    {
        stream_inner = stream_inner.child(approvals_strip);
    }

    stream_inner = stream_inner.child(render_timeline_section(theme, model, actions));

    let stream_col = div()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .bg(theme.colors.noite)
        .child(stream_inner);

    let body = if is_wide {
        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(roster_col)
            .child(stream_col)
    } else {
        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(roster_col)
            .child(stream_col)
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
        .child(composer)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use termoth_protocol::{ApprovalId, ApprovalRiskLevel, PendingAskSource};

    use super::*;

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
    fn composer_paste_sanitization_strips_controls_escapes_and_clamps_utf8_boundary() {
        let hostile = "\x1b[31mecho hi\x1b[0m\r\n\nrm -rf /tmp/x\x00\u{202E}\u{2066}\u{009B}2J\x1b]0;spoof\x07\tdone\u{2028}tail";
        let cleaned = sanitize_composer_input(hostile, MAX_COMPOSER_DRAFT_BYTES);

        assert_eq!(cleaned, "echo hi rm -rf /tmp/x done tail");
        assert!(!cleaned.contains('\r'));
        assert!(!cleaned.contains('\n'));
        assert!(!cleaned.contains('\x1b'));
        assert!(!cleaned.contains('\0'));
        assert!(!cleaned.chars().any(is_disallowed_ui_char));
        assert!(!cleaned.chars().any(is_unsafe_invisible_or_control));

        // Multibyte UTF-8 clamping stops cleanly at a valid char boundary <= MAX_COMPOSER_DRAFT_BYTES.
        let mut draft = "a".repeat(MAX_COMPOSER_DRAFT_BYTES - 2);
        let appended_4byte = append_composer_input(&mut draft, "\u{1f600}");
        assert!(!appended_4byte);
        assert_eq!(draft.len(), MAX_COMPOSER_DRAFT_BYTES - 2);

        let oversized_multibyte = "\u{1f600}".repeat(MAX_COMPOSER_DRAFT_BYTES);
        let clamped = sanitize_composer_input(&oversized_multibyte, MAX_COMPOSER_DRAFT_BYTES);
        assert!(clamped.len() <= MAX_COMPOSER_DRAFT_BYTES);
        assert_eq!(clamped.len() % 4, 0);
        assert_eq!(clamped.len(), MAX_COMPOSER_DRAFT_BYTES);

        let odd_cap_clamped = sanitize_composer_input(&oversized_multibyte, 7);
        assert_eq!(odd_cap_clamped.len(), 4);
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
            last_used_at_ms: 42,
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
            total_pending_asks: 1,
            blocking_asks_count: 1,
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
                summary_detail: SharedString::from(format!("ask-summary-{canary}")),
                expanded_detail: SharedString::from(format!("ask-expanded-{canary}")),
                payload_may_be_truncated: false,
                sha256_short_prefix: Some(SharedString::from("sha256: abcd1234…")),
                resolvable: true,
                in_flight: false,
                selected: false,
                expanded: true,
            }],
            feedback: Some(AsksHubFeedback {
                kind: ResolutionFeedbackKind::Applied,
                message: SharedString::from(format!("fb-{canary}")),
            }),
            timeline: vec![timeline_item.clone()],
            composer_target_pane: Some(PaneId(7)),
            composer_target_label: Some(SharedString::from(format!("target-{canary}"))),
            composer_draft: SharedString::from(format!("draft-{canary}")),
            composer_focused: true,
            composer_can_send: true,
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
