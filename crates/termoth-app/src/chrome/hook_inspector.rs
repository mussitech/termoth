//! Hook Inspector: the history of agent hook events, in its own wide opaque panel.
//!
//! Filtering, sorting and selection are pure functions over [`InspectorRow`]. Rows are built
//! from events that were already redacted when they arrived from the daemon, and a row is
//! built once. The list is virtualised, and the selection is an event id so that new rows
//! never move it.

use std::collections::{BTreeSet, HashMap};
use std::fmt::{self, Write as _};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Hsla, InteractiveElement, IntoElement, ListAlignment,
    ListOffset, ListState, MouseButton, ParentElement, Pixels, ScrollHandle, SharedString, Size,
    StatefulInteractiveElement, Styled, div, ease_out_quint, list, px,
};
use termoth_protocol::{
    ApprovalDecider, ApprovalRiskLevel, HookDetailKind, HookHistoryEntry, PaneId,
};
use termoth_ui::TermothTheme;

use crate::chrome::{
    UiAction, UiCallback, bounded_utf8_prefix, caption_font, chrome_hairline,
    format_secondary_shift_shortcut, is_disallowed_ui_char, keycap_badge, mono_metric_font,
    overlay_hairline, ui_label_font,
};
use crate::control_plane_state::{HistoryCut, same_run};

/// Key that opens the inspector, combined with the secondary-shift modifier.
pub const HOOK_INSPECTOR_KEY: &str = "H";

/// Shown when the daemon kept no command text for an event.
const COMMAND_NOT_KEPT: &str = "Command not kept";
const LINE_BREAKS_NOT_KEPT: &str = "Descriptions and paths are one line.";
const NOT_RECORDED: &str = "\u{2014}";
const MAX_QUERY_CHARS: usize = 128;
const ROW_HEIGHT: f32 = 28.0;
/// A closed row and its hairline.
const ROW_PITCH: f32 = ROW_HEIGHT + 1.0;
const DETAIL_MIN_HEIGHT: f32 = 80.0;
const DETAIL_MAX_HEIGHT: f32 = 280.0;
/// How far one `Shift` arrow moves the open detail.
const DETAIL_SCROLL_STEP: f32 = 48.0;
/// The decision and who took it.
const DECISION_WIDTH: f32 = 112.0;
/// Above and below the detail's text, outside what scrolls.
const DETAIL_PADDING: f32 = 8.0;

/// The decision the daemon stored for an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approved,
    Denied,
    Expired,
    Superseded,
    /// An outcome this build does not know.
    Other,
    /// A notification, not an approval.
    None,
}

impl Decision {
    const FILTERS: [Self; 6] = [
        Self::Approved,
        Self::Denied,
        Self::Expired,
        Self::Superseded,
        Self::Other,
        Self::None,
    ];

    #[must_use]
    pub fn from_stored(outcome: Option<&str>) -> Self {
        match outcome.map(str::trim) {
            None | Some("") => Self::None,
            Some("approved") => Self::Approved,
            Some("denied") => Self::Denied,
            Some("timed_out") => Self::Expired,
            Some("superseded") => Self::Superseded,
            Some(_) => Self::Other,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Approved => "Approved",
            Self::Denied => "Denied",
            Self::Expired => "Expired",
            Self::Superseded => "Superseded",
            Self::Other => "Other",
            Self::None => "No decision",
        }
    }

    const fn ink(self, theme: &TermothTheme) -> Hsla {
        match self {
            Self::Approved => theme.colors.luz,
            Self::Denied => theme.colors.erro,
            Self::Expired | Self::Superseded => theme.colors.cursor,
            Self::Other | Self::None => theme.colors.apagado,
        }
    }
}

/// Agent text with control and invisible characters spelled out. Line breaks keep the break.
#[must_use]
pub fn visible_controls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("\u{21b5}\n"),
            '\t' => out.push('\u{21e5}'),
            '\r' => out.push('\u{240d}'),
            ch if is_disallowed_ui_char(ch) => {
                // Writing to a `String` cannot fail.
                let _ = write!(out, "\\u{{{:04x}}}", u32::from(ch));
            }
            ch => out.push(ch),
        }
    }
    out
}

fn visible_line(text: &str) -> SharedString {
    SharedString::from(visible_controls(text).replace('\n', " "))
}

const fn risk_label(risk: ApprovalRiskLevel) -> &'static str {
    match risk {
        ApprovalRiskLevel::Normal => "Normal",
        ApprovalRiskLevel::Elevated => "Elevated",
        ApprovalRiskLevel::Critical => "Critical",
    }
}

/// One event, prepared for the panel.
///
/// Free text is left out of [`fmt::Debug`] so that logs never carry hook payloads.
#[derive(Clone, PartialEq, Eq)]
pub struct InspectorRow {
    pub id: u64,
    pub pane_id: Option<PaneId>,
    /// Daemon run that recorded the event; `None` when not known.
    pub instance_id: Option<u64>,
    pub created_at_ms: u64,
    pub wait_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub agent: SharedString,
    pub event: SharedString,
    pub tool: Option<SharedString>,
    pub risk: Option<ApprovalRiskLevel>,
    pub detail_kind: HookDetailKind,
    pub detail: SharedString,
    pub decision: Decision,
    /// Lowercased text searched by the text filter.
    haystack: String,
}

impl fmt::Debug for InspectorRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InspectorRow")
            .field("id", &self.id)
            .field("pane_id", &self.pane_id)
            .field("detail_len", &self.detail.len())
            .field("decision", &self.decision)
            .finish_non_exhaustive()
    }
}

impl InspectorRow {
    /// Builds a row from an event whose text was already redacted.
    #[must_use]
    pub fn from_entry(entry: &HookHistoryEntry) -> Self {
        let event = &entry.event;
        let name = event
            .hook_name
            .split_once(':')
            .map_or(event.hook_name.as_str(), |(_, name)| name);
        let agent = event.agent_kind.trim();
        let agent = if agent.is_empty() { "agent" } else { agent };
        let agent = visible_line(agent);
        let name = visible_line(name);
        let detail = SharedString::from(visible_controls(event.detail.trim()));
        let tool = entry
            .tool
            .as_ref()
            .map(|tool| tool.0.trim())
            .filter(|tool| !tool.is_empty())
            .map(visible_line);
        let pane = event
            .pane_id
            .map_or_else(String::new, |id| format!("pane {}", id.0));
        let haystack = format!(
            "{agent}\n{name}\n{detail}\n{}\n{pane}",
            tool.as_deref().unwrap_or_default()
        )
        .to_lowercase();
        Self {
            id: event.hook_event_id,
            pane_id: event.pane_id,
            instance_id: entry.instance_id,
            created_at_ms: event.created_at_ms,
            wait_ms: event.duration_ms,
            exit_code: event.exit_code,
            agent,
            event: name,
            tool,
            risk: entry.risk_level,
            detail_kind: entry.detail_kind,
            detail,
            decision: Decision::from_stored(event.outcome.as_deref()),
            haystack,
        }
    }

    /// Whether `entry` would build this row again. A stored event only ever loses facts.
    fn is_of(&self, entry: &HookHistoryEntry) -> bool {
        self.id == entry.event.hook_event_id
            && self.created_at_ms == entry.event.created_at_ms
            && self.instance_id == entry.instance_id
            && self.risk == entry.risk_level
            && self.detail_kind == entry.detail_kind
            && self.tool.is_some() == entry.tool.is_some()
    }

    fn same_run(&self, instance: Option<u64>) -> bool {
        same_run(self.instance_id, instance)
    }
}

impl AsRef<Self> for InspectorRow {
    fn as_ref(&self) -> &Self {
        self
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Filters {
    pub text: String,
    pub agent: Option<SharedString>,
    pub event: Option<SharedString>,
    pub decision: Option<Decision>,
    pub approvals_only: bool,
}

impl Filters {
    #[must_use]
    pub fn is_active(&self) -> bool {
        *self != Self::default()
    }

    fn matches(&self, row: &InspectorRow, needle: &str, pane_label: Option<&str>) -> bool {
        (!self.approvals_only || row.decision != Decision::None)
            && self.agent.as_ref().is_none_or(|a| *a == row.agent)
            && self.event.as_ref().is_none_or(|e| *e == row.event)
            && self.decision.is_none_or(|d| d == row.decision)
            && (needle.is_empty()
                || row.haystack.contains(needle)
                || pane_label.is_some_and(|label| label.to_lowercase().contains(needle)))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Newest,
    Oldest,
    LongestWait,
}

impl Sort {
    const fn next(self) -> Self {
        match self {
            Self::Newest => Self::Oldest,
            Self::Oldest => Self::LongestWait,
            Self::LongestWait => Self::Newest,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Newest => "Newest",
            Self::Oldest => "Oldest",
            Self::LongestWait => "Longest wait",
        }
    }
}

/// Indices of the rows that pass `filters`, in display order.
#[must_use]
pub fn visible_rows<R: AsRef<InspectorRow>>(
    rows: &[R],
    filters: &Filters,
    sort: Sort,
    pane_labels: &HashMap<PaneId, SharedString>,
    instance: Option<u64>,
) -> Vec<usize> {
    let needle = filters.text.trim().to_lowercase();
    let mut matching: Vec<(usize, &InspectorRow)> = rows
        .iter()
        .map(AsRef::as_ref)
        .enumerate()
        .filter(|(_, row)| {
            let label = row
                .pane_id
                .filter(|_| row.same_run(instance))
                .and_then(|id| pane_labels.get(&id));
            filters.matches(row, &needle, label.map(AsRef::as_ref))
        })
        .collect();
    matching.sort_by_key(|(_, row)| {
        let newest = std::cmp::Reverse((row.created_at_ms, row.id));
        match sort {
            Sort::Newest => (None, Some(newest), 0, 0),
            Sort::Oldest => (None, None, row.created_at_ms, row.id),
            Sort::LongestWait => (Some(std::cmp::Reverse(row.wait_ms)), Some(newest), 0, 0),
        }
    });
    matching.into_iter().map(|(index, _)| index).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionMove {
    Up(usize),
    Down(usize),
    First,
    Last,
}

/// Position that `step` lands on, starting from `current`.
#[must_use]
pub fn moved_position(len: usize, current: Option<usize>, step: SelectionMove) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(match (step, current) {
        (SelectionMove::Last, _) => last,
        (SelectionMove::First, _) | (_, None) => 0,
        (SelectionMove::Up(by), Some(at)) => at.saturating_sub(by),
        (SelectionMove::Down(by), Some(at)) => at.saturating_add(by).min(last),
    })
}

/// The next value of an "any or one of `options`" filter; `None` means any.
fn cycled<T: Clone + PartialEq>(options: &[T], current: Option<&T>, forward: bool) -> Option<T> {
    let at = current.and_then(|value| options.iter().position(|o| o == value));
    let next = match (at, forward) {
        (None, true) => Some(0),
        (None, false) => options.len().checked_sub(1),
        (Some(at), true) => Some(at + 1),
        (Some(at), false) => at.checked_sub(1),
    };
    next.and_then(|i| options.get(i).cloned())
}

/// The control that receives `Enter`, `Space` and the side arrows.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum InspectorFocus {
    Search,
    Agent,
    Event,
    Decision,
    ApprovalsOnly,
    Sort,
    #[default]
    List,
}

impl InspectorFocus {
    const ORDER: [Self; 7] = [
        Self::Search,
        Self::Agent,
        Self::Event,
        Self::Decision,
        Self::ApprovalsOnly,
        Self::Sort,
        Self::List,
    ];

    fn step(self, forward: bool) -> Self {
        let len = Self::ORDER.len();
        let at = Self::ORDER.iter().position(|f| *f == self).unwrap_or(0);
        let by = if forward { 1 } else { len - 1 };
        Self::ORDER
            .get((at + by) % len)
            .copied()
            .unwrap_or_default()
    }

    /// Whether the side arrows and `Space` act on this control.
    #[must_use]
    pub const fn is_chip(self) -> bool {
        !matches!(self, Self::Search | Self::List)
    }
}

/// Panel state kept between frames.
#[derive(Debug)]
pub struct HookInspectorState {
    rows: Rc<Vec<Rc<InspectorRow>>>,
    /// Who decided each approval, by event id.
    deciders: Rc<HashMap<u64, ApprovalDecider>>,
    visible: Rc<Vec<usize>>,
    /// Titles of the open panes that the rows name.
    pane_labels: Rc<HashMap<PaneId, SharedString>>,
    named_panes: BTreeSet<PaneId>,
    instance: Option<u64>,
    pub filters: Filters,
    pub sort: Sort,
    pub focus: InspectorFocus,
    selected: Option<u64>,
    expanded: Option<u64>,
    pub generation: u64,
    pub animate_enter: bool,
    list: ListState,
    detail_scroll: ScrollHandle,
}

impl Default for HookInspectorState {
    fn default() -> Self {
        Self {
            rows: Rc::default(),
            deciders: Rc::default(),
            visible: Rc::default(),
            pane_labels: Rc::default(),
            named_panes: BTreeSet::new(),
            instance: None,
            filters: Filters::default(),
            sort: Sort::default(),
            focus: InspectorFocus::default(),
            selected: None,
            expanded: None,
            generation: 0,
            animate_enter: false,
            list: ListState::new(0, ListAlignment::Top, px(ROW_HEIGHT * 8.0)),
            detail_scroll: ScrollHandle::new(),
        }
    }
}

impl HookInspectorState {
    /// Starts a fresh visit: no filters, no selection, scrolled to the top.
    pub fn reset(&mut self, animate_enter: bool) {
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            generation,
            animate_enter,
            ..Self::default()
        };
    }

    /// The selected row, unless the filters hide it.
    #[must_use]
    pub fn selected_row(&self) -> Option<&InspectorRow> {
        self.row_at(self.position_of(self.selected)?)
    }

    /// The open pane of the selected row.
    #[must_use]
    pub fn selected_pane(&self) -> Option<PaneId> {
        let row = self.selected_row()?;
        row.pane_id
            .filter(|id| row.same_run(self.instance) && self.pane_labels.contains_key(id))
    }

    /// Panes the loaded rows name, open or not.
    #[must_use]
    pub const fn named_panes(&self) -> &BTreeSet<PaneId> {
        &self.named_panes
    }

    fn row_at(&self, position: usize) -> Option<&InspectorRow> {
        let index = *self.visible.get(position)?;
        self.rows.get(index).map(Rc::as_ref)
    }

    fn visible_id(&self, position: usize) -> Option<u64> {
        self.row_at(position).map(|row| row.id)
    }

    fn position_of(&self, id: Option<u64>) -> Option<usize> {
        let id = id?;
        (0..self.visible.len()).find(|at| self.visible_id(*at) == Some(id))
    }

    fn visible_ids(&self) -> Vec<u64> {
        (0..self.visible.len())
            .filter_map(|at| self.visible_id(at))
            .collect()
    }

    fn filtered(&self) -> Rc<Vec<usize>> {
        Rc::new(visible_rows(
            &self.rows,
            &self.filters,
            self.sort,
            &self.pane_labels,
            self.instance,
        ))
    }

    /// Takes the history as it now is, building only the rows that are new. The first visible
    /// row stays where it is, unless the list is at the top with nothing selected, where it
    /// follows the newest events.
    pub fn set_events(&mut self, events: &[HookHistoryEntry], instance: Option<u64>) {
        let unchanged = instance == self.instance
            && events.len() == self.rows.len()
            && events.iter().zip(self.rows.iter()).all(|(e, r)| r.is_of(e));
        if unchanged {
            return;
        }
        let old_ids = self.visible_ids();
        let known: HashMap<u64, Rc<InspectorRow>> = self
            .rows
            .iter()
            .map(|row| (row.id, Rc::clone(row)))
            .collect();
        self.rows = Rc::new(
            events
                .iter()
                .map(|entry| {
                    known
                        .get(&entry.event.hook_event_id)
                        .filter(|row| row.is_of(entry))
                        .map_or_else(|| Rc::new(InspectorRow::from_entry(entry)), Rc::clone)
                })
                .collect(),
        );
        self.named_panes = self.rows.iter().filter_map(|row| row.pane_id).collect();
        self.instance = instance;
        self.show(&old_ids);
        let kept = |id: &u64| self.rows.iter().any(|row| row.id == *id);
        self.selected = self.selected.filter(kept);
        self.expanded = self.expanded.filter(kept);
    }

    /// Takes who decided the approvals, as read with the history.
    pub fn set_decisions(&mut self, decisions: &HashMap<u64, ApprovalDecider>) {
        if *self.deciders != *decisions {
            self.deciders = Rc::new(decisions.clone());
        }
    }

    /// Takes the current pane titles, which the text filter also searches.
    pub fn set_pane_labels(&mut self, labels: HashMap<PaneId, SharedString>) {
        if *self.pane_labels == labels {
            return;
        }
        // Only the text filter reads the titles.
        if self.filters.text.trim().is_empty() {
            self.pane_labels = Rc::new(labels);
            return;
        }
        let old_ids = self.visible_ids();
        self.pane_labels = Rc::new(labels);
        self.show(&old_ids);
    }

    /// Refilters after the rows or labels changed, replacing only the list items that differ.
    fn show(&mut self, old_ids: &[u64]) {
        let top = self.list.logical_scroll_top();
        let follows = top.item_ix == 0
            && top.offset_in_item == px(0.0)
            && self.selected.is_none()
            && self.expanded.is_none();
        self.visible = self.filtered();
        let new_ids = self.visible_ids();
        let prefix = old_ids
            .iter()
            .zip(&new_ids)
            .take_while(|(a, b)| a == b)
            .count();
        let room = old_ids.len().min(new_ids.len()) - prefix;
        let suffix = old_ids
            .iter()
            .rev()
            .zip(new_ids.iter().rev())
            .take(room)
            .take_while(|(a, b)| a == b)
            .count();
        if prefix + suffix == old_ids.len() && old_ids.len() == new_ids.len() {
            return;
        }
        self.list.splice(
            prefix..old_ids.len() - suffix,
            new_ids.len() - prefix - suffix,
        );
        // The row that was at the top, or the nearest one that is still shown.
        let positions: HashMap<u64, usize> = new_ids
            .iter()
            .enumerate()
            .map(|(at, id)| (*id, at))
            .collect();
        let (above, below) = old_ids.split_at(top.item_ix.min(old_ids.len()));
        let anchor = below
            .iter()
            .chain(above.iter().rev())
            .find_map(|id| positions.get(id).map(|at| (*id, *at)));
        let target = match anchor {
            Some((id, item_ix)) if !follows => ListOffset {
                item_ix,
                offset_in_item: if old_ids.get(top.item_ix) == Some(&id) {
                    top.offset_in_item
                } else {
                    px(0.0)
                },
            },
            _ => ListOffset {
                item_ix: 0,
                offset_in_item: px(0.0),
            },
        };
        self.list.scroll_to(target);
    }

    /// Applies changed filters or sort order, keeping the selected row in view.
    pub fn apply_filters(&mut self) {
        self.visible = self.filtered();
        self.list.reset(self.visible.len());
        if let Some(item_ix) = self.position_of(self.selected) {
            self.list.scroll_to(ListOffset {
                item_ix: item_ix.saturating_sub(2),
                offset_in_item: px(0.0),
            });
        }
    }

    fn list_height(&self) -> f32 {
        f32::from(self.list.viewport_bounds().size.height)
    }

    /// Height of the open detail, which leaves its row on screen above it.
    fn detail_height(&self) -> f32 {
        (self.list_height() - 2.0 * ROW_PITCH).clamp(DETAIL_MIN_HEIGHT, DETAIL_MAX_HEIGHT)
    }

    /// Closed rows that fit in the list.
    fn page(&self) -> usize {
        std::iter::successors(Some(ROW_PITCH), |used| Some(used + ROW_PITCH))
            .take_while(|used| *used <= self.list_height())
            .count()
            .max(1)
    }

    fn item_height(&self, position: usize) -> f32 {
        if self.expanded.is_none() || self.visible_id(position) != self.expanded {
            return ROW_PITCH;
        }
        self.list
            .bounds_for_item(position)
            .map(|bounds| f32::from(bounds.size.height))
            .filter(|height| *height > ROW_PITCH)
            .unwrap_or_else(|| ROW_PITCH + self.detail_height())
    }

    /// Scrolls as little as needed to show the whole row at `at`, or its top if it is taller
    /// than the list.
    fn reveal(&self, at: usize) {
        let top = self.list.logical_scroll_top();
        let mut first = at;
        let mut used = self.item_height(at);
        while first > 0 && used + self.item_height(first - 1) <= self.list_height() {
            first -= 1;
            used += self.item_height(first);
        }
        // `first` is the highest top that still shows the whole row.
        let item_ix = if at <= top.item_ix {
            at
        } else if top.item_ix < first {
            first
        } else {
            return;
        };
        self.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(0.0),
        });
    }

    pub fn move_selection(&mut self, step: SelectionMove) {
        let step = match step {
            SelectionMove::Up(0) => SelectionMove::Up(self.page()),
            SelectionMove::Down(0) => SelectionMove::Down(self.page()),
            other => other,
        };
        let current = self.position_of(self.selected);
        let Some(at) = moved_position(self.visible.len(), current, step) else {
            return;
        };
        self.selected = self.visible_id(at);
        self.focus = InspectorFocus::List;
        self.reveal(at);
    }

    /// Whether a row is open, so that its detail can be scrolled.
    #[must_use]
    pub fn has_open_detail(&self) -> bool {
        self.position_of(self.expanded).is_some()
    }

    /// Scrolls the open detail; a step of zero is one page, and the ends are the extremes.
    pub fn scroll_detail(&self, step: SelectionMove) {
        let page = self.detail_height() - DETAIL_SCROLL_STEP;
        let by = |lines: usize| {
            if lines == 0 { page } else { DETAIL_SCROLL_STEP }
        };
        let max = self.detail_scroll.max_offset().y;
        let mut offset = self.detail_scroll.offset();
        let y = match step {
            SelectionMove::Up(lines) => offset.y + px(by(lines)),
            SelectionMove::Down(lines) => offset.y - px(by(lines)),
            SelectionMove::First => px(0.0),
            SelectionMove::Last => -max,
        };
        offset.y = y.min(px(0.0)).max(-max);
        self.detail_scroll.set_offset(offset);
    }

    fn remeasure(&self, id: Option<u64>) {
        if let Some(at) = self.position_of(id) {
            self.list.remeasure_items(at..at + 1);
        }
    }

    /// Opens or closes the inline detail of `id`.
    pub fn toggle_detail(&mut self, id: u64) {
        let before = self.expanded;
        self.selected = Some(id);
        self.expanded = (before != Some(id)).then_some(id);
        self.detail_scroll = ScrollHandle::new();
        self.remeasure(before);
        self.remeasure(Some(id));
        if let Some(at) = self.position_of(Some(id)) {
            self.reveal(at);
        }
    }

    /// Opens or closes the selected row, selecting the first one if none is.
    pub fn toggle_selected_detail(&mut self) {
        if self.position_of(self.selected).is_none() {
            self.move_selection(SelectionMove::First);
        }
        if let Some(id) = self.selected {
            self.toggle_detail(id);
        }
    }

    /// Whether filters hide every loaded row.
    #[must_use]
    pub fn has_no_match(&self) -> bool {
        !self.rows.is_empty() && self.visible.is_empty()
    }

    pub fn focus_step(&mut self, forward: bool) {
        self.focus = self.focus.step(forward);
    }

    /// Moves the focused chip to its next or previous value.
    pub fn cycle_focused(&mut self, forward: bool) {
        match self.focus {
            InspectorFocus::Agent => {
                let options = self.distinct(|row| row.agent.clone());
                self.filters.agent = cycled(&options, self.filters.agent.as_ref(), forward);
            }
            InspectorFocus::Event => {
                let options = self.distinct(|row| row.event.clone());
                self.filters.event = cycled(&options, self.filters.event.as_ref(), forward);
            }
            InspectorFocus::Decision => {
                self.filters.decision =
                    cycled(&Decision::FILTERS, self.filters.decision.as_ref(), forward);
            }
            InspectorFocus::ApprovalsOnly => {
                self.filters.approvals_only = !self.filters.approvals_only;
            }
            InspectorFocus::Sort => {
                self.sort = if forward {
                    self.sort.next()
                } else {
                    self.sort.next().next()
                };
            }
            InspectorFocus::Search | InspectorFocus::List => {}
        }
    }

    fn distinct(&self, field: impl Fn(&Rc<InspectorRow>) -> SharedString) -> Vec<SharedString> {
        self.rows
            .iter()
            .map(field)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Appends typed or pasted text to the text filter.
    pub fn push_text(&mut self, text: &str) {
        let room = MAX_QUERY_CHARS.saturating_sub(self.filters.text.chars().count());
        self.filters.text.extend(
            bounded_utf8_prefix(text, MAX_QUERY_CHARS * 4)
                .chars()
                .filter(|ch| !is_disallowed_ui_char(*ch))
                .take(room),
        );
        self.focus = InspectorFocus::Search;
    }

    pub fn pop_char(&mut self) {
        self.filters.text.pop();
        self.focus = InspectorFocus::Search;
    }
}

/// What the panel knows about the history besides its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryStatus {
    pub connected: bool,
    pub loaded: bool,
    pub load_failed: bool,
    /// The whole history was asked for and the rows are still the latest ones only.
    pub full_pending: bool,
    pub cut: HistoryCut,
    /// The daemon is too old to tell the tool, risk and detail kind.
    pub older_daemon: bool,
}

impl HistoryStatus {
    const fn note(self, has_rows: bool) -> (&'static str, NoteTone) {
        if self.load_failed && has_rows {
            return (
                "Could not refresh hook history. These rows may be out of date.",
                NoteTone::Error,
            );
        }
        if self.full_pending && has_rows {
            return (
                "Loading the full history. These are the latest events.",
                NoteTone::Warning,
            );
        }
        match (self.cut, self.older_daemon) {
            (HistoryCut::None, false) => (
                "Decision is what Termoth recorded, not proof of delivery.",
                NoteTone::Quiet,
            ),
            (HistoryCut::None, true) => (
                "Older daemon: tool, risk and detail kind are not known.",
                NoteTone::Warning,
            ),
            (_, true) => (
                "Older daemon: older events may be left out; tool and risk are not known.",
                NoteTone::Warning,
            ),
            (HistoryCut::Events, false) => (
                "Older events are left out. Every kept approval is listed.",
                NoteTone::Warning,
            ),
            (HistoryCut::Approvals, false) => (
                "Older events are left out, approvals included.",
                NoteTone::Warning,
            ),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum NoteTone {
    Quiet,
    Warning,
    Error,
}

#[derive(Debug)]
pub struct HookInspectorModel<'a> {
    pub state: &'a HookInspectorState,
    pub status: HistoryStatus,
}

pub struct HookInspectorActions {
    pub on_dismiss: UiAction,
    pub on_focus: UiCallback<InspectorFocus>,
    /// Focuses a chip and moves it to its next value.
    pub on_cycle: UiCallback<InspectorFocus>,
    pub on_sort: UiCallback<Sort>,
    pub on_clear_filters: UiAction,
    pub on_toggle_row: UiCallback<u64>,
    pub on_go_to_pane: UiCallback<PaneId>,
}

impl fmt::Debug for HookInspectorActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HookInspectorActions")
            .finish_non_exhaustive()
    }
}

/// Year, month and day of a count of days since 1970-01-01.
const fn civil_date(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

fn clock(ms: u64) -> String {
    let secs = ms / 1_000;
    format!(
        "{:02}:{:02}:{:02}",
        (secs % 86_400) / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

fn format_wait(wait_ms: Option<u64>) -> String {
    match wait_ms {
        None => NOT_RECORDED.to_owned(),
        Some(ms) if ms < 1_000 => format!("{ms}ms"),
        Some(ms) if ms < 60_000 => format!("{}.{}s", ms / 1_000, (ms % 1_000) / 100),
        Some(ms) => format!("{}m {:02}s", ms / 60_000, (ms % 60_000) / 1_000),
    }
}

/// Which optional columns fit in the panel. Time, agent, event and decision always show.
#[derive(Debug, Clone, Copy)]
struct Columns {
    tool: bool,
    pane: bool,
    risk: bool,
    wait: bool,
}

impl Columns {
    fn for_width(width: f32) -> Self {
        Self {
            wait: width >= 560.0,
            pane: width >= 660.0,
            tool: width >= 760.0,
            risk: width >= 900.0,
        }
    }
}

struct Cells {
    time: AnyElement,
    agent: AnyElement,
    event: AnyElement,
    tool: AnyElement,
    pane: AnyElement,
    risk: AnyElement,
    decision: AnyElement,
    wait: AnyElement,
}

/// One table line, so that the header and the rows share their column widths.
fn table_line(columns: Columns, cells: Cells) -> gpui::Div {
    let fixed = |width: f32, cell: AnyElement| {
        div()
            .w(px(width))
            .flex_shrink_0()
            .overflow_hidden()
            .truncate()
            .child(cell)
    };
    let flexible = |cell: AnyElement| {
        div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .truncate()
            .child(cell)
    };
    let mut line = div()
        .w_full()
        .h(px(ROW_HEIGHT))
        .px(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(fixed(112.0, cells.time))
        .child(fixed(72.0, cells.agent))
        .child(flexible(cells.event));
    if columns.tool {
        line = line.child(fixed(84.0, cells.tool));
    }
    if columns.pane {
        line = line.child(fixed(120.0, cells.pane));
    }
    if columns.risk {
        line = line.child(fixed(56.0, cells.risk));
    }
    line = line.child(fixed(DECISION_WIDTH, cells.decision));
    if columns.wait {
        line = line.child(fixed(64.0, cells.wait).text_right());
    }
    line
}

fn text_cell(text: impl Into<SharedString>) -> AnyElement {
    text.into().into_any_element()
}

fn button(
    theme: &TermothTheme,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    focused: bool,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let (cap_font, size, line_height) = caption_font(theme);
    let hover = theme.colors.papel.alpha(0.10);
    let mut el = div()
        .id(id)
        .h(px(24.0))
        .px(px(8.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(if focused {
            theme.colors.asa
        } else {
            chrome_hairline(theme)
        })
        .bg(theme.colors.carvao)
        .font(cap_font)
        .text_size(size)
        .line_height(line_height)
        .text_color(if enabled {
            theme.colors.texto
        } else {
            theme.colors.apagado
        })
        .child(label.into())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if enabled {
        el = el.cursor_pointer().hover(move |s| s.bg(hover));
    }
    el
}

fn render_filter_bar(
    theme: &TermothTheme,
    state: &HookInspectorState,
    actions: &HookInspectorActions,
) -> gpui::Div {
    let (cap_font, size, line_height) = caption_font(theme);
    let focus = state.focus;
    let filters = &state.filters;

    let on_focus = Rc::clone(&actions.on_focus);
    let searching = focus == InspectorFocus::Search;
    let (query, query_ink) = if filters.text.is_empty() {
        (SharedString::from("Type to filter"), theme.colors.apagado)
    } else {
        (SharedString::from(filters.text.clone()), theme.colors.papel)
    };
    let mut search = div()
        .id("hook-inspector-search")
        .h(px(24.0))
        .w(px(180.0))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .rounded(px(6.0))
        .bg(theme.colors.noite)
        .border_1()
        .border_color(if searching {
            theme.colors.asa
        } else {
            chrome_hairline(theme)
        })
        .font(cap_font)
        .text_size(size)
        .line_height(line_height)
        .text_color(query_ink)
        .cursor_text()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| on_focus(InspectorFocus::Search, window, cx))
        .child(div().min_w(px(0.0)).truncate().child(query));
    if searching {
        search = search.child(div().w(px(1.0)).h(px(13.0)).bg(theme.colors.cursor));
    }

    let chip = |id: &'static str, target: InspectorFocus, label: String| {
        let on_cycle = Rc::clone(&actions.on_cycle);
        button(theme, id, label, focus == target, true)
            .on_click(move |_, window, cx| on_cycle(target, window, cx))
    };
    let on_clear = Rc::clone(&actions.on_clear_filters);
    let clearable = filters.is_active();
    let mut approvals = chip(
        "hook-inspector-approvals",
        InspectorFocus::ApprovalsOnly,
        "Approvals only".to_owned(),
    );
    if filters.approvals_only {
        approvals = approvals
            .bg(theme.colors.dobra)
            .text_color(theme.colors.papel);
    }

    div()
        .w_full()
        .flex_shrink_0()
        .px(px(12.0))
        .py(px(8.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .border_b_1()
        .border_color(chrome_hairline(theme))
        .child(search)
        .child(chip(
            "hook-inspector-agent",
            InspectorFocus::Agent,
            format!("Agent: {}", filters.agent.as_deref().unwrap_or("any")),
        ))
        .child(chip(
            "hook-inspector-event",
            InspectorFocus::Event,
            format!("Event: {}", filters.event.as_deref().unwrap_or("any")),
        ))
        .child(chip(
            "hook-inspector-decision",
            InspectorFocus::Decision,
            format!(
                "Decision: {}",
                filters.decision.map_or("any", Decision::label)
            ),
        ))
        .child(approvals)
        .child(chip(
            "hook-inspector-sort",
            InspectorFocus::Sort,
            format!("Sort: {}", state.sort.label()),
        ))
        .child(
            button(theme, "hook-inspector-clear", "Clear", false, clearable)
                .on_click(move |_, window, cx| on_clear(window, cx)),
        )
}

/// The stored text under a heading that says what it is: only a command is shown as one.
fn render_kept_text(theme: &TermothTheme, row: &InspectorRow) -> gpui::Div {
    let (metric_font, metric_size, _) = mono_metric_font(theme);
    if row.detail.is_empty() {
        return div()
            .text_color(theme.colors.apagado)
            .child(COMMAND_NOT_KEPT);
    }
    let (heading, mono) = match row.detail_kind {
        HookDetailKind::Command => ("Command", true),
        HookDetailKind::Description => ("Agent's description. It does not say what runs.", false),
        HookDetailKind::Unknown => ("Detail (not known whether it is the command)", false),
    };
    let mut text = div()
        .w_full()
        .text_color(theme.colors.texto)
        .child(row.detail.clone());
    if mono {
        text = text
            .font(metric_font)
            // The detail's own line height keeps every line on one grid.
            .text_size(metric_size);
    }
    let mut kept = div().flex().flex_col().child(heading);
    // The hook sends a description or a path as one line; say so, or it reads as what was run.
    // Not of a command: its line breaks are kept, though an older hook, which the event does not
    // tell apart, sent it as one line too.
    if row.detail_kind != HookDetailKind::Command && !row.detail.contains('\n') {
        kept = kept.child(LINE_BREAKS_NOT_KEPT);
    }
    kept.child(text)
}

fn render_detail(
    theme: &TermothTheme,
    row: &InspectorRow,
    decided_by: Option<ApprovalDecider>,
    pane: &PaneRef,
    scroll: &ScrollHandle,
    max_height: f32,
    on_go_to_pane: &UiCallback<PaneId>,
) -> AnyElement {
    let (cap_font, size, line_height) = caption_font(theme);
    let (year, month, day) = civil_date(row.created_at_ms / 86_400_000);

    let decision = match row.decision {
        Decision::None => "No decision recorded: this event asked for no approval.".to_owned(),
        decision => format!(
            "Stored decision: {}. This is what Termoth recorded, not proof that the agent received it.",
            decision.label()
        ),
    };
    // Said first, so that it is read without scrolling.
    let decided = decided_by.map(|by| {
        let automatic = matches!(
            by,
            ApprovalDecider::ReadOnlyCommand | ApprovalDecider::FullAutomation
        );
        let how = if automatic { " (automatic)" } else { "" };
        div()
            .text_color(theme.colors.texto)
            .child(format!("Decided by: {}{how}", by.label()))
    });
    let exit = row
        .exit_code
        .map_or_else(String::new, |code| format!(" · Exit code {code}"));
    let risk = match (row.risk, row.decision) {
        (Some(risk), _) => risk_label(risk),
        (None, Decision::None) => "none, not an approval",
        (None, _) => "not known",
    };
    let facts = format!(
        "{year}-{month:02}-{day:02} {} UTC · Tool: {} · Risk: {risk} · Wait: {}{exit}",
        clock(row.created_at_ms),
        row.tool.as_deref().unwrap_or("not known"),
        format_wait(row.wait_ms),
    );

    let mut go = button(
        theme,
        "hook-inspector-go-to-pane",
        "Go to pane",
        false,
        pane.live.is_some(),
    );
    if let Some(pane_id) = pane.live {
        let on_go = Rc::clone(on_go_to_pane);
        go = go.on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_go(pane_id, window, cx);
        });
    }

    let mut body = div()
        .id("hook-inspector-detail")
        .w_full()
        // Whole lines, so that none is cut in half.
        .max_h(line_height * ((px(max_height - 2.0 * DETAIL_PADDING) / line_height).floor()))
        .overflow_y_scroll()
        .track_scroll(scroll)
        // The list under it scrolls only once the detail is at its end.
        .on_scroll({
            let scroll = scroll.clone();
            move |event, _, cx| {
                // A wheel line is one of this detail's own, as gpui scrolled it; the window's line
                // height is another one outside of painting.
                let by = event.delta.pixel_delta(line_height).y;
                // The detail has already moved by now, and is not yet held to its ends.
                let before = scroll.offset().y - by;
                // Adding and taking away `by` may not give back the exact end.
                let near = px(0.5);
                if (by < px(0.0) && before > near - scroll.max_offset().y)
                    || (by > px(0.0) && before < -near)
                {
                    cx.stop_propagation();
                }
            }
        })
        .flex()
        .flex_col()
        .font(cap_font)
        .text_size(size)
        .line_height(line_height)
        .text_color(theme.colors.apagado)
        .children(decided)
        .child(render_kept_text(theme, row))
        .child(facts)
        .child(decision)
        .child(
            div()
                .h(line_height * 2.0)
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(go)
                .child(div().flex_1().min_w(px(0.0)).child(pane.long.clone())),
        );
    if let Some(note) = pane.note {
        body = body.child(note);
    }
    div()
        .w_full()
        .px(px(12.0))
        .py(px(DETAIL_PADDING))
        .bg(theme.colors.noite)
        .child(body)
        .into_any_element()
}

/// Who decided, in the few letters a row has room for.
fn decided_tag(by: ApprovalDecider) -> &'static str {
    match by {
        ApprovalDecider::Person => "you",
        ApprovalDecider::ReadOnlyCommand | ApprovalDecider::FullAutomation => "auto",
        ApprovalDecider::AgentInPane(_) => "agent",
        ApprovalDecider::CommandLine => "CLI",
        ApprovalDecider::UnknownCaller => "?",
    }
}

/// How a row's pane is named, and the pane it links to if that is still open.
struct PaneRef {
    short: SharedString,
    long: SharedString,
    note: Option<&'static str>,
    live: Option<PaneId>,
}

impl PaneRef {
    fn of(
        row: &InspectorRow,
        labels: &HashMap<PaneId, SharedString>,
        instance: Option<u64>,
    ) -> Self {
        let Some(id) = row.pane_id else {
            return Self {
                short: SharedString::from(NOT_RECORDED),
                long: SharedString::from("No pane recorded"),
                note: None,
                live: None,
            };
        };
        if row
            .instance_id
            .zip(instance)
            .is_some_and(|(recorded, current)| recorded != current)
        {
            return Self {
                short: SharedString::from(format!("Pane {} (earlier)", id.0)),
                long: SharedString::from(format!("Pane {} of an earlier daemon run", id.0)),
                note: Some(
                    "Pane numbers restart with the daemon, and this event is from an earlier run, so it is not linked.",
                ),
                live: None,
            };
        }
        if !row.same_run(instance) {
            return Self {
                short: SharedString::from(format!("Pane {} (unknown)", id.0)),
                long: SharedString::from(format!("Pane {} of an unknown daemon run", id.0)),
                note: Some(
                    "Pane numbers restart with the daemon, and the run that recorded this event is not known, so it is not linked.",
                ),
                live: None,
            };
        }
        match labels.get(&id) {
            Some(label) => Self {
                short: label.clone(),
                long: SharedString::from(format!("Pane {} ({label})", id.0)),
                note: None,
                live: Some(id),
            },
            None => Self {
                short: SharedString::from(format!("Pane {} closed", id.0)),
                long: SharedString::from(format!("Pane {} is no longer open", id.0)),
                note: None,
                live: None,
            },
        }
    }
}

fn render_table(
    theme: &TermothTheme,
    model: &HookInspectorModel<'_>,
    actions: &HookInspectorActions,
    columns: Columns,
) -> AnyElement {
    let state = model.state;
    let rows = Rc::clone(&state.rows);
    let deciders = Rc::clone(&state.deciders);
    let visible = Rc::clone(&state.visible);
    let labels = Rc::clone(&state.pane_labels);
    let instance = state.instance;
    let detail_scroll = state.detail_scroll.clone();
    let detail_height = state.detail_height();
    let selected = state.selected;
    let expanded = state.expanded;
    let row_theme = theme.clone();
    let on_toggle = Rc::clone(&actions.on_toggle_row);
    let on_go = Rc::clone(&actions.on_go_to_pane);
    let (cap_font, size, line_height) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);

    let sort_header = |id: &'static str, title: &'static str, sort: Sort, active: bool| {
        let on_sort = Rc::clone(&actions.on_sort);
        let mut el = div()
            .id(id)
            .cursor_pointer()
            .on_click(move |_, window, cx| on_sort(sort, window, cx))
            .child(title);
        if active {
            el = el.text_color(theme.colors.papel);
        }
        el.into_any_element()
    };
    let time_sort = if state.sort == Sort::Newest {
        Sort::Oldest
    } else {
        Sort::Newest
    };
    let header = table_line(
        columns,
        Cells {
            time: sort_header(
                "hook-inspector-sort-time",
                "Time (UTC)",
                time_sort,
                state.sort != Sort::LongestWait,
            ),
            agent: text_cell("Agent"),
            event: text_cell("Event"),
            tool: text_cell("Tool"),
            pane: text_cell("Pane"),
            risk: text_cell("Risk"),
            decision: text_cell("Decision"),
            wait: sort_header(
                "hook-inspector-sort-wait",
                "Wait",
                Sort::LongestWait,
                state.sort == Sort::LongestWait,
            ),
        },
    )
    .flex_shrink_0()
    .border_b_1()
    .border_color(chrome_hairline(theme))
    .font(cap_font.clone())
    .text_size(size)
    .line_height(line_height)
    .text_color(theme.colors.apagado);

    let body = list(state.list.clone(), move |position, _, _| {
        let Some(row) = visible.get(position).and_then(|index| rows.get(*index)) else {
            return div().into_any_element();
        };
        let theme = &row_theme;
        let id = row.id;
        let pane = PaneRef::of(row, &labels, instance);
        let (_, month, day) = civil_date(row.created_at_ms / 86_400_000);
        let time = format!("{month:02}-{day:02} {}", clock(row.created_at_ms));
        // No decision colour reaches 4.5:1 on the selection fill; `papel` does.
        let decision_ink = if selected == Some(id) {
            theme.colors.papel
        } else {
            row.decision.ink(theme)
        };
        // A person's decision reads apart from an automatic one.
        let decision = div().text_color(decision_ink).child(match row.decision {
            Decision::None => SharedString::from(NOT_RECORDED),
            decision => match deciders.get(&id) {
                Some(by) => format!("{} · {}", decision.label(), decided_tag(*by)).into(),
                None => decision.label().into(),
            },
        });
        let hover = theme.colors.papel.alpha(0.06);
        let on_toggle = Rc::clone(&on_toggle);
        let mut line = table_line(
            columns,
            Cells {
                time: div()
                    .font(metric_font.clone())
                    .child(time)
                    .into_any_element(),
                agent: text_cell(row.agent.clone()),
                event: text_cell(row.event.clone()),
                tool: text_cell(
                    row.tool
                        .clone()
                        .unwrap_or_else(|| SharedString::from(NOT_RECORDED)),
                ),
                pane: text_cell(pane.short.clone()),
                risk: text_cell(row.risk.map_or(NOT_RECORDED, risk_label)),
                decision: decision.into_any_element(),
                wait: div()
                    .font(metric_font.clone())
                    .child(format_wait(row.wait_ms))
                    .into_any_element(),
            },
        )
        .id(("hook-inspector-row", position))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| on_toggle(id, window, cx));
        line = if selected == Some(id) {
            line.bg(theme.colors.dobra).text_color(theme.colors.papel)
        } else {
            line.hover(move |s| s.bg(hover))
        };
        let mut item = div()
            .w_full()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(chrome_hairline(theme))
            .font(cap_font.clone())
            .text_size(size)
            .line_height(line_height)
            .text_color(theme.colors.texto)
            .child(line);
        if expanded == Some(id) {
            item = item.child(render_detail(
                theme,
                row,
                deciders.get(&row.id).copied(),
                &pane,
                &detail_scroll,
                detail_height,
                &on_go,
            ));
        }
        item.into_any_element()
    })
    .size_full();

    div()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .child(header)
        .child(div().flex_1().min_h(px(0.0)).child(body))
        .into_any_element()
}

/// The body when there is no table to show.
fn render_message(
    theme: &TermothTheme,
    title: &'static str,
    hint: &'static str,
    action: Option<AnyElement>,
) -> AnyElement {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (cap_font, size, line_height) = caption_font(theme);
    let mut body = div()
        .flex_1()
        .min_h(px(0.0))
        .px(px(24.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .text_center()
        .child(
            div()
                .font(label_font)
                .text_size(label_size)
                .line_height(label_lh)
                .text_color(theme.colors.texto)
                .child(title),
        )
        .child(
            div()
                .font(cap_font)
                .text_size(size)
                .line_height(line_height)
                .text_color(theme.colors.apagado)
                .child(hint),
        );
    if let Some(action) = action {
        body = body.child(action);
    }
    body.into_any_element()
}

fn render_body(
    theme: &TermothTheme,
    model: &HookInspectorModel<'_>,
    actions: &HookInspectorActions,
    columns: Columns,
) -> AnyElement {
    let status = model.status;
    let state = model.state;
    if !status.connected {
        return render_message(
            theme,
            "Disconnected from the daemon",
            "Hook history returns when the daemon reconnects.",
            None,
        );
    }
    if state.rows.is_empty() {
        let (title, hint) = if status.load_failed {
            ("Could not load hook history", "Trying again shortly.")
        } else if status.loaded && !status.full_pending {
            (
                "No hook events yet",
                "Set up an agent hook in Settings, under Agents & approvals.",
            )
        } else {
            ("Loading hook history\u{2026}", "Asking the daemon.")
        };
        return render_message(theme, title, hint, None);
    }
    if state.has_no_match() {
        let on_clear = Rc::clone(&actions.on_clear_filters);
        let clear = button(
            theme,
            "hook-inspector-clear-empty",
            "Clear filters",
            false,
            true,
        )
        .on_click(move |_, window, cx| on_clear(window, cx));
        return render_message(
            theme,
            "No events match these filters",
            "Press Enter on the list to clear them.",
            Some(clear.into_any_element()),
        );
    }
    render_table(theme, model, actions, columns)
}

/// Renders the opaque Hook Inspector panel over a dimmed window.
#[must_use]
pub fn render_hook_inspector(
    theme: &TermothTheme,
    model: &HookInspectorModel<'_>,
    viewport_size: Size<Pixels>,
    actions: &HookInspectorActions,
) -> AnyElement {
    let state = model.state;
    let (label_font, _, _) = ui_label_font(theme);
    let (cap_font, size, line_height) = caption_font(theme);

    let viewport_w = f32::from(viewport_size.width);
    let viewport_h = f32::from(viewport_size.height);
    let width = (viewport_w - 32.0).clamp(320.0, 1120.0);
    let height = (viewport_h - 88.0).max(280.0);

    let status = model.status;
    let loading = if status.full_pending && !status.load_failed && !state.rows.is_empty() {
        " · loading all"
    } else {
        ""
    };
    let count = format!(
        "{} of {} events{loading}",
        state.visible.len(),
        state.rows.len()
    );
    let on_close = Rc::clone(&actions.on_dismiss);
    let header = div()
        .w_full()
        .flex_shrink_0()
        .px(px(12.0))
        .py(px(10.0))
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
                .gap(px(10.0))
                .child(
                    div()
                        .font(label_font)
                        .text_size(px(14.0))
                        .line_height(px(20.0))
                        .text_color(theme.colors.papel)
                        .child("Hook Inspector"),
                )
                .child(
                    div()
                        .font(cap_font.clone())
                        .text_size(size)
                        .line_height(line_height)
                        .text_color(theme.colors.apagado)
                        .child(count),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(keycap_badge(
                    theme,
                    format_secondary_shift_shortcut(HOOK_INSPECTOR_KEY),
                ))
                .child(
                    button(theme, "hook-inspector-close", "Close (Esc)", false, true)
                        .on_click(move |_, window, cx| on_close(window, cx)),
                ),
        );

    let (note, tone) = status.note(!state.rows.is_empty());
    let note_ink = match tone {
        NoteTone::Quiet => theme.colors.apagado,
        NoteTone::Warning => theme.colors.cursor,
        NoteTone::Error => theme.colors.erro,
    };
    // Side by side when both fit, else stacked at a height that holds a wrapped note.
    let wide = width >= 1000.0;
    let hint = if cfg!(target_os = "macos") {
        "Tab filters · Enter detail · Shift+↑↓ read it · ⌘Enter pane"
    } else {
        "Tab filters · Enter detail · Shift+↑↓ read it · Ctrl+Enter pane"
    };
    let mut footer = div()
        .w_full()
        .flex_shrink_0()
        .h(px(if wide { 28.0 } else { 46.0 }))
        .px(px(12.0))
        .flex()
        .gap(px(if wide { 12.0 } else { 0.0 }))
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .font(cap_font)
        .text_size(size)
        .line_height(line_height);
    footer = if wide {
        footer.flex_row().items_center().justify_between()
    } else {
        footer.flex_col().justify_center()
    };
    let mut note = div().min_w(px(0.0)).text_color(note_ink).child(note);
    if wide {
        note = note.flex_1();
    }
    footer = footer.child(note);
    if width >= 560.0 {
        footer = footer.child(
            div()
                .flex_shrink_0()
                .text_color(theme.colors.apagado)
                .child(hint),
        );
    }

    let card = div()
        .id("termoth-hook-inspector-card")
        .w(px(width))
        .h(px(height))
        .max_w_full()
        .max_h_full()
        .flex()
        .flex_col()
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(theme.geometry.radius_overlay)
        .shadow(theme.overlay_shadows())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header)
        .child(render_filter_bar(theme, state, actions))
        .child(render_body(
            theme,
            model,
            actions,
            Columns::for_width(width),
        ))
        .child(footer);

    let card = if state.animate_enter && !theme.source.reduced_motion {
        card.with_animation(
            ("hook-inspector-enter", state.generation),
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            |el, t| el.mt(px(4.0 * (1.0 - t))).opacity(t),
        )
        .into_any_element()
    } else {
        card.into_any_element()
    };

    let on_scrim = Rc::clone(&actions.on_dismiss);
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .pt(px(52.0))
        .pb(px(36.0))
        .px(px(16.0))
        .flex()
        .justify_center()
        .items_start()
        .bg(theme.colors.noite.alpha(0.55))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_scrim(window, cx);
        })
        .child(card)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use termoth_protocol::HookEventSummary;

    use super::*;

    fn row(id: u64, agent: &str, outcome: Option<&str>, wait_ms: Option<u64>) -> InspectorRow {
        InspectorRow::from_entry(&HookHistoryEntry {
            event: HookEventSummary {
                hook_event_id: id,
                pane_id: Some(PaneId(1)),
                hook_name: format!("{agent}:PreToolUse"),
                agent_kind: agent.to_owned(),
                detail: "Bash: build".to_owned(),
                outcome: outcome.map(str::to_owned),
                exit_code: None,
                duration_ms: wait_ms,
                created_at_ms: id * 1_000,
            },
            instance_id: Some(1),
            tool: None,
            risk_level: None,
            detail_kind: HookDetailKind::Command,
        })
    }

    #[test]
    fn approvals_only_keeps_decided_events_in_a_flood() {
        let mut rows = vec![row(1, "claude", Some("denied"), Some(10))];
        rows.extend((2..200).map(|id| row(id, "claude", None, None)));
        let filters = Filters {
            approvals_only: true,
            ..Filters::default()
        };
        assert_eq!(
            visible_rows(&rows, &filters, Sort::Newest, &HashMap::new(), None),
            vec![0]
        );
    }

    #[test]
    fn filters_combine_and_sorts_order_rows() {
        let rows = vec![
            row(1, "claude", Some("approved"), Some(900)),
            row(2, "codex", Some("approved"), Some(5)),
            row(3, "claude", Some("timed_out"), None),
        ];
        let labels = HashMap::from([(PaneId(1), SharedString::from("api server"))]);
        let filters = Filters {
            text: "API".to_owned(),
            agent: Some(SharedString::from("claude")),
            ..Filters::default()
        };
        assert_eq!(
            visible_rows(&rows, &filters, Sort::Newest, &labels, Some(1)),
            vec![2, 0]
        );
        assert_eq!(
            visible_rows(&rows, &filters, Sort::Oldest, &labels, Some(1)),
            vec![0, 2]
        );
        assert_eq!(
            visible_rows(
                &rows,
                &Filters::default(),
                Sort::LongestWait,
                &labels,
                Some(1)
            ),
            vec![0, 1, 2]
        );
    }
}
