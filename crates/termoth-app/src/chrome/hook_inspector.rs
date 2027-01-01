//! Hook Inspector: the history of agent hook events, in its own wide opaque panel.
//!
//! Filtering, sorting and selection are pure functions over [`InspectorRow`]. Rows are built
//! from events that were already redacted when they arrived from the daemon. The list is
//! virtualised, and the selection is an event id so that new rows never move it.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Hsla, InteractiveElement, IntoElement, ListAlignment,
    ListOffset, ListState, MouseButton, ParentElement, Pixels, SharedString, Size,
    StatefulInteractiveElement, Styled, div, ease_out_quint, list, px,
};
use termoth_protocol::{HookEventSummary, PaneId};
use termoth_ui::TermothTheme;

use crate::chrome::{
    UiAction, UiCallback, bounded_utf8_prefix, caption_font, chrome_hairline,
    format_secondary_shift_shortcut, is_disallowed_ui_char, keycap_badge, mono_metric_font,
    overlay_hairline, ui_label_font,
};

/// Key that opens the inspector, combined with the secondary-shift modifier.
pub const HOOK_INSPECTOR_KEY: &str = "H";

/// Shown when the daemon kept no command text for an event.
const COMMAND_NOT_KEPT: &str = "Command not kept";
const NOT_RECORDED: &str = "\u{2014}";
const MAX_QUERY_CHARS: usize = 128;
const ROW_HEIGHT: f32 = 28.0;
/// Rows kept below an expanded row so that its detail stays on screen.
const DETAIL_ROWS: usize = 6;

/// Tool names that the hook bridge puts at the start of an event summary.
const KNOWN_TOOLS: [&str; 16] = [
    "Agent",
    "Bash",
    "Edit",
    "Glob",
    "Grep",
    "LS",
    "MultiEdit",
    "NotebookEdit",
    "Read",
    "Task",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
    "Write",
    "apply_patch",
    "shell",
];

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
    const FILTERS: [Self; 5] = [
        Self::Approved,
        Self::Denied,
        Self::Expired,
        Self::Superseded,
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

/// One event, prepared for the panel.
///
/// Free text is left out of [`fmt::Debug`] so that logs never carry hook payloads.
#[derive(Clone, PartialEq, Eq)]
pub struct InspectorRow {
    pub id: u64,
    pub pane_id: Option<PaneId>,
    pub created_at_ms: u64,
    pub wait_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub agent: SharedString,
    pub event: SharedString,
    pub tool: Option<SharedString>,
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

/// Reads the tool name from a summary such as `Bash: ls` or `PreToolUse Bash`.
fn tool_from_summary<'a>(event: &str, detail: &'a str) -> Option<&'a str> {
    let mut words = detail.split([' ', ':']).filter(|word| !word.is_empty());
    let first = words.next()?;
    let word = if first == event { words.next()? } else { first };
    KNOWN_TOOLS.contains(&word).then_some(word)
}

impl InspectorRow {
    /// Builds a row from an event whose text was already redacted.
    #[must_use]
    pub fn from_event(event: &HookEventSummary) -> Self {
        let name = event
            .hook_name
            .split_once(':')
            .map_or(event.hook_name.as_str(), |(_, name)| name);
        let agent = event.agent_kind.trim();
        let agent = if agent.is_empty() { "agent" } else { agent };
        let detail = event.detail.trim();
        let tool = tool_from_summary(name, detail);
        let decision = Decision::from_stored(event.outcome.as_deref());
        let pane = event
            .pane_id
            .map_or_else(String::new, |id| format!("pane {}", id.0));
        let haystack = format!(
            "{agent}\n{name}\n{detail}\n{}\n{pane}",
            tool.unwrap_or_default()
        )
        .to_lowercase();
        Self {
            id: event.hook_event_id,
            pane_id: event.pane_id,
            created_at_ms: event.created_at_ms,
            wait_ms: event.duration_ms,
            exit_code: event.exit_code,
            agent: SharedString::from(agent.to_owned()),
            event: SharedString::from(name.to_owned()),
            tool: tool.map(|t| SharedString::from(t.to_owned())),
            detail: SharedString::from(detail.to_owned()),
            decision,
            haystack,
        }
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
pub fn visible_rows(
    rows: &[InspectorRow],
    filters: &Filters,
    sort: Sort,
    pane_labels: &HashMap<PaneId, SharedString>,
) -> Vec<usize> {
    let needle = filters.text.trim().to_lowercase();
    let mut matching: Vec<(usize, &InspectorRow)> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            let label = row.pane_id.and_then(|id| pane_labels.get(&id));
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
    rows: Rc<Vec<InspectorRow>>,
    visible: Rc<Vec<usize>>,
    pub filters: Filters,
    pub sort: Sort,
    pub focus: InspectorFocus,
    selected: Option<u64>,
    expanded: Option<u64>,
    pub generation: u64,
    pub animate_enter: bool,
    list: ListState,
}

impl Default for HookInspectorState {
    fn default() -> Self {
        Self {
            rows: Rc::default(),
            visible: Rc::default(),
            filters: Filters::default(),
            sort: Sort::default(),
            focus: InspectorFocus::default(),
            selected: None,
            expanded: None,
            generation: 0,
            animate_enter: false,
            list: ListState::new(0, ListAlignment::Top, px(ROW_HEIGHT * 8.0)),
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

    #[must_use]
    pub fn selected_row(&self) -> Option<&InspectorRow> {
        let id = self.selected?;
        self.rows.iter().find(|row| row.id == id)
    }

    fn visible_id(&self, position: usize) -> Option<u64> {
        let index = *self.visible.get(position)?;
        self.rows.get(index).map(|row| row.id)
    }

    fn position_of(&self, id: Option<u64>) -> Option<usize> {
        let id = id?;
        (0..self.visible.len()).find(|at| self.visible_id(*at) == Some(id))
    }

    /// Takes a new snapshot. The first visible row stays where it is, unless the list is at the
    /// top with nothing selected, where it follows the newest events.
    pub fn set_events(
        &mut self,
        events: &[HookEventSummary],
        pane_labels: &HashMap<PaneId, SharedString>,
    ) {
        let unchanged = events.len() == self.rows.len()
            && events
                .iter()
                .zip(self.rows.iter())
                .all(|(e, r)| e.hook_event_id == r.id && e.created_at_ms == r.created_at_ms);
        if unchanged {
            return;
        }
        let top = self.list.logical_scroll_top();
        let follows = top.item_ix == 0
            && top.offset_in_item == px(0.0)
            && self.selected.is_none()
            && self.expanded.is_none();
        let anchor = self.visible_id(top.item_ix);

        self.rows = Rc::new(events.iter().map(InspectorRow::from_event).collect());
        self.visible = Rc::new(visible_rows(
            &self.rows,
            &self.filters,
            self.sort,
            pane_labels,
        ));
        self.list.reset(self.visible.len());
        if !follows && let Some(item_ix) = self.position_of(anchor) {
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: top.offset_in_item,
            });
        }
    }

    /// Applies changed filters or sort order, keeping the selected row in view.
    pub fn apply_filters(&mut self, pane_labels: &HashMap<PaneId, SharedString>) {
        self.visible = Rc::new(visible_rows(
            &self.rows,
            &self.filters,
            self.sort,
            pane_labels,
        ));
        self.list.reset(self.visible.len());
        if let Some(item_ix) = self.position_of(self.selected) {
            self.list.scroll_to(ListOffset {
                item_ix: item_ix.saturating_sub(2),
                offset_in_item: px(0.0),
            });
        }
    }

    /// Rows that fit below the current scroll position.
    fn page(&self) -> usize {
        let bottom = self.list.viewport_bounds().bottom();
        (self.list.logical_scroll_top().item_ix..self.visible.len())
            .take_while(|at| {
                self.list
                    .bounds_for_item(*at)
                    .is_some_and(|bounds| bounds.bottom() <= bottom)
            })
            .count()
            .max(1)
    }

    pub fn move_selection(&mut self, step: SelectionMove) {
        let page = self.page();
        let step = match step {
            SelectionMove::Up(0) => SelectionMove::Up(page),
            SelectionMove::Down(0) => SelectionMove::Down(page),
            other => other,
        };
        let current = self.position_of(self.selected);
        let Some(at) = moved_position(self.visible.len(), current, step) else {
            return;
        };
        self.selected = self.visible_id(at);
        self.focus = InspectorFocus::List;
        let top = self.list.logical_scroll_top();
        let target = if at <= top.item_ix {
            Some(at)
        } else if at >= top.item_ix + page {
            Some(at + 1 - page)
        } else {
            None
        };
        if let Some(item_ix) = target {
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.0),
            });
        }
    }

    fn remeasure(&self, id: Option<u64>) {
        if let Some(at) = self.position_of(id) {
            self.list.remeasure_items(at..at + 1);
        }
    }

    /// Opens or closes the inline detail of `id`.
    pub fn toggle_detail(&mut self, id: u64) {
        let page = self.page();
        let before = self.expanded;
        self.selected = Some(id);
        self.expanded = (before != Some(id)).then_some(id);
        self.remeasure(before);
        self.remeasure(Some(id));
        let top = self.list.logical_scroll_top().item_ix;
        if self.expanded.is_some()
            && let Some(at) = self.position_of(self.expanded)
            && at + DETAIL_ROWS > top + page
        {
            self.list.scroll_to(ListOffset {
                item_ix: at.saturating_sub(page.saturating_sub(DETAIL_ROWS)),
                offset_in_item: px(0.0),
            });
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

    fn distinct(&self, field: impl Fn(&InspectorRow) -> SharedString) -> Vec<SharedString> {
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
    /// The daemon returned as many rows as were asked for, so older ones exist or may exist.
    pub truncated: bool,
}

#[derive(Debug)]
pub struct HookInspectorModel<'a> {
    pub state: &'a HookInspectorState,
    pub status: HistoryStatus,
    /// Titles of the panes that are still open.
    pub pane_labels: HashMap<PaneId, SharedString>,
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
        line = line.child(fixed(40.0, cells.risk));
    }
    line = line.child(fixed(84.0, cells.decision));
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

fn render_detail(
    theme: &TermothTheme,
    row: &InspectorRow,
    pane_label: Option<&SharedString>,
    on_go_to_pane: &UiCallback<PaneId>,
) -> gpui::Div {
    let (cap_font, size, line_height) = caption_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    let (year, month, day) = civil_date(row.created_at_ms / 86_400_000);

    let decision = match row.decision {
        Decision::None => "No decision recorded: this event asked for no approval.".to_owned(),
        decision => format!(
            "Stored decision: {}. This is what Termoth recorded, not proof that the agent received it.",
            decision.label()
        ),
    };
    let pane = match (row.pane_id, pane_label) {
        (Some(id), Some(label)) => format!("Pane {} ({label})", id.0),
        (Some(id), None) => format!("Pane {} is no longer open", id.0),
        (None, _) => "No pane recorded".to_owned(),
    };
    let exit = row
        .exit_code
        .map_or_else(String::new, |code| format!(" · Exit code {code}"));
    let facts = format!(
        "{year}-{month:02}-{day:02} {} UTC · Tool: {} · Risk: not recorded · Wait: {}{exit}",
        clock(row.created_at_ms),
        row.tool.as_deref().unwrap_or(NOT_RECORDED),
        format_wait(row.wait_ms),
    );
    let command = if row.detail.is_empty() {
        div()
            .text_color(theme.colors.apagado)
            .child(COMMAND_NOT_KEPT)
    } else {
        div()
            .text_color(theme.colors.texto)
            .font(metric_font)
            .text_size(metric_size)
            .line_height(metric_lh)
            .child(row.detail.clone())
    };

    let live_pane = row.pane_id.filter(|_| pane_label.is_some());
    let mut go = button(
        theme,
        "hook-inspector-go-to-pane",
        "Go to pane",
        false,
        live_pane.is_some(),
    );
    if let Some(pane_id) = live_pane {
        let on_go = Rc::clone(on_go_to_pane);
        go = go.on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_go(pane_id, window, cx);
        });
    }

    div()
        .w_full()
        .px(px(12.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .bg(theme.colors.noite)
        .font(cap_font)
        .text_size(size)
        .line_height(line_height)
        .text_color(theme.colors.apagado)
        .child(command)
        .child(facts)
        .child(decision)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(go)
                .child(div().flex_1().min_w(px(0.0)).child(pane)),
        )
        .child("Pane numbers restart with the daemon, so an old event may name a newer terminal.")
}

fn render_table(
    theme: &TermothTheme,
    model: &HookInspectorModel<'_>,
    actions: &HookInspectorActions,
    columns: Columns,
) -> AnyElement {
    let state = model.state;
    let rows = Rc::clone(&state.rows);
    let visible = Rc::clone(&state.visible);
    let labels = model.pane_labels.clone();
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
        let pane_label = row.pane_id.and_then(|pane| labels.get(&pane));
        let pane = match (row.pane_id, pane_label) {
            (_, Some(label)) => label.clone(),
            (Some(pane), None) => SharedString::from(format!("Pane {} closed", pane.0)),
            (None, None) => SharedString::from(NOT_RECORDED),
        };
        let (_, month, day) = civil_date(row.created_at_ms / 86_400_000);
        let time = format!("{month:02}-{day:02} {}", clock(row.created_at_ms));
        let decision = match row.decision {
            Decision::None => div().text_color(theme.colors.apagado).child(NOT_RECORDED),
            decision => div()
                .text_color(decision.ink(theme))
                .child(decision.label()),
        };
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
                pane: text_cell(pane),
                risk: text_cell(NOT_RECORDED),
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
            item = item.child(render_detail(theme, row, pane_label, &on_go));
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
        } else if status.loaded {
            (
                "No hook events yet",
                "Set up an agent hook in Settings, under Hooks.",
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

    let count = format!("{} of {} events", state.visible.len(), state.rows.len());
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

    let status = model.status;
    let (note, note_ink) = if status.load_failed && !state.rows.is_empty() {
        (
            "Could not refresh hook history. These rows may be out of date.",
            theme.colors.erro,
        )
    } else if status.truncated {
        (
            "History is cut at the newest events. Older approvals are not shown.",
            theme.colors.cursor,
        )
    } else {
        (
            "Decision is what Termoth recorded, not proof of delivery.",
            theme.colors.apagado,
        )
    };
    let footer = div()
        .w_full()
        .flex_shrink_0()
        .h(px(28.0))
        .px(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .font(cap_font)
        .text_size(size)
        .line_height(line_height)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_color(note_ink)
                .child(note),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_color(theme.colors.apagado)
                .child(if cfg!(target_os = "macos") {
                    "Tab filters · Enter detail · ⌘Enter pane"
                } else {
                    "Tab filters · Enter detail · Ctrl+Enter pane"
                }),
        );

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
    use super::*;

    fn row(id: u64, agent: &str, outcome: Option<&str>, wait_ms: Option<u64>) -> InspectorRow {
        InspectorRow::from_event(&HookEventSummary {
            hook_event_id: id,
            pane_id: Some(PaneId(1)),
            hook_name: format!("{agent}:PreToolUse"),
            agent_kind: agent.to_owned(),
            detail: "Bash: build".to_owned(),
            outcome: outcome.map(str::to_owned),
            exit_code: None,
            duration_ms: wait_ms,
            created_at_ms: id * 1_000,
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
            visible_rows(&rows, &filters, Sort::Newest, &HashMap::new()),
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
            visible_rows(&rows, &filters, Sort::Newest, &labels),
            vec![2, 0]
        );
        assert_eq!(
            visible_rows(&rows, &filters, Sort::Oldest, &labels),
            vec![0, 2]
        );
        assert_eq!(
            visible_rows(&rows, &Filters::default(), Sort::LongestWait, &labels),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn the_selection_follows_its_event_when_rows_arrive() {
        let event = |id: u64| HookEventSummary {
            hook_event_id: id,
            pane_id: None,
            hook_name: "claude:Stop".to_owned(),
            agent_kind: "claude".to_owned(),
            detail: String::new(),
            outcome: None,
            exit_code: None,
            duration_ms: None,
            created_at_ms: id,
        };
        let labels = HashMap::new();
        let mut state = HookInspectorState::default();
        state.set_events(&[event(2), event(1)], &labels);
        state.move_selection(SelectionMove::Last);
        state.set_events(&[event(3), event(2), event(1)], &labels);
        assert_eq!(state.selected_row().map(|r| r.id), Some(1));
    }

    #[test]
    fn selection_moves_stay_inside_the_list() {
        assert_eq!(moved_position(0, None, SelectionMove::Down(1)), None);
        assert_eq!(moved_position(3, None, SelectionMove::Down(1)), Some(0));
        assert_eq!(moved_position(3, Some(2), SelectionMove::Down(5)), Some(2));
        assert_eq!(moved_position(3, Some(0), SelectionMove::Up(1)), Some(0));
    }
}
