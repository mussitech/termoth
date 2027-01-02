use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Pixels, ScrollHandle, SharedString, Size, Stateful,
    StatefulInteractiveElement, Styled, div, ease_out_quint, prelude::FluentBuilder, px,
};
use termoth_protocol::{
    ApprovalLevel, ApprovalRiskLevel, MAX_PROTOCOL_TEXT_BYTES, PaneId, PendingAskPriority,
    PendingAskSource, PendingAskSummary, encode_sha256_hex,
};
use termoth_ui::{TermothTheme, mono_font};

use crate::chrome::ask_decision::{
    BAR_HEAD_PX, OPEN_REASON_LINES, render_decision_bar, render_exact_state,
    render_preview_with_notice, render_reason,
};
use crate::chrome::card_preview::{is_plan_title, is_question_title, render_exact_preview};
use crate::chrome::exact_command::{render_exact_command_block, short_window};
use crate::chrome::steady_press::steady_press;
use crate::chrome::tool_input::{Opened, ToolInput};
use crate::chrome::{
    UiAction, UiCallback, caption_font, chrome_hairline, format_primary_shortcut, keycap_badge,
    mono_metric_font, overlay_hairline, srgb, ui_body_font, ui_label_font,
};
use crate::control_plane_state::{ResolutionFeedbackKind, is_ask_resolvable};
use crate::exact_view::{ExactContent, ExactSurface};

/// Short lowercase hex prefix length displayed for CAS SHA-256 payload digests (`sha256: abcd1234…`).
const SHA256_SHORT_PREFIX_HEX_CHARS: usize = 8;

/// Maximum lines rendered in the expanded redacted inspection block to keep layout bounded.
pub const MAX_INSPECT_LINES: usize = 512;

/// Minimum byte length at which a UTF-8 string truncated via `floor_char_boundary(MAX_PROTOCOL_TEXT_BYTES)`
/// may have dropped up to 3 trailing bytes of a 4-byte UTF-8 scalar (`8192 - 3 = 8189`).
pub const PAYLOAD_TRUNCATION_BYTE_THRESHOLD: usize = MAX_PROTOCOL_TEXT_BYTES.saturating_sub(3);

/// Truncation classification for the expanded CAS payload preview in the Pending Asks Hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InspectPayloadTruncation {
    pub shown_lines: usize,
    pub total_lines: usize,
    pub truncated_by_lines: bool,
    pub payload_may_be_truncated: bool,
}

impl InspectPayloadTruncation {
    /// Returns `true` when either the line cap or the protocol text byte cap truncated the preview.
    #[must_use]
    pub const fn is_truncated(self) -> bool {
        self.truncated_by_lines || self.payload_may_be_truncated
    }
}

/// Evaluates whether an expanded inspect payload exceeds [`MAX_INSPECT_LINES`] or reached the
/// [`PAYLOAD_TRUNCATION_BYTE_THRESHOLD`] wire/client UTF-8 truncation window so the UI warns
/// before approval.
#[must_use]
pub fn analyze_inspect_payload_truncation(
    payload_text: &str,
    detail_byte_len: usize,
) -> InspectPayloadTruncation {
    let total_lines = payload_text.split('\n').count();
    let truncated_by_lines = total_lines > MAX_INSPECT_LINES;
    let shown_lines = total_lines.min(MAX_INSPECT_LINES);
    let payload_may_be_truncated = detail_byte_len >= PAYLOAD_TRUNCATION_BYTE_THRESHOLD;
    InspectPayloadTruncation {
        shown_lines,
        total_lines,
        truncated_by_lines,
        payload_may_be_truncated,
    }
}

/// Returns `true` when an ask should escalate its card accent from warm gold (`cursor`) to coral
/// red (`erro`), triggered by either `P0Critical` priority or `Critical` risk classification.
#[must_use]
pub const fn is_ask_escalated(priority: PendingAskPriority, risk_level: ApprovalRiskLevel) -> bool {
    matches!(priority, PendingAskPriority::P0Critical)
        || matches!(risk_level, ApprovalRiskLevel::Critical)
}

/// Returns `true` when `ask` is CAS-resolvable (P0/P1 `HookApproval` with `approval_id` and
/// non-zero 32-byte `payload_sha256`) and does not already have a resolution RPC in flight.
#[must_use]
pub fn can_resolve_ask(ask: &PendingAskSummary, in_flight: bool) -> bool {
    !in_flight && is_ask_resolvable(ask)
}

/// Formats a non-zero 32-byte SHA-256 digest as a compact redacted-safe verification prefix
/// (`"sha256: <8-hex>…"`) using [`encode_sha256_hex`].
///
/// Returns `None` when `digest` is absent or all zeroes so unverified digests never render as
/// valid CAS commitments.
#[must_use]
pub fn format_sha256_short_prefix(digest: Option<[u8; 32]>) -> Option<String> {
    let bytes = digest?;
    if bytes == [0u8; 32] {
        return None;
    }
    let hex = encode_sha256_hex(&bytes);
    let prefix = hex.get(..SHA256_SHORT_PREFIX_HEX_CHARS)?;
    Some(format!("sha256: {prefix}…"))
}

/// Sanitized feedback banner rendered at the top of the Pending Asks Hub after a CAS resolution.
#[derive(Clone, PartialEq, Eq)]
pub struct AsksHubFeedback {
    pub kind: ResolutionFeedbackKind,
    pub message: SharedString,
}

impl fmt::Debug for AsksHubFeedback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsksHubFeedback")
            .field("kind", &self.kind)
            .field("message_len", &self.message.len())
            .finish()
    }
}

/// Pre-sanitized display row for a single pending ask inside the Pending Asks Hub.
///
/// Free-text fields are omitted from [`fmt::Debug`] (printing byte lengths only) so structured
/// logs never leak command previews, titles, or details.
#[derive(Clone, PartialEq, Eq)]
pub struct AsksHubAskItem {
    pub ask_id: String,
    pub priority: PendingAskPriority,
    pub source: PendingAskSource,
    pub risk_level: ApprovalRiskLevel,
    pub pane_id: Option<PaneId>,
    pub pane_label: Option<SharedString>,
    pub title: SharedString,
    /// Why a hook approval needs one; empty when not known.
    pub reason: SharedString,
    pub summary_detail: SharedString,
    pub expanded_detail: SharedString,
    pub payload_may_be_truncated: bool,
    pub sha256_short_prefix: Option<SharedString>,
    pub resolvable: bool,
    pub in_flight: bool,
    pub selected: bool,
    pub expanded: bool,
    /// The exact command of the expanded card; `None` until it is the one requested.
    pub exact: Option<ExactContent>,
    /// Set for a question between agents.
    pub question: Option<AgentQuestion>,
}

/// Who asks whom in a question between agents, and for how long it has waited.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentQuestion {
    pub asker: SharedString,
    pub asked: SharedString,
    /// `None` when the asked session is not in the peer list.
    pub asked_open: Option<bool>,
    /// Short age such as `5m`; `None` when the question has no time.
    pub age: Option<SharedString>,
}

impl fmt::Debug for AgentQuestion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentQuestion")
            .field("asker_len", &self.asker.len())
            .field("asked_len", &self.asked.len())
            .field("asked_open", &self.asked_open)
            .field("age", &self.age)
            .finish()
    }
}

/// Short age of `then_ms` seen from `now_ms` (`now`, `5m`, `3h`, `2d`); `None` when unknown.
#[must_use]
pub fn format_age(now_ms: u64, then_ms: u64) -> Option<String> {
    if then_ms == 0 {
        return None;
    }
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    Some(match secs {
        0..60 => "now".to_owned(),
        60..3600 => format!("{}m", secs / 60),
        3600..86_400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    })
}

/// Heading of the group a source belongs to. The app's ask order keeps each group contiguous.
const fn ask_group_label(source: PendingAskSource) -> &'static str {
    match source {
        PendingAskSource::HookApproval | PendingAskSource::SystemAlert => "APPROVALS",
        PendingAskSource::MthopMessage => "BETWEEN AGENTS · nothing to approve",
        PendingAskSource::DecisionFile => "DECISIONS",
    }
}

/// Position of the ask at `index` among the hub list children, counting the group headings.
#[must_use]
pub fn ask_list_child_index(asks: &[PendingAskSummary], index: usize) -> usize {
    let mut last = None;
    let headings = asks
        .iter()
        .take(index.saturating_add(1))
        .filter(|ask| {
            let label = ask_group_label(ask.source);
            last.replace(label) != Some(label)
        })
        .count();
    index.saturating_add(headings)
}

/// The shortcut line, naming only the keys that act on the selected ask.
fn footer_legend_text(model: &AsksHubModel) -> String {
    if model.deny_reason_editing {
        return "↵ send deny · Esc cancel".to_owned();
    }
    if model.keys_held {
        return "Deny reason closed. Click the ask you want, or move with ↑↓ · Esc close"
            .to_owned();
    }
    let mut keys = Vec::new();
    if !model.items.is_empty() {
        keys.push("↑↓ navigate");
    }
    let selected = model.items.iter().find(|item| item.selected);
    if let Some(item) = selected {
        let decidable = item.resolvable && !item.in_flight;
        if decidable {
            keys.push("s approve");
        }
        keys.push("v inspect");
        if decidable {
            keys.push("n deny");
        }
        if item.pane_id.is_some() {
            keys.push("↵ jump to pane");
        }
    }
    let dismiss = &model.dismiss;
    if dismiss.offered && dismiss.running.is_empty() {
        let on_question =
            selected.is_some_and(|item| item.source == PendingAskSource::MthopMessage);
        if on_question {
            keys.push("x dismiss");
        }
        if dismiss.old && (on_question || selected.is_none()) {
            keys.push("o dismiss old");
        }
    }
    keys.push("Esc close");
    keys.join(" · ")
}

impl fmt::Debug for AsksHubAskItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsksHubAskItem")
            .field("ask_id_len", &self.ask_id.len())
            .field("priority", &self.priority)
            .field("source", &self.source)
            .field("risk_level", &self.risk_level)
            .field("pane_id", &self.pane_id)
            .field("payload_may_be_truncated", &self.payload_may_be_truncated)
            .field("has_sha256_prefix", &self.sha256_short_prefix.is_some())
            .field("resolvable", &self.resolvable)
            .field("in_flight", &self.in_flight)
            .field("selected", &self.selected)
            .field("expanded", &self.expanded)
            .field("exact", &self.exact)
            .finish()
    }
}

/// What the hub shows about dismissing questions between agents. Nothing of it applies to any
/// other ask.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DismissView {
    /// `mthop` can close questions.
    pub offered: bool,
    /// The ids of the request running.
    pub running: BTreeSet<String>,
    /// Some question is older than a day, and dismissing is offered.
    pub old: bool,
    /// What runs, or what to do before questions can be dismissed.
    pub status: Option<SharedString>,
    /// Why each question of the last request stays, by id.
    pub notes: BTreeMap<String, SharedString>,
    /// How the last request ended.
    pub summary: Option<AsksHubFeedback>,
}

impl fmt::Debug for DismissView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DismissView")
            .field("offered", &self.offered)
            .field("running_len", &self.running.len())
            .field("notes_len", &self.notes.len())
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

/// Complete sanitized snapshot passed into [`render_asks_hub`].
#[derive(Clone, PartialEq, Eq)]
pub struct AsksHubModel {
    /// The approval level the daemon confirmed.
    pub level: Option<ApprovalLevel>,
    pub open_generation: u64,
    pub total_count: usize,
    pub blocking_count: usize,
    pub items: Vec<AsksHubAskItem>,
    pub feedback: Option<AsksHubFeedback>,
    pub deny_reason_editing: bool,
    pub deny_reason_draft: SharedString,
    /// The deny field closed under the person, and the one-letter shortcuts wait.
    pub keys_held: bool,
    pub dismiss: DismissView,
}

impl fmt::Debug for AsksHubModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsksHubModel")
            .field("open_generation", &self.open_generation)
            .field("total_count", &self.total_count)
            .field("blocking_count", &self.blocking_count)
            .field("items_count", &self.items.len())
            .field("feedback", &self.feedback)
            .field("deny_reason_editing", &self.deny_reason_editing)
            .field("deny_reason_draft_len", &self.deny_reason_draft.len())
            .finish()
    }
}

/// Interactive callbacks wired from the Pending Asks Hub back into `WorkspaceView`.
pub struct AsksHubActions {
    pub on_dismiss: UiAction,
    pub on_refresh: UiAction,
    pub on_dismiss_feedback: UiAction,
    pub on_select_ask: UiCallback<String>,
    pub on_approve: UiCallback<String>,
    pub on_deny: UiCallback<String>,
    pub on_toggle_inspect: UiCallback<String>,
    pub on_jump_to_pane: UiCallback<PaneId>,
    pub on_begin_deny_reason: UiCallback<String>,
    pub on_cancel_deny_reason: UiAction,
    pub on_dismiss_question: UiCallback<String>,
    pub on_dismiss_old_questions: UiAction,
    pub on_dismiss_dismiss_report: UiAction,
    /// The level named in the header opens where it is chosen.
    pub on_open_level: UiAction,
}

impl fmt::Debug for AsksHubActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsksHubActions").finish_non_exhaustive()
    }
}

pub(crate) fn priority_badge_spec(
    theme: &TermothTheme,
    priority: PendingAskPriority,
) -> (&'static str, Hsla, Hsla, Hsla) {
    match priority {
        PendingAskPriority::P0Critical => (
            "P0",
            theme.colors.erro.alpha(0.18),
            theme.colors.erro.alpha(0.45),
            theme.colors.erro,
        ),
        PendingAskPriority::P1Approval => (
            "P1",
            theme.colors.cursor.alpha(0.16),
            theme.colors.cursor.alpha(0.40),
            theme.colors.cursor,
        ),
        PendingAskPriority::P2Reply => (
            "P2",
            srgb(0x1a, 0x27, 0x26),
            srgb(0x2c, 0x45, 0x43),
            srgb(0x5b, 0xa8, 0xa0),
        ),
        PendingAskPriority::P3Decision => (
            "P3",
            theme.colors.noite,
            overlay_hairline(theme),
            theme.colors.apagado,
        ),
    }
}

pub(crate) const fn source_label(source: PendingAskSource) -> &'static str {
    match source {
        PendingAskSource::HookApproval => "hook",
        PendingAskSource::MthopMessage => "mthop (read-only)",
        PendingAskSource::DecisionFile => "decision file",
        PendingAskSource::SystemAlert => "system",
    }
}

pub(crate) const fn source_id_tag(source: PendingAskSource) -> &'static str {
    match source {
        PendingAskSource::HookApproval => "hook",
        PendingAskSource::MthopMessage => "mthop",
        PendingAskSource::DecisionFile => "decision",
        PendingAskSource::SystemAlert => "system",
    }
}

pub(crate) fn risk_badge_spec(
    theme: &TermothTheme,
    risk: ApprovalRiskLevel,
) -> (&'static str, Hsla, Hsla, Hsla) {
    match risk {
        ApprovalRiskLevel::Critical => (
            "Critical",
            theme.colors.erro.alpha(0.16),
            theme.colors.erro.alpha(0.42),
            theme.colors.erro,
        ),
        ApprovalRiskLevel::Elevated => (
            "Elevated",
            theme.colors.cursor.alpha(0.14),
            theme.colors.cursor.alpha(0.36),
            theme.colors.cursor,
        ),
        ApprovalRiskLevel::Normal => (
            "Normal",
            theme.colors.noite,
            chrome_hairline(theme),
            theme.colors.apagado,
        ),
    }
}

const fn read_only_hint(source: PendingAskSource) -> Option<&'static str> {
    match source {
        PendingAskSource::MthopMessage => None,
        PendingAskSource::DecisionFile => Some("Read-only · Decision file"),
        PendingAskSource::HookApproval | PendingAskSource::SystemAlert => Some("Read-only"),
    }
}

/// Stable unique element key derived strictly from `source` + `ask_id` (never list index) so
/// live ask reorder/insertion can never retarget a GPUI click handler to another ask.
pub(crate) fn ask_item_key(item: &AsksHubAskItem) -> String {
    format!("{}-{}", source_id_tag(item.source), item.ask_id)
}

/// Shared resolution feedback banner reused by both the Pending Asks Hub and Page 2 Agent View.
///
/// Callers supply a unique `id_prefix` (`"asks-hub"` vs `"agent-view"`) and outer border/padding
/// styling so both surfaces share one source of truth with disjoint GPUI element IDs. The message
/// is cut to one line unless `wrap` is set.
pub(crate) fn render_feedback_banner(
    theme: &TermothTheme,
    feedback: &AsksHubFeedback,
    id_prefix: &str,
    wrap: bool,
    on_dismiss: UiAction,
) -> Div {
    let (body_font, _, _) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (badge_label, accent) = match feedback.kind {
        ResolutionFeedbackKind::Applied => ("Applied", theme.colors.luz),
        ResolutionFeedbackKind::NotApplied => ("Not applied", theme.colors.cursor),
        ResolutionFeedbackKind::Failed => ("Failed", theme.colors.erro),
    };
    let ghost_hover_bg = theme.colors.papel.alpha(0.10);
    let ghost_hover_fg = theme.colors.papel;

    div()
        .w_full()
        .py(px(7.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .bg(accent.alpha(0.11))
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
                        .when(!wrap, |message| message.truncate())
                        .font(body_font)
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.texto)
                        .child(feedback.message.clone()),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-dismiss-feedback")))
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

/// Secondary text of an ask card. `apagado` is below 4.5:1 on the selected card's fill.
fn meta_ink(theme: &TermothTheme, selected: bool) -> Hsla {
    if selected {
        theme.colors.texto
    } else {
        theme.colors.apagado
    }
}

/// Small bordered label; callers may override its padding and text size.
pub(crate) fn badge_chip(
    theme: &TermothTheme,
    text: SharedString,
    bg: Hsla,
    border: Hsla,
    fg: Hsla,
) -> Div {
    let (metric_font, _, _) = mono_metric_font(theme);
    div()
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(theme.geometry.radius_compact)
        .bg(bg)
        .border_1()
        .border_color(border)
        .font(metric_font)
        .text_size(px(10.5))
        .line_height(px(14.0))
        .text_color(fg)
        .child(text)
}

/// Shared ask metadata badge row (priority, source, risk, optional truncation indicator, and pane
/// label) reused by both Pending Asks Hub and Page 2 Agent View.
/// `compact` leaves the source and the pane out, for a narrow card that is not open.
pub(crate) fn render_ask_meta_badges(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    compact: bool,
) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (prio_label, prio_bg, prio_border, prio_fg) = priority_badge_spec(theme, item.priority);
    let (risk_label, risk_bg, risk_border, risk_fg) = risk_badge_spec(theme, item.risk_level);

    let mut meta_row = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .overflow_hidden()
        .child(badge_chip(
            theme,
            SharedString::from(prio_label),
            prio_bg,
            prio_border,
            prio_fg,
        ))
        .children((!compact).then(|| {
            badge_chip(
                theme,
                SharedString::from(source_label(item.source)),
                theme.colors.noite,
                chrome_hairline(theme),
                theme.colors.texto,
            )
        }))
        .child(badge_chip(
            theme,
            SharedString::from(risk_label),
            risk_bg,
            risk_border,
            risk_fg,
        ));

    if item.payload_may_be_truncated {
        let escalated = is_ask_escalated(item.priority, item.risk_level);
        let warn_accent = if escalated {
            theme.colors.erro
        } else {
            theme.colors.cursor
        };
        meta_row = meta_row.child(badge_chip(
            theme,
            SharedString::from("truncated"),
            warn_accent.alpha(0.14),
            warn_accent.alpha(0.38),
            warn_accent,
        ));
    }

    if let Some(pane_label) = item.pane_label.as_ref().filter(|_| !compact) {
        meta_row = meta_row.child(
            div()
                .flex_shrink_1()
                .min_w(px(0.0))
                .truncate()
                .font(cap_font)
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(meta_ink(theme, item.selected))
                .child(SharedString::from(format!("· {pane_label}"))),
        );
    }

    meta_row
}

/// `5m ago · waiting for X, which is closed`.
fn question_status_line(question: &AgentQuestion) -> String {
    let state = match question.asked_open {
        Some(true) => ", which is open",
        Some(false) => ", which is closed",
        None => "",
    };
    let waiting = format!("waiting for {}{state}", question.asked);
    match question.age.as_deref() {
        Some("now") => format!("just now · {waiting}"),
        Some(age) => format!("{age} ago · {waiting}"),
        None => waiting,
    }
}

/// The box of a collapsed card's preview.
pub(crate) fn ask_preview_box(theme: &TermothTheme) -> Div {
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    div()
        .w_full()
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(5.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(chrome_hairline(theme))
        .overflow_hidden()
        .font(metric_font)
        .text_size(metric_size)
        .line_height(metric_lh)
        .text_color(theme.colors.texto)
}

/// Shared collapsed redacted summary box for an ask card, cut after `lines` lines.
pub(crate) fn render_ask_summary_preview(
    theme: &TermothTheme,
    summary_detail: &SharedString,
    lines: usize,
) -> Div {
    ask_preview_box(theme).child(if lines > 1 {
        div()
            .w_full()
            .text_ellipsis()
            .line_clamp(lines)
            .child(summary_detail.clone())
    } else {
        div().w_full().truncate().child(summary_detail.clone())
    })
}

/// The height of an opened payload in Pending Asks, at least.
const INSPECT_PX: f32 = 164.0;
/// What the Pending Asks modal holds around an opened payload.
const KEPT_AROUND_TEXT_PX: f32 = 360.0;
/// Under the payload of a card that fills the list in a short window.
const FILLED_CARD_PB_PX: f32 = 6.0;
/// That padding and the card's border, with no padding of the list.
const UNDER_FILLED_TEXT_PX: f32 = FILLED_CARD_PB_PX + 1.0;

/// Whether the redacted text is all there is to read, as of a plan.
fn text_only(item: &AsksHubAskItem) -> bool {
    !item.resolvable
        || matches!(
            item.exact,
            Some(ExactContent::Unavailable | ExactContent::Failed)
        )
}

/// The expanded body of a card: the exact command of an approval above the redacted payload.
pub(crate) fn render_ask_expanded(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    id_prefix: &str,
    max_h_px: f32,
    list: &ScrollHandle,
) -> Div {
    let mut body = div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(6.0));
    if item.resolvable {
        let id = format!("{id_prefix}-exact-{}", ask_item_key(item));
        body = body.child(render_exact_command_block(
            theme,
            item.exact.as_ref().unwrap_or(&ExactContent::Loading),
            if id_prefix == "asks-hub" {
                ExactSurface::AsksHub
            } else {
                ExactSurface::AgentView
            },
            id.into(),
            list,
        ));
    }
    let input = render_cas_inspect_box(theme, item, id_prefix, max_h_px);
    body.child(if fills_short_window(id_prefix, item) {
        input.fill_short_window(list.clone(), UNDER_FILLED_TEXT_PX)
    } else {
        input
    })
}

/// Whether, in a short window, an opened card gives its payload the whole list: in Pending Asks,
/// where Approve stays in view whatever the list shows, and with no command to read instead.
fn fills_short_window(id_prefix: &str, item: &AsksHubAskItem) -> bool {
    id_prefix == "asks-hub" && item.resolvable && text_only(item)
}

/// Shared expanded CAS payload inspection box with SHA-256 verification header, bounded
/// `MAX_INSPECT_LINES` (`512`) line rendering, and explicit truncation warning footer.
pub(crate) fn render_cas_inspect_box(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    id_prefix: &str,
    max_h_px: f32,
) -> ToolInput {
    let (cap_font, _, _) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let item_key = ask_item_key(item);
    let escalated = is_ask_escalated(item.priority, item.risk_level);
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
            "{id_prefix}-inspect-body-{item_key}"
        )))
        .w_full()
        .flex_shrink_0()
        .max_h(px(max_h_px))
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
        let mut header_row = div()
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
                    .min_w(px(0.0))
                    .truncate()
                    .font(cap_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(14.0))
                    .text_color(if is_truncated {
                        warn_accent
                    } else {
                        theme.colors.apagado
                    })
                    .child(if is_truncated {
                        if item.resolvable {
                            "CAS PAYLOAD · TRUNCATED PREVIEW"
                        } else {
                            "PAYLOAD · TRUNCATED PREVIEW"
                        }
                    } else {
                        "CAS VERIFIED PAYLOAD"
                    }),
            );
        if let Some(prefix) = item.sha256_short_prefix.as_ref() {
            header_row = header_row.child(
                div()
                    .flex_shrink_0()
                    .font(metric_font.clone())
                    .text_size(px(11.0))
                    .line_height(px(14.0))
                    .text_color(warn_accent)
                    .child(prefix.clone()),
            );
        }
        inspect_box = inspect_box.child(header_row);
    }

    let foot = is_truncated.then(|| {
        let truncation_notice = match (truncation.truncated_by_lines, item.resolvable) {
            (true, true) => SharedString::from(format!(
                "Showing {} of {} lines — payload truncated; inspect via `termoth asks list` before approving",
                truncation.shown_lines, truncation.total_lines
            )),
            (true, false) => SharedString::from(format!(
                "Showing {} of {} lines — payload truncated",
                truncation.shown_lines, truncation.total_lines
            )),
            (false, true) => SharedString::from(
                "Payload truncated at protocol size limit — inspect via `termoth asks list` before approving",
            ),
            (false, false) => SharedString::from("Payload truncated at protocol size limit"),
        };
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
            .font(cap_font)
            .text_size(px(11.0))
            .line_height(px(15.0))
            .text_color(warn_accent)
            .child(truncation_notice)
    });

    // A command stays as it was sent: fields are only for an approval without an exact one.
    let opened = Opened {
        text: SharedString::from(payload_text.to_owned()),
        structured: item.source == PendingAskSource::HookApproval
            && !matches!(item.exact, Some(ExactContent::Ready(_))),
        whole: !is_truncated,
        plan_tool: is_plan_title(&item.title),
    };
    ToolInput::new(
        theme,
        SharedString::from(format!("{id_prefix}-input-{item_key}")),
        opened,
        inspect_box,
        foot,
        max_h_px,
    )
}

/// Shared zero-CLS CAS action button cluster (`Resolving…` vs `Approve`/`Inspect`/`Deny`, or
/// read-only hint + `Inspect` for non-resolvable items) keyed strictly on
/// `{id_prefix}-{kind}-{item_key}` so Pending Asks Hub and Agent View element IDs remain disjoint.
pub(crate) fn render_cas_action_buttons(
    theme: &TermothTheme,
    item: &AsksHubAskItem,
    id_prefix: &str,
    compact: bool,
    on_approve: UiCallback<String>,
    on_inspect: UiCallback<String>,
    on_deny: UiCallback<String>,
) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let item_key = ask_item_key(item);

    let approve_bg = theme.colors.dobra.alpha(0.78);
    let approve_hover_bg = theme.colors.dobra;
    let approve_border = theme.colors.asa.alpha(0.55);
    let deny_bg = theme.colors.erro.alpha(0.16);
    let deny_hover_bg = theme.colors.erro.alpha(0.28);
    let deny_border = theme.colors.erro.alpha(0.45);
    let subtle_btn_hover_bg = theme.colors.papel.alpha(0.10);
    let subtle_btn_hover_fg = theme.colors.papel;

    let (approve_w, inspect_w, deny_w, resolving_w) = if compact {
        // `72 + 6 + 68 + 6 + 68 = 220px` exact zero-CLS in-flight width match.
        (72.0, 68.0, 68.0, 220.0)
    } else {
        // `84 + 6 + 76 + 6 + 64 = 236px` exact zero-CLS in-flight width match.
        (84.0, 76.0, 64.0, 236.0)
    };
    let approve_label = if compact { "Approve" } else { "Approve (s)" };
    let inspect_label = match (compact, item.expanded) {
        (true, true) => "Hide",
        (true, false) => "Inspect",
        (false, true) => "Hide (v)",
        (false, false) => "Inspect (v)",
    };
    let deny_label = if compact { "Deny" } else { "Deny (n)" };

    let mut primary_actions = div().flex().flex_row().items_center().gap(px(6.0));

    if item.resolvable {
        if item.in_flight {
            primary_actions = primary_actions.child(
                div()
                    .w(px(resolving_w))
                    .h(px(24.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.0))
                    .bg(theme.colors.noite)
                    .border_1()
                    .border_color(chrome_hairline(theme))
                    .font(cap_font)
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(theme.colors.apagado)
                    .child("Resolving…"),
            );
        } else {
            let approve_id = item.ask_id.clone();
            let inspect_id = item.ask_id.clone();
            let deny_id = item.ask_id.clone();

            primary_actions = primary_actions
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "{id_prefix}-approve-btn-{item_key}"
                        )))
                        .w(px(approve_w))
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
                        .child(steady_press())
                        .child(approve_label),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "{id_prefix}-inspect-btn-{item_key}"
                        )))
                        .w(px(inspect_w))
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
                        .hover(move |s| s.bg(subtle_btn_hover_bg).text_color(subtle_btn_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            if event.click_count() <= 1 {
                                on_inspect(inspect_id.clone(), window, cx);
                            }
                        })
                        .child(inspect_label),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "{id_prefix}-deny-btn-{item_key}"
                        )))
                        .w(px(deny_w))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .bg(deny_bg)
                        .border_1()
                        .border_color(deny_border)
                        .font(cap_font)
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.erro)
                        .cursor_pointer()
                        .hover(move |s| s.bg(deny_hover_bg).text_color(subtle_btn_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_deny(deny_id.clone(), window, cx);
                        })
                        .child(steady_press())
                        .child(deny_label),
                );
        }
    } else {
        // Non-resolvable asks (P2 mthop, P3 decision, or missing/zero digest) NEVER render
        // Approve or Deny controls.
        let inspect_id = item.ask_id.clone();
        primary_actions = primary_actions
            .children(read_only_hint(item.source).map(|hint| {
                div()
                    .flex_shrink_0()
                    .font(cap_font.clone())
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(meta_ink(theme, item.selected))
                    .child(hint)
            }))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "{id_prefix}-inspect-btn-{item_key}"
                    )))
                    .w(px(inspect_w))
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
                    .font(cap_font)
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(if item.expanded {
                        theme.colors.papel
                    } else {
                        theme.colors.texto
                    })
                    .cursor_pointer()
                    .hover(move |s| s.bg(subtle_btn_hover_bg).text_color(subtle_btn_hover_fg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        if event.click_count() <= 1 {
                            on_inspect(inspect_id.clone(), window, cx);
                        }
                    })
                    .child(inspect_label),
            );
    }

    primary_actions
}

/// A small action of a question between agents; without `on_press` it is disabled.
fn dismiss_button(
    theme: &TermothTheme,
    id: SharedString,
    label: &'static str,
    width: f32,
    on_press: Option<UiAction>,
) -> Stateful<Div> {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let button = div()
        .id(id)
        .w(px(width))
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
        // Also when disabled: the press must not select the card under it.
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(label);
    let Some(on_press) = on_press else {
        return button.text_color(theme.colors.apagado);
    };
    let hover_bg = theme.colors.papel.alpha(0.10);
    let hover_fg = theme.colors.papel;
    button
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .child(steady_press())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            if event.click_count() <= 1 {
                on_press(window, cx);
            }
        })
}

/// The heading of the questions between agents, with the action for the old ones and, under it,
/// what runs or what is needed. Its first line keeps one height whether the action is there.
fn question_heading(
    theme: &TermothTheme,
    label: &'static str,
    dismiss: &DismissView,
    on_old: &UiAction,
) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let action = dismiss.old.then(|| {
        let on_press = dismiss.running.is_empty().then(|| Rc::clone(on_old));
        dismiss_button(
            theme,
            "asks-hub-dismiss-old".into(),
            "Dismiss old… (o)",
            118.0,
            on_press,
        )
        .h(px(20.0))
    });
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .w_full()
                .h(px(20.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .font(cap_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child(label),
                )
                .children(action),
        )
        .children(dismiss.status.clone().map(|status| {
            div()
                .w_full()
                .font(cap_font)
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.texto)
                .child(status)
        }))
}

/// Renders the strictly **100% opaque** (`grafite` `#26282a` + `1px` `overlay_hairline` +
/// top-rim specular + ambient `overlay_shadows()`, ZERO backdrop blur) **Pending Asks Hub** modal.
#[must_use]
pub fn render_asks_hub(
    theme: &TermothTheme,
    model: &AsksHubModel,
    viewport_size: Size<Pixels>,
    scroll_handle: &ScrollHandle,
    actions: &AsksHubActions,
) -> AnyElement {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);

    let on_refresh = Rc::clone(&actions.on_refresh);
    let on_dismiss_btn = Rc::clone(&actions.on_dismiss);
    let ghost_hover_bg = theme.colors.papel.alpha(0.10);
    let ghost_hover_fg = theme.colors.papel;

    let questions = model
        .items
        .iter()
        .filter(|item| item.source == PendingAskSource::MthopMessage)
        .count();
    let for_you = model.total_count.saturating_sub(questions);
    let count_text = match (for_you, questions) {
        (0, 0) => SharedString::from("0 pending"),
        (_, 0) => SharedString::from(format!("{for_you} for you")),
        (0, _) => SharedString::from(format!("{questions} between agents")),
        _ => SharedString::from(format!("{for_you} for you · {questions} between agents")),
    };

    let (count_bg, count_border, count_fg) = if model.blocking_count > 0 {
        (
            theme.colors.cursor.alpha(0.14),
            theme.colors.cursor.alpha(0.36),
            theme.colors.papel,
        )
    } else {
        (
            theme.colors.noite,
            overlay_hairline(theme),
            theme.colors.apagado,
        )
    };

    let header = div()
        .w_full()
        .px(theme.geometry.spacing_md)
        .py(px(10.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .border_b_1()
        .border_color(chrome_hairline(theme))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .font(label_font.clone())
                        .text_size(px(14.0))
                        .line_height(px(20.0))
                        .text_color(theme.colors.papel)
                        .child("Pending Asks"),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(theme.geometry.radius_compact)
                        .bg(count_bg)
                        .border_1()
                        .border_color(count_border)
                        .font(metric_font.clone())
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .text_color(count_fg)
                        .child(count_text),
                )
                .children(model.level.map(|level| {
                    let on_open = Rc::clone(&actions.on_open_level);
                    let hover_fg = theme.colors.papel;
                    div()
                        .id("asks-hub-level")
                        .cursor_pointer()
                        .hover(move |s| s.text_color(hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_open(window, cx);
                        })
                        .min_w(px(0.0))
                        .truncate()
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.apagado)
                        .child(level.label())
                })),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("asks-hub-refresh")
                        .w(px(22.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .font(mono_font(FontWeight::NORMAL))
                        .text_size(px(11.0))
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
                        .child("\u{f021}"),
                )
                .child(keycap_badge(theme, format_primary_shortcut("J")))
                .child(
                    div()
                        .id("asks-hub-close")
                        .w(px(22.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .text_color(theme.colors.apagado)
                        .text_size(px(13.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_btn(window, cx);
                        })
                        .child("×"),
                ),
        );

    let short = short_window(f32::from(viewport_size.height))
        && model
            .items
            .iter()
            .any(|item| item.expanded && item.resolvable);
    let vh = f32::from(viewport_size.height);
    // The top keeps clear of the window's own buttons.
    let (above, below) = if short { (36.0, 8.0) } else { (52.0, 36.0) };
    // A payload that is all there is to read takes the window's free height.
    let reading = model
        .items
        .iter()
        .any(|item| item.expanded && text_only(item));
    let max_modal_h = if !vh.is_finite() {
        540.0
    } else if reading {
        (vh - above - below).max(220.0)
    } else {
        (vh - above - below).clamp(220.0, 540.0)
    };
    // The command needs the room; a failure is still said.
    let feedback = model
        .feedback
        .as_ref()
        .filter(|fb| !(short && fb.kind == ResolutionFeedbackKind::Applied));
    let feedback_banner = feedback.map(|fb| {
        render_feedback_banner(
            theme,
            fb,
            "asks-hub",
            false,
            Rc::clone(&actions.on_dismiss_feedback),
        )
        .px(theme.geometry.spacing_md)
        .border_b_1()
    });

    let dismiss_banner = model.dismiss.summary.as_ref().map(|summary| {
        render_feedback_banner(
            theme,
            summary,
            "asks-hub-dismiss",
            // Its reasons are said nowhere else.
            true,
            Rc::clone(&actions.on_dismiss_dismiss_report),
        )
        .px(theme.geometry.spacing_md)
        .border_b_1()
    });

    let filled = short
        && model
            .items
            .iter()
            .any(|item| item.expanded && fills_short_window("asks-hub", item));
    let mut list = div()
        .id("asks-hub-list")
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .p(px(10.0))
        .when(filled, |list| list.pb(px(0.0)))
        .flex()
        .flex_col()
        .gap(px(6.0));

    let mut decision_bar = None;
    if model.items.is_empty() {
        list = list.child(
            div()
                .w_full()
                .py(px(40.0))
                .px(theme.geometry.spacing_lg)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(
                    div()
                        .font(label_font.clone())
                        .text_size(label_size)
                        .line_height(label_lh)
                        .text_color(theme.colors.papel)
                        .child("No pending asks"),
                )
                .child(
                    div()
                        .font(body_font.clone())
                        .text_size(body_size)
                        .line_height(body_lh)
                        .text_color(theme.colors.apagado)
                        .text_center()
                        .child(
                            "Approvals from termoth-hook, mthop replies, and pending decisions appear here.",
                        ),
                ),
        );
    } else {
        let selected_bg = srgb(0x2f, 0x32, 0x35);
        let unselected_hover_bg = srgb(0x2b, 0x2d, 0x30);
        let deny_bg = theme.colors.erro.alpha(0.16);
        let deny_hover_bg = theme.colors.erro.alpha(0.28);
        let deny_border = theme.colors.erro.alpha(0.45);
        let subtle_btn_hover_bg = theme.colors.papel.alpha(0.10);
        let subtle_btn_hover_fg = theme.colors.papel;

        let mut last_group = None;
        for item in &model.items {
            // An expanded approval can outgrow the list, so its buttons stay under it.
            let pinned = item.expanded && item.resolvable;
            let group = ask_group_label(item.source);
            let is_question = item.source == PendingAskSource::MthopMessage;
            let new_group = last_group.replace(group) != Some(group);
            if new_group && is_question {
                list = list.child(question_heading(
                    theme,
                    group,
                    &model.dismiss,
                    &actions.on_dismiss_old_questions,
                ));
            } else if new_group {
                list = list.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .font(cap_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child(group),
                );
            }
            // Stable element identity keyed strictly on source + ask_id (never list index) so
            // live reorder/insertion can never retarget a GPUI click handler to another ask.
            let item_key = ask_item_key(item);
            let escalated = is_ask_escalated(item.priority, item.risk_level);
            let rail_accent = if escalated {
                theme.colors.erro
            } else if matches!(
                item.priority,
                PendingAskPriority::P1Approval | PendingAskPriority::P2Reply
            ) {
                theme.colors.cursor
            } else {
                theme.colors.asa
            };

            let mut card_content = div()
                .flex_1()
                .min_w(px(0.0))
                .p(px(10.0))
                .when(
                    filled && item.expanded && fills_short_window("asks-hub", item),
                    |card| card.pb(px(FILLED_CARD_PB_PX)),
                )
                .flex()
                .flex_col()
                .gap(px(6.0));
            let title = match item.question.as_ref() {
                Some(question) => {
                    SharedString::from(format!("{} asks {}", question.asker, question.asked))
                }
                None => {
                    card_content = card_content.child(render_ask_meta_badges(theme, item, false));
                    item.title.clone()
                }
            };
            card_content = card_content.child(
                div()
                    .w_full()
                    .font(label_font.clone())
                    .text_size(label_size)
                    .line_height(label_lh)
                    .text_color(theme.colors.papel)
                    .child(div().w_full().text_ellipsis().line_clamp(2).child(title)),
            );
            if let Some(question) = item.question.as_ref() {
                card_content = card_content.child(
                    div()
                        .w_full()
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(meta_ink(theme, item.selected))
                        .child(SharedString::from(question_status_line(question))),
                );
            }

            if is_question && let Some(note) = model.dismiss.notes.get(&item.ask_id) {
                card_content = card_content.child(
                    div()
                        .w_full()
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.cursor)
                        .child(div().w_full().line_clamp(2).child(note.clone())),
                );
            }

            if model.level == Some(ApprovalLevel::Full)
                && item.resolvable
                && item.source == PendingAskSource::HookApproval
                && is_question_title(&item.title)
            {
                card_content = card_content.child(
                    div()
                        .w_full()
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.cursor)
                        .child("Only a person answers this, even in Full automation"),
                );
            }

            // Opened, the card holds the whole reason, also when the bar under the list cuts it.
            if !item.reason.is_empty() {
                let lines = if item.expanded { OPEN_REASON_LINES } else { 3 };
                card_content = card_content.child(render_reason(theme, item, lines));
            }

            if item.expanded {
                card_content = card_content.child(render_ask_expanded(
                    theme,
                    item,
                    "asks-hub",
                    if text_only(item) {
                        (max_modal_h - KEPT_AROUND_TEXT_PX).max(INSPECT_PX)
                    } else {
                        INSPECT_PX
                    },
                    scroll_handle,
                ));
            } else if !item.summary_detail.is_empty() {
                let lines = if item.question.is_some() { 3 } else { 1 };
                // The selected card holds the exact command when its text hides part of it.
                let (preview, shown) = match &item.exact {
                    Some(ExactContent::Ready(exact)) => render_exact_preview(theme, exact),
                    _ => (
                        render_ask_summary_preview(theme, &item.summary_detail, lines),
                        item.summary_detail.clone(),
                    ),
                };
                let cut = item.payload_may_be_truncated
                    || matches!(
                        &item.exact,
                        Some(ExactContent::Ready(exact)) if exact.missing_notice().is_some()
                    );
                card_content = card_content.child(if item.resolvable {
                    render_preview_with_notice(theme, preview, shown, cut)
                } else {
                    preview
                });
                card_content = card_content.children(
                    item.exact
                        .as_ref()
                        .map(|content| render_exact_state(theme, content)),
                );
            }

            // Action strip with strictly fixed-width slots for zero CLS across states.
            let mut action_row = div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0));

            let primary_actions = render_cas_action_buttons(
                theme,
                item,
                "asks-hub",
                false,
                Rc::clone(&actions.on_approve),
                Rc::clone(&actions.on_toggle_inspect),
                Rc::clone(&actions.on_deny),
            );

            let mut secondary_actions = div().flex().flex_row().items_center().gap(px(6.0));
            if item.selected && item.resolvable && !item.in_flight && !model.deny_reason_editing {
                let reason_id = item.ask_id.clone();
                let on_begin_reason = Rc::clone(&actions.on_begin_deny_reason);
                secondary_actions = secondary_actions.child(
                    div()
                        .id(SharedString::from(format!(
                            "asks-hub-deny-reason-btn-{item_key}"
                        )))
                        .h(px(24.0))
                        .px(px(7.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .rounded(px(5.0))
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(meta_ink(theme, item.selected))
                        .cursor_pointer()
                        .hover(move |s| s.bg(subtle_btn_hover_bg).text_color(subtle_btn_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            if event.click_count() <= 1 {
                                on_begin_reason(reason_id.clone(), window, cx);
                            }
                        })
                        .child("Deny with reason…"),
                );
            }

            let running = model.dismiss.running.contains(&item.ask_id);
            if is_question && (running || model.dismiss.offered) {
                let id = SharedString::from(format!("asks-hub-dismiss-{item_key}"));
                let label = if running {
                    "Dismissing…"
                } else {
                    "Dismiss (x)"
                };
                // One request at a time.
                let on_press: Option<UiAction> = model.dismiss.running.is_empty().then(|| {
                    let on_dismiss_question = Rc::clone(&actions.on_dismiss_question);
                    let ask_id = item.ask_id.clone();
                    let press: UiAction =
                        Rc::new(move |window, cx| on_dismiss_question(ask_id.clone(), window, cx));
                    press
                });
                secondary_actions = secondary_actions
                    .child(dismiss_button(theme, id, label, 86.0, on_press).h(px(24.0)));
            }

            if let Some(pane_id) = item.pane_id {
                let on_jump = Rc::clone(&actions.on_jump_to_pane);
                secondary_actions = secondary_actions.child(
                    div()
                        .id(SharedString::from(format!("asks-hub-jump-{item_key}")))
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
                        .hover(move |s| s.bg(subtle_btn_hover_bg).text_color(subtle_btn_hover_fg))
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

            action_row = action_row.child(primary_actions).child(secondary_actions);
            let mut deny_input = None;

            // Optional inline deny-reason input only captures keyboard when explicitly activated.
            if item.selected && item.resolvable && !item.in_flight && model.deny_reason_editing {
                let deny_id = item.ask_id.clone();
                let on_deny_with_reason = Rc::clone(&actions.on_deny);
                let on_cancel_reason = Rc::clone(&actions.on_cancel_deny_reason);

                let caret = div()
                    .w(px(1.5))
                    .h(px(12.0))
                    .flex_shrink_0()
                    .rounded(px(1.0))
                    .bg(theme.colors.erro);

                let input_display = if model.deny_reason_draft.is_empty() {
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(3.0))
                        .overflow_hidden()
                        .child(caret)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .font(body_font.clone())
                                .text_size(px(12.0))
                                .line_height(px(16.0))
                                .text_color(theme.colors.apagado)
                                .child("Type deny reason (Enter to send, Esc to cancel)…"),
                        )
                } else {
                    div()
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
                                .font(body_font.clone())
                                .text_size(px(12.0))
                                .line_height(px(16.0))
                                .text_color(theme.colors.papel)
                                .child(model.deny_reason_draft.clone()),
                        )
                        .child(caret.ml(px(1.0)))
                };

                deny_input = Some(
                    div()
                        .w_full()
                        .h(px(BAR_HEAD_PX))
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .h(px(BAR_HEAD_PX))
                                .px(px(8.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .rounded(px(5.0))
                                .bg(theme.colors.noite)
                                .border_1()
                                .border_color(theme.colors.erro.alpha(0.70))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .child(input_display),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "asks-hub-send-deny-btn-{item_key}"
                                )))
                                .w(px(74.0))
                                .h(px(BAR_HEAD_PX))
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
                                .text_color(theme.colors.erro)
                                .cursor_pointer()
                                .hover(move |s| s.bg(deny_hover_bg).text_color(subtle_btn_hover_fg))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_deny_with_reason(deny_id.clone(), window, cx);
                                })
                                .child(steady_press())
                                .child("Send Deny"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "asks-hub-cancel-deny-btn-{item_key}"
                                )))
                                .w(px(24.0))
                                .h(px(BAR_HEAD_PX))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.0))
                                .text_size(px(12.0))
                                .text_color(theme.colors.apagado)
                                .cursor_pointer()
                                .hover(move |s| {
                                    s.bg(subtle_btn_hover_bg).text_color(subtle_btn_hover_fg)
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_cancel_reason(window, cx);
                                })
                                .child("×"),
                        ),
                );
            }

            if pinned {
                decision_bar = Some(render_decision_bar(
                    theme,
                    item,
                    ExactSurface::AsksHub,
                    action_row,
                    deny_input,
                    short,
                ));
            } else {
                card_content = card_content.child(action_row).children(deny_input);
            }

            let select_id = item.ask_id.clone();
            let on_select = Rc::clone(&actions.on_select_ask);
            let mut card = div()
                .id(SharedString::from(format!("asks-hub-card-{item_key}")))
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .overflow_hidden()
                .rounded(theme.geometry.radius_control)
                .border_1()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    cx.stop_propagation();
                    // The first press may have moved another card under the pointer.
                    if event.click_count <= 1 {
                        on_select(select_id.clone(), window, cx);
                    }
                })
                .child(
                    // Fixed-width left rail reserves width at all times (zero CLS).
                    div().w(px(3.0)).flex_shrink_0().bg(if item.selected {
                        rail_accent
                    } else if escalated {
                        theme.colors.erro.alpha(0.55)
                    } else {
                        gpui::transparent_black()
                    }),
                )
                .child(card_content);

            if item.selected {
                card = card.bg(selected_bg).border_color(if escalated {
                    theme.colors.erro.alpha(0.45)
                } else {
                    overlay_hairline(theme)
                });
            } else {
                card = card
                    .bg(theme.colors.carvao)
                    .border_color(if escalated {
                        theme.colors.erro.alpha(0.28)
                    } else {
                        chrome_hairline(theme)
                    })
                    .hover(move |s| s.bg(unselected_hover_bg));
            }

            list = list.child(card);
        }
    }

    let footer_legend = div()
        .w_full()
        .h(px(28.0))
        .flex_shrink_0()
        .px(theme.geometry.spacing_md)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .bg(theme.colors.carvao)
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .font(metric_font)
        .text_size(px(10.5))
        .line_height(px(14.0))
        .text_color(theme.colors.apagado)
        .child(
            div()
                .truncate()
                .child(SharedString::from(footer_legend_text(model))),
        );

    let vw = f32::from(viewport_size.width);
    let card_w = if vw.is_finite() {
        (vw - 32.0).clamp(280.0, 620.0)
    } else {
        620.0
    };
    let mut modal_card = div()
        .id("termoth-asks-hub-card")
        .w(px(card_w))
        .max_w_full()
        .max_h(px(max_modal_h))
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(theme.geometry.radius_overlay)
        .shadow(theme.overlay_shadows())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(header);

    if let Some(banner) = feedback_banner {
        modal_card = modal_card.child(banner);
    }
    if let Some(banner) = dismiss_banner {
        modal_card = modal_card.child(banner);
    }

    let modal_card = modal_card
        .child(list)
        .children(decision_bar)
        .children((!short).then_some(footer_legend));

    let modal_card: AnyElement = if theme.source.reduced_motion {
        modal_card.into_any_element()
    } else {
        modal_card
            .with_animation(
                SharedString::from(format!("asks-hub-enter-{}", model.open_generation)),
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                |el, raw_t| {
                    let t = if raw_t.is_finite() {
                        raw_t.clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    el.mt(px(4.0 * (1.0 - t))).opacity(t)
                },
            )
            .into_any_element()
    };

    let on_dismiss_left = Rc::clone(&actions.on_dismiss);
    let on_dismiss_right = Rc::clone(&actions.on_dismiss);
    div()
        .id("termoth-asks-hub-scrim")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .occlude()
        .pt(px(above))
        .pb(px(below))
        .px(px(16.0))
        .flex()
        .flex_col()
        .items_center()
        .bg(theme.colors.noite.alpha(0.55))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_left(window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_right(window, cx);
        })
        .child(modal_card)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use termoth_protocol::ApprovalId;

    use super::*;

    fn sample_ask(
        priority: PendingAskPriority,
        source: PendingAskSource,
        approval_id: Option<ApprovalId>,
        payload_sha256: Option<[u8; 32]>,
        risk_level: ApprovalRiskLevel,
    ) -> PendingAskSummary {
        PendingAskSummary {
            ask_id: "ask-1".to_owned(),
            priority,
            source,
            pane_id: Some(PaneId(1)),
            approval_id,
            payload_sha256,
            title: "Run command".to_owned(),
            detail: "rm -rf /tmp/demo".to_owned(),
            risk_level,
            created_at_ms: 1,
        }
    }

    #[test]
    fn cas_resolvability_escalation_and_sha256_prefix_invariants() {
        let mut digest = [0u8; 32];
        digest[0] = 0xab;
        digest[1] = 0xcd;
        digest[2] = 0x12;
        digest[3] = 0x34;

        let p0_valid = sample_ask(
            PendingAskPriority::P0Critical,
            PendingAskSource::HookApproval,
            Some(ApprovalId(1)),
            Some(digest),
            ApprovalRiskLevel::Critical,
        );
        let p1_valid = sample_ask(
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(ApprovalId(2)),
            Some(digest),
            ApprovalRiskLevel::Elevated,
        );
        let p1_zero_digest = sample_ask(
            PendingAskPriority::P1Approval,
            PendingAskSource::HookApproval,
            Some(ApprovalId(3)),
            Some([0u8; 32]),
            ApprovalRiskLevel::Elevated,
        );
        let p2_mthop = sample_ask(
            PendingAskPriority::P2Reply,
            PendingAskSource::MthopMessage,
            None,
            None,
            ApprovalRiskLevel::Normal,
        );
        let p3_decision = sample_ask(
            PendingAskPriority::P3Decision,
            PendingAskSource::DecisionFile,
            None,
            None,
            ApprovalRiskLevel::Normal,
        );

        // CAS-resolvable only for P0/P1 HookApproval with valid non-zero digest and not in-flight.
        assert!(can_resolve_ask(&p0_valid, false));
        assert!(!can_resolve_ask(&p0_valid, true));
        assert!(can_resolve_ask(&p1_valid, false));
        assert!(!can_resolve_ask(&p1_zero_digest, false));
        assert!(!can_resolve_ask(&p2_mthop, false));
        assert!(!can_resolve_ask(&p3_decision, false));

        // Accent escalation triggers strictly on P0Critical OR Critical risk level.
        assert!(is_ask_escalated(
            PendingAskPriority::P0Critical,
            ApprovalRiskLevel::Normal
        ));
        assert!(is_ask_escalated(
            PendingAskPriority::P1Approval,
            ApprovalRiskLevel::Critical
        ));
        assert!(!is_ask_escalated(
            PendingAskPriority::P1Approval,
            ApprovalRiskLevel::Elevated
        ));
        assert!(!is_ask_escalated(
            PendingAskPriority::P2Reply,
            ApprovalRiskLevel::Normal
        ));

        // SHA-256 verification prefix rejects absent or all-zero digests.
        assert_eq!(
            format_sha256_short_prefix(Some(digest)).as_deref(),
            Some("sha256: abcd1234…")
        );
        assert_eq!(format_sha256_short_prefix(Some([0u8; 32])), None);
        assert_eq!(format_sha256_short_prefix(None), None);

        // Debug representations must never leak raw ask text or deny-reason drafts.
        let secret = concat!("ghp", "_", "0123456789abcdefghij", "0123456789abcdef");
        let model = AsksHubModel {
            level: None,
            open_generation: 1,
            total_count: 1,
            blocking_count: 1,
            items: vec![AsksHubAskItem {
                ask_id: format!("id-{secret}"),
                priority: PendingAskPriority::P1Approval,
                source: PendingAskSource::HookApproval,
                risk_level: ApprovalRiskLevel::Elevated,
                pane_id: Some(PaneId(1)),
                pane_label: Some(SharedString::from(secret)),
                title: SharedString::from(secret),
                reason: SharedString::from(secret),
                summary_detail: SharedString::from(secret),
                expanded_detail: SharedString::from(secret),
                payload_may_be_truncated: false,
                sha256_short_prefix: Some(SharedString::from("sha256: abcd1234…")),
                resolvable: true,
                in_flight: false,
                selected: true,
                expanded: false,
                exact: None,
                question: None,
            }],
            feedback: Some(AsksHubFeedback {
                kind: ResolutionFeedbackKind::Failed,
                message: SharedString::from(secret),
            }),
            deny_reason_editing: true,
            keys_held: false,
            deny_reason_draft: SharedString::from(secret),
            dismiss: DismissView::default(),
        };
        let dbg = format!("{model:?}");
        assert!(!dbg.contains(secret));
    }

    #[test]
    fn inspect_payload_truncation_detects_line_and_protocol_byte_ceilings() {
        let short_payload = "line1\nline2\nline3";
        let short_res = analyze_inspect_payload_truncation(short_payload, short_payload.len());
        assert!(!short_res.is_truncated());
        assert!(!short_res.truncated_by_lines);
        assert!(!short_res.payload_may_be_truncated);
        assert_eq!(short_res.shown_lines, 3);
        assert_eq!(short_res.total_lines, 3);

        // Exact line cap boundary stays untruncated; one line over triggers line truncation.
        let at_line_cap = vec!["cmd"; MAX_INSPECT_LINES].join("\n");
        let at_cap_res = analyze_inspect_payload_truncation(&at_line_cap, at_line_cap.len());
        assert!(!at_cap_res.is_truncated());
        assert!(!at_cap_res.truncated_by_lines);
        assert_eq!(at_cap_res.shown_lines, MAX_INSPECT_LINES);
        assert_eq!(at_cap_res.total_lines, MAX_INSPECT_LINES);

        let over_line_cap = vec!["cmd"; MAX_INSPECT_LINES + 3].join("\n");
        let over_cap_res = analyze_inspect_payload_truncation(&over_line_cap, 256);
        assert!(over_cap_res.is_truncated());
        assert!(over_cap_res.truncated_by_lines);
        assert!(!over_cap_res.payload_may_be_truncated);
        assert_eq!(over_cap_res.shown_lines, MAX_INSPECT_LINES);
        assert_eq!(over_cap_res.total_lines, MAX_INSPECT_LINES + 3);

        // Reaching `MAX_PROTOCOL_TEXT_BYTES` flags truncation even with few lines.
        let byte_capped_res =
            analyze_inspect_payload_truncation("single long line", MAX_PROTOCOL_TEXT_BYTES);
        assert!(byte_capped_res.is_truncated());
        assert!(!byte_capped_res.truncated_by_lines);
        assert!(byte_capped_res.payload_may_be_truncated);
        assert_eq!(byte_capped_res.shown_lines, 1);
        assert_eq!(byte_capped_res.total_lines, 1);

        // Truncating a 4-byte UTF-8 scalar at `MAX_PROTOCOL_TEXT_BYTES` via `floor_char_boundary`
        // lands at `MAX_PROTOCOL_TEXT_BYTES - 3` (8189 bytes) and must still flag truncation.
        let utf8_oversized = format!("{}\u{1f600}", "a".repeat(MAX_PROTOCOL_TEXT_BYTES - 3));
        let cut = utf8_oversized.floor_char_boundary(MAX_PROTOCOL_TEXT_BYTES);
        assert_eq!(cut, PAYLOAD_TRUNCATION_BYTE_THRESHOLD);
        let utf8_truncated = utf8_oversized.get(..cut).unwrap_or("");
        let utf8_capped_res =
            analyze_inspect_payload_truncation(utf8_truncated, utf8_truncated.len());
        assert!(utf8_capped_res.is_truncated());
        assert!(!utf8_capped_res.truncated_by_lines);
        assert!(utf8_capped_res.payload_may_be_truncated);

        // One byte below `PAYLOAD_TRUNCATION_BYTE_THRESHOLD` remains untruncated.
        let below_threshold_res = analyze_inspect_payload_truncation(
            "single long line",
            PAYLOAD_TRUNCATION_BYTE_THRESHOLD - 1,
        );
        assert!(!below_threshold_res.is_truncated());
        assert!(!below_threshold_res.payload_may_be_truncated);
    }
}
