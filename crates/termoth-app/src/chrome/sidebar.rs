use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Bounds, BoxShadow, ClickEvent,
    DispatchPhase, Div, FontWeight, InteractiveElement, IntoElement, LineCap, LineJoin,
    MouseButton, MouseDownEvent, MouseUpEvent, ParentElement, PathBuilder, PathStyle, Pixels,
    Point, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, StrokeOptions, Styled,
    Window, canvas, div, ease_out_quint, fill, point, prelude::FluentBuilder as _, px, size,
};
use termoth_protocol::PaneId;
use termoth_theme::{CursorState, WorkspaceColor};
use termoth_ui::layout::{ProjectId, TabId};
use termoth_ui::{SessionBadgeKind, TermothTheme, mono_font};

use crate::chrome::accordion::Accordion;
use crate::chrome::click_sequence::{ClickSequence, ClickTarget, PressClaim};
use crate::chrome::drag_preview::{
    DragPreviewView, DraggedTab, DraggedWorkspace, DraggedWorkspaceTabPreview,
    MAX_WORKSPACE_DRAG_PREVIEW_TABS, is_in_center_drop_band,
};
use crate::chrome::{
    InlineRenameState, RenameSurface, RenameTarget, SanitizedGitSummary, UiAction, UiCallback,
    UiCallback2, UiCallback3, aggregate_cursor_state, blend_hsla, caption_font, chrome_hairline,
    format_secondary_shift_shortcut, idle_mark, mono_metric_font, overlay_hairline,
    quiet_session_badge_with_status, render_inline_rename_input, session_glyph_with_status,
    text_tooltip, ui_body_font, ui_label_font, ui_semibold_font, workspace_accent,
    workspace_active_muted, workspace_active_surface, workspace_branch_ink, workspace_error_ink,
    workspace_glyph_ink, workspace_hover_surface, workspace_muted, workspace_rail,
    workspace_section_surface,
};

/// Live vertical drag-move geometry when a dragged workspace hovers over another section.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SidebarWorkspaceDragMove {
    pub dragged_project_id: ProjectId,
    pub target_index: usize,
    pub pointer_y: f32,
    pub bounds_top: f32,
    pub bounds_height: f32,
}

/// Live vertical drag-move geometry when a dragged tab hovers over a sidebar tab row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SidebarTabDragMove {
    pub dragged_tab_id: TabId,
    pub target_project_id: ProjectId,
    pub target_index: usize,
    pub pointer_y: f32,
    pub bounds_top: f32,
    pub bounds_height: f32,
}

/// Pane leaf summary displayed beneath a split tab in the sidebar tree.
#[derive(Debug, Clone)]
pub struct SidebarPaneItem {
    pub id: PaneId,
    pub label: SharedString,
    pub badge: SessionBadgeKind,
    pub active: bool,
    pub cursor_state: CursorState,
}

/// What a tab row says while a pane of it waits for the person.
#[derive(Debug, Clone)]
pub struct SidebarWaiting {
    /// The pane of the tab that has waited longest.
    pub pane_id: PaneId,
    pub label: &'static str,
    pub age: Option<SharedString>,
}

/// Tab entry displayed beneath a workspace section in the sidebar.
#[derive(Debug, Clone)]
pub struct SidebarTabItem {
    pub id: TabId,
    pub title: SharedString,
    pub subline_branch: Option<SharedString>,
    pub subline_detail: SharedString,
    pub badge: SessionBadgeKind,
    pub pinned: bool,
    pub shortcut_hint: Option<SharedString>,
    pub active: bool,
    pub hovered: bool,
    pub cursor_state: CursorState,
    pub waiting: Option<SidebarWaiting>,
    pub panes: Vec<SidebarPaneItem>,
}

/// Workspace accordion section rendered inside the collapsible, resizable sidebar.
#[derive(Debug, Clone)]
pub struct SidebarProjectItem {
    pub id: ProjectId,
    pub name: SharedString,
    pub color: WorkspaceColor,
    pub collapsed: bool,
    /// `false` once a collapsed section has settled, so its rows are not built.
    pub body_mounted: bool,
    pub active: bool,
    pub hovered: bool,
    pub git: Option<SanitizedGitSummary>,
    pub tabs: Vec<SidebarTabItem>,
    /// Its processes are being read before it closes.
    pub closing: bool,
}

/// Callbacks wired from the sidebar back into `WorkspaceView`.
pub struct SidebarActions {
    pub on_toggle_collapse_project: UiCallback<ProjectId>,
    pub on_close_project: UiCallback<ProjectId>,
    pub on_start_drag_workspace: UiCallback<ProjectId>,
    pub on_drag_move_workspace: UiCallback<SidebarWorkspaceDragMove>,
    pub on_drag_workspace_to_end: UiCallback<ProjectId>,
    /// Click sequence shared across renders, see [`ClickSequence`].
    pub clicks: Rc<Cell<ClickSequence>>,
    /// Every press on the sidebar, before the element under the pointer handles it.
    pub on_press: UiAction,
    /// Double-click that began on a workspace name; `true` reverses the first click's toggle.
    pub on_double_click_workspace_name: UiCallback2<ProjectId, bool>,
    pub on_open_workspace_menu: UiCallback2<ProjectId, Point<Pixels>>,
    pub on_hover_project: UiCallback2<ProjectId, bool>,
    pub on_select_tab: UiCallback2<ProjectId, TabId>,
    pub on_close_tab: UiCallback<TabId>,
    pub on_toggle_pin_tab: UiCallback<TabId>,
    pub on_start_drag_tab: UiCallback<TabId>,
    pub on_drag_move_tab: UiCallback<SidebarTabDragMove>,
    pub on_drag_enter_section: UiCallback2<TabId, ProjectId>,
    pub on_finish_drag: UiAction,
    pub on_start_rename_tab: UiCallback<TabId>,
    pub on_open_tab_menu: UiCallback3<ProjectId, TabId, Point<Pixels>>,
    pub on_hover_tab: UiCallback2<TabId, bool>,
    pub on_select_pane: UiCallback<PaneId>,
    pub on_start_rename_pane: UiCallback<PaneId>,
    pub on_open_pane_menu: UiCallback3<TabId, PaneId, Point<Pixels>>,
    pub on_new_tab_in_project: UiCallback<ProjectId>,
    pub on_next_waiting: UiCallback<ProjectId>,
    pub on_jump_waiting: UiCallback<PaneId>,
    pub list_scroll: ScrollHandle,
    /// The person scrolled the list.
    pub on_scroll_list: UiAction,
    pub on_new_workspace: UiAction,
    pub on_quick_terminal: UiAction,
    pub on_dismiss_rename: UiAction,
}

impl std::fmt::Debug for SidebarActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidebarActions").finish_non_exhaustive()
    }
}

/// Wires a sidebar button or row: its press is recorded in the click sequence, and its click runs
/// only if the sequence accepts it. The action learns whether the press was a repeated click.
fn sequenced_click(
    element: Stateful<Div>,
    actions: &SidebarActions,
    target: ClickTarget,
    action: impl Fn(&ClickEvent, bool, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let press_clicks = Rc::clone(&actions.clicks);
    let release_clicks = Rc::clone(&actions.clicks);
    let on_dismiss = Rc::clone(&actions.on_dismiss_rename);
    element
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            press_clicks.set(press_clicks.get().press(target));
            on_dismiss(window, cx);
        })
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            // A keyboard click has no press, so it is always a single click.
            let clicks = release_clicks.get();
            if ev.is_keyboard() || clicks.accepts(target) {
                action(ev, !ev.is_keyboard() && clicks.is_repeat(), window, cx);
            }
        })
}

/// Crisp pure-GPUI geometric collapse chevron (`10×10px`, `1.5px` rounded stroke) centered
/// mathematically on the parent slot midline with zero font-metric sag.
fn render_collapse_chevron(collapsed: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
            let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
            if !cx.is_finite() || !cy.is_finite() {
                return;
            }
            let stroke_color = window.text_style().color;
            let mut builder =
                PathBuilder::stroke(px(1.5)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: 1.5,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    miter_limit: 4.0,
                }));
            if collapsed {
                builder.move_to(point(px(cx - 1.5), px(cy - 3.5)));
                builder.line_to(point(px(cx + 2.0), px(cy)));
                builder.line_to(point(px(cx - 1.5), px(cy + 3.5)));
            } else {
                builder.move_to(point(px(cx - 3.5), px(cy - 1.75)));
                builder.line_to(point(px(cx), px(cy + 1.75)));
                builder.line_to(point(px(cx + 3.5), px(cy - 1.75)));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, stroke_color);
            }
        },
    )
    .w(px(CHEVRON_SIZE))
    .h(px(CHEVRON_SIZE))
    .flex_shrink_0()
}

#[derive(Debug, Clone, Copy)]
enum HeaderGlyph {
    Close,
    Menu,
    Add,
}

/// Header action marks drawn as geometry, because font metrics put `× ⋮ +` on three different
/// axes. Takes the button's text color, so hover styles apply.
fn render_header_glyph(glyph: HeaderGlyph) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
            let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
            if !cx.is_finite() || !cy.is_finite() {
                return;
            }
            let color = window.text_style().color;
            let segments: [((f32, f32), (f32, f32)); 2] = match glyph {
                HeaderGlyph::Close => [
                    ((-2.75, -2.75), (2.75, 2.75)),
                    ((-2.75, 2.75), (2.75, -2.75)),
                ],
                HeaderGlyph::Add => [
                    ((-ADD_GLYPH_ARM, 0.0), (ADD_GLYPH_ARM, 0.0)),
                    ((0.0, -ADD_GLYPH_ARM), (0.0, ADD_GLYPH_ARM)),
                ],
                HeaderGlyph::Menu => {
                    for dy in [-3.25, 0.0, 3.25] {
                        let dot = Bounds::new(
                            point(px(cx - 1.0), px(cy + dy - 1.0)),
                            size(px(2.0), px(2.0)),
                        );
                        window.paint_quad(fill(dot, color).corner_radii(px(1.0)));
                    }
                    return;
                }
            };
            let mut builder =
                PathBuilder::stroke(px(1.5)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: 1.5,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    miter_limit: 4.0,
                }));
            for ((x0, y0), (x1, y1)) in segments {
                builder.move_to(point(px(cx + x0), px(cy + y0)));
                builder.line_to(point(px(cx + x1), px(cy + y1)));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(CHEVRON_SIZE))
    .h(px(CHEVRON_SIZE))
    .flex_shrink_0()
}

const SECTION_HEADER_HEIGHT: f32 = 30.0;
const BODY_TOP_PADDING: f32 = 2.0;
const SUBLINE_HEIGHT: f32 = 18.0;
const TAB_ROW_HEIGHT: f32 = 46.0;
const PANE_ROW_HEIGHT: f32 = 26.0;
const EMPTY_ROW_HEIGHT: f32 = 36.0;
const ROW_GAP: f32 = 3.0;
/// Narrower than this, the header button is only its `+`, so the waiting marker fits beside it.
const FULL_NEW_WORKSPACE_MIN_WIDTH: f32 = 244.0;
/// Room under the list for its marker, kept while empty so the list never moves.
const WAITING_STRIP_HEIGHT: f32 = 20.0;
/// Side padding of the `WORKSPACES` header.
const HEADER_SIDE_PAD: f32 = 15.0;
/// The header button when it is only its `+`.
const NEW_WS_BUTTON_WIDTH: f32 = 24.0;

const HEADER_PAD_LEFT: f32 = 6.0;
const HEADER_PAD_RIGHT: f32 = 3.0;
const HEADER_GAP: f32 = 6.0;
const CHEVRON_SIZE: f32 = 10.0;
pub(crate) const COLOR_DOT_SIZE: f32 = 6.0;
// Painted larger than its layout slot, so the name and git columns stay where they are.
pub(crate) const COLOR_DOT_PAINT: f32 = 8.0;
const ACTION_SIZE: f32 = 20.0;
const HOVER_ACTION_GAP: f32 = 2.0;
/// The `× ⋮` pill a hovered header floats over the end of its title.
const HOVER_PILL_WIDTH: f32 = ACTION_SIZE * 2.0 + HOVER_ACTION_GAP;
/// Half the drawn width of the header `+`.
const ADD_GLYPH_ARM: f32 = 3.75;
const GIT_ICON_SLOT: f32 = 12.0;
/// The git subline follows the header spine: icon centered under the color dot and text on the
/// name's x. It is left-packed and never runs past the right edge of the `+`.
const COLOR_DOT_CENTER: f32 = HEADER_PAD_LEFT + CHEVRON_SIZE + HEADER_GAP + COLOR_DOT_SIZE / 2.0;
const NAME_X: f32 = COLOR_DOT_CENTER + COLOR_DOT_SIZE / 2.0 + HEADER_GAP;
const GIT_PAD_LEFT: f32 = COLOR_DOT_CENTER - GIT_ICON_SLOT / 2.0;
const GIT_ICON_GAP: f32 = NAME_X - GIT_PAD_LEFT - GIT_ICON_SLOT;
const ACTION_INSET: f32 = HEADER_PAD_RIGHT + ACTION_SIZE / 2.0 - ADD_GLYPH_ARM;
const SECTION_BORDER_WIDTH: f32 = 1.0;
pub(crate) const RAIL_WIDTH: f32 = 3.0;
pub(crate) const RAIL_GAP: f32 = 3.0;
/// The rail is drawn over the section border, so only the rest of it takes room beside the rows.
const RAIL_SPACE: f32 = RAIL_WIDTH - SECTION_BORDER_WIDTH;
/// Padding right of and below the tab rows which, with the section border, leaves them the same
/// `RAIL_GAP` they keep from the rail.
pub(crate) const ROW_INSET: f32 = RAIL_GAP - SECTION_BORDER_WIDTH;
/// Horizontal padding of a tab row. The left side adds the border the row reaches under the rail
/// and the right side gives back the inset, so content stays put.
pub(crate) const TAB_ROW_PAD_LEFT: f32 = 7.0 + SECTION_BORDER_WIDTH;
pub(crate) const TAB_ROW_PAD_RIGHT: f32 = 7.0 - ROW_INSET;
/// A workspace rail drawn as the left edge of its block: a left border sharing the block's
/// radius, so it follows the bottom corner exactly. The caller places it on the block's outer
/// left and bottom edges, at least two radii tall.
pub(crate) fn workspace_edge(theme: &TermothTheme, color: WorkspaceColor) -> Div {
    let radius = theme.geometry.radius_control;
    div()
        .absolute()
        .left_0()
        .w(radius * 2.0)
        .rounded_bl(radius)
        .rounded_tl(px(RAIL_WIDTH / 2.0))
        .border_l(px(RAIL_WIDTH))
        .border_color(workspace_rail(theme, color))
}

/// Right seam of the sidebar drawer, taken out of the configured sidebar width.
pub const SIDEBAR_HAIRLINE_WIDTH: f32 = 1.0;

/// Laid-out width of a workspace section, shared with its drag preview.
#[must_use]
pub fn sidebar_section_width(theme: &TermothTheme) -> Pixels {
    theme.geometry.sidebar_width - theme.geometry.spacing_sm * 2.0 - px(SIDEBAR_HAIRLINE_WIDTH)
}

/// Laid-out width of a tab row, shared with its drag preview.
#[must_use]
pub fn sidebar_tab_row_width(theme: &TermothTheme) -> Pixels {
    sidebar_section_width(theme)
        - px(SECTION_BORDER_WIDTH * 2.0 + RAIL_SPACE + RAIL_GAP + ROW_INSET)
}

/// Laid-out height of a section's tab list, including split sub-pane rows.
fn tab_list_height(tabs: &[SidebarTabItem]) -> f32 {
    if tabs.is_empty() {
        return EMPTY_ROW_HEIGHT;
    }
    let mut height = -ROW_GAP;
    for tab in tabs {
        height += ROW_GAP + TAB_ROW_HEIGHT;
        if tab.panes.len() > 1 {
            for _ in &tab.panes {
                height += ROW_GAP + PANE_ROW_HEIGHT;
            }
        }
    }
    height
}

/// Attention hidden inside a collapsed section, ranked like [`aggregate_cursor_state`].
fn section_attention(project: &SidebarProjectItem) -> Option<CursorState> {
    let states = project.tabs.iter().flat_map(|tab| {
        std::iter::once(tab.cursor_state).chain(tab.panes.iter().map(|p| p.cursor_state))
    });
    Some(aggregate_cursor_state(states))
        .filter(|state| matches!(state, CursorState::Stuck | CursorState::NeedsYou))
}

/// Share of amber mixed into a waiting row that is not the visible one.
const WAITING_TINT: f32 = 0.09;

/// Amber outline around a waiting tab row, tinted unless the tab is the visible one. A full box,
/// so it never reads as a workspace rail, even an ochre one. Fades in once.
fn waiting_mark(theme: &TermothTheme, tab_id: TabId, calm: bool) -> AnyElement {
    let amber = theme.colors.cursor;
    let mark = div()
        .absolute()
        .top(px(-1.0))
        .left(px(-1.0))
        .right(px(-1.0))
        .bottom(px(-1.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(amber.alpha(if calm { 0.7 } else { 0.9 }))
        .when(!calm, |mark| mark.bg(amber.alpha(WAITING_TINT)));
    if theme.source.reduced_motion {
        return mark.into_any_element();
    }
    mark.with_animation(
        SharedString::from(format!("sidebar-tab-waiting-{}", tab_id.0)),
        Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
        |mark, delta| mark.opacity(delta),
    )
    .into_any_element()
}

/// Small amber pill that counts waiting tabs.
pub(crate) fn waiting_chip(
    theme: &TermothTheme,
    id: SharedString,
    label: String,
    tip: String,
) -> Stateful<Div> {
    let amber = theme.colors.cursor;
    let (metric_font, _, _) = mono_metric_font(theme);
    div()
        .id(id)
        .flex_shrink_0()
        .h(px(16.0))
        .px(px(5.0))
        .flex()
        .items_center()
        .rounded(theme.geometry.radius_pill)
        .border_1()
        .border_color(amber.alpha(0.7))
        .font(metric_font)
        .text_size(px(10.5))
        .line_height(px(13.0))
        .text_color(amber)
        .cursor_pointer()
        .hover(move |s| s.bg(amber.alpha(0.16)))
        .tooltip(text_tooltip(theme, vec![SharedString::from(tip)]))
        .child(SharedString::from(label))
}

/// `! 2` on a workspace header: how many of its tabs wait. A click goes to the next one.
fn waiting_count(
    theme: &TermothTheme,
    project_id: ProjectId,
    count: usize,
    actions: &SidebarActions,
) -> Stateful<Div> {
    let on_next_waiting = Rc::clone(&actions.on_next_waiting);
    let chip = waiting_chip(
        theme,
        SharedString::from(format!("sidebar-ws-waiting-{}-{count}", project_id.0)),
        format!("! {count}"),
        format!(
            "Waiting for you: {count}. Click to go to the next ({} for any workspace)",
            format_secondary_shift_shortcut("U")
        ),
    );
    sequenced_click(
        chip,
        actions,
        ClickTarget::NextWaiting(project_id),
        move |_, _, window, cx| on_next_waiting(project_id, window, cx),
    )
}

/// Vertical extent of a row inside the scrolled list.
#[derive(Debug, Clone, Copy)]
struct RowSpan {
    top: f32,
    bottom: f32,
}

/// Height of the git lines above a section's tab list.
fn git_lines_height(project: &SidebarProjectItem) -> f32 {
    let lines = match project.git.as_ref() {
        Some(git) if git.broken_worktree => 2.0,
        Some(_) => 1.0,
        None => 0.0,
    };
    lines * (SUBLINE_HEIGHT + ROW_GAP)
}

/// Where each tab shows in the list, from the fixed row heights: its row, or its workspace
/// header while the section is collapsed.
fn tab_spans<'a>(
    theme: &TermothTheme,
    projects: &'a [SidebarProjectItem],
) -> Vec<(&'a SidebarTabItem, RowSpan)> {
    let mut spans = Vec::new();
    let mut section_top = f32::from(theme.geometry.spacing_xs);
    for project in projects {
        let header_top = section_top + SECTION_BORDER_WIDTH;
        let header_bottom = header_top + SECTION_HEADER_HEIGHT;
        let mut row_top = header_bottom + BODY_TOP_PADDING + git_lines_height(project);
        for tab in &project.tabs {
            let span = if project.collapsed {
                RowSpan {
                    top: header_top,
                    bottom: header_bottom,
                }
            } else {
                RowSpan {
                    top: row_top,
                    bottom: row_top + TAB_ROW_HEIGHT,
                }
            };
            spans.push((tab, span));
            row_top += tab_list_height(std::slice::from_ref(tab)) + ROW_GAP;
        }
        let body = if project.collapsed {
            0.0
        } else {
            BODY_TOP_PADDING
                + git_lines_height(project)
                + tab_list_height(&project.tabs)
                + ROW_INSET
        };
        section_top =
            header_bottom + body + SECTION_BORDER_WIDTH + f32::from(theme.geometry.spacing_sm);
    }
    spans
}

/// Top of the visible part of the list and its height; `None` before the first layout.
fn list_view(scroll: &ScrollHandle) -> Option<(f32, f32)> {
    let height = f32::from(scroll.bounds().size.height);
    (height > 0.0).then(|| (-f32::from(scroll.offset().y), height))
}

/// Waiting tabs scrolled out on one side: how many, and the nearest one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct HiddenWaiting {
    count: usize,
    nearest: Option<PaneId>,
}

/// `[above, below]`. A row is out once its middle leaves the list.
fn hidden_waiting(spans: &[(PaneId, RowSpan)], view: Option<(f32, f32)>) -> [HiddenWaiting; 2] {
    let mut hidden = [HiddenWaiting::default(); 2];
    let Some((view_top, height)) = view else {
        return hidden;
    };
    let [above, below] = &mut hidden;
    // Spans come top to bottom: the nearest is the last one above and the first one below.
    for &(pane_id, span) in spans {
        let middle = (span.top + span.bottom) / 2.0;
        if middle < view_top {
            above.count += 1;
            above.nearest = Some(pane_id);
        } else if middle > view_top + height {
            below.count += 1;
            below.nearest.get_or_insert(pane_id);
        }
    }
    hidden
}

/// Scrolls the list so the tab that holds `pane_id` shows. `false` before the first layout.
#[must_use]
pub fn reveal_pane_row(
    theme: &TermothTheme,
    projects: &[SidebarProjectItem],
    pane_id: PaneId,
    scroll: &ScrollHandle,
) -> bool {
    let Some((view_top, height)) = list_view(scroll) else {
        return false;
    };
    let span = tab_spans(theme, projects)
        .into_iter()
        .find(|(tab, _)| tab.panes.iter().any(|pane| pane.id == pane_id))
        .map(|(_, span)| span);
    if let Some(span) = span {
        let margin = f32::from(theme.geometry.spacing_xs);
        let target = if span.top < view_top {
            Some(span.top - margin)
        } else if span.bottom > view_top + height {
            Some(span.bottom + margin - height)
        } else {
            None
        };
        if let Some(target) = target {
            scroll.set_offset(point(scroll.offset().x, px(-target.max(0.0))));
        }
    }
    true
}

/// The marker of the waiting tabs hidden on one side, if any. A click goes to the nearest.
fn edge_marker(
    theme: &TermothTheme,
    hidden: HiddenWaiting,
    target: ClickTarget,
    actions: &SidebarActions,
) -> Option<Stateful<Div>> {
    let pane_id = hidden.nearest?;
    let count = hidden.count;
    let (id, arrow, side) = if target == ClickTarget::WaitingAbove {
        ("sidebar-waiting-above", "\u{2191}", "above")
    } else {
        ("sidebar-waiting-below", "\u{2193}", "below")
    };
    let on_jump = Rc::clone(&actions.on_jump_waiting);
    let chip = waiting_chip(
        theme,
        // A new count is a new element, so an open tooltip cannot keep the old one.
        SharedString::from(format!("{id}-{count}")),
        format!("{arrow} ! {count}"),
        format!("Waiting {side}: {count}. Click to go to the nearest"),
    );
    Some(sequenced_click(
        chip,
        actions,
        target,
        move |_, _, window, cx| on_jump(pane_id, window, cx),
    ))
}

/// The markers are built before the list is laid out. Painted after it, this asks for one more
/// frame when the layout or the scroll changed what is hidden.
fn waiting_recheck(
    scroll: &ScrollHandle,
    spans: Vec<(PaneId, RowSpan)>,
    drawn: [HiddenWaiting; 2],
) -> impl IntoElement {
    let scroll = scroll.clone();
    canvas(
        move |_, window, _| {
            if hidden_waiting(&spans, list_view(&scroll)) != drawn {
                window.request_animation_frame();
            }
        },
        |_, (), _, _| (),
    )
    .absolute()
    .size_0()
}

/// Renders the collapsible resizable Workspaces sidebar with borderless accordion sections, color
/// dot and rail identity, single-surface zero-CLS inline rename, quiet circular
/// `SessionBadgeKind` tool/agent icons with cleanly inset status overlays, zero-CLS right
/// shortcut/action slots, fluid live-reordering drag-and-drop with recessed ghost placeholder
/// slots, and empty-canvas double-click Quick Terminal trigger.
#[must_use]
pub fn render_sidebar(
    theme: &TermothTheme,
    projects: &[SidebarProjectItem],
    inline_rename: Option<&InlineRenameState>,
    dragging_workspace: Option<ProjectId>,
    dragging_tab: Option<TabId>,
    animate_accordion: bool,
    actions: &SidebarActions,
) -> AnyElement {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (semibold_font, _, _) = ui_semibold_font(theme);
    let (label_font, _, _) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let workspace_preview_width = sidebar_section_width(theme);
    let tab_preview_width = sidebar_tab_row_width(theme);

    let right_slot_width = if cfg!(target_os = "macos") {
        px(52.0)
    } else {
        px(64.0)
    };

    let waiting_spans: Vec<(PaneId, RowSpan)> = tab_spans(theme, projects)
        .into_iter()
        .filter_map(|(tab, span)| tab.waiting.as_ref().map(|w| (w.pane_id, span)))
        .collect();
    let hidden = hidden_waiting(&waiting_spans, list_view(&actions.list_scroll));
    let [hidden_above, hidden_below] = hidden;

    // Calm `WORKSPACES` header aligned strictly (`15px` inset) to the section header content edge.
    let on_new_ws_header = Rc::clone(&actions.on_new_workspace);
    let header_btn_bg = theme.colors.papel.alpha(0.05);
    let header_hover_bg = theme.colors.papel.alpha(0.10);
    let header_hover_fg = theme.colors.papel;
    let header_btn_border = chrome_hairline(theme);
    let compact_new_ws = theme.geometry.sidebar_width < px(FULL_NEW_WORKSPACE_MIN_WIDTH);
    let new_ws_button = div()
        .id("sidebar-header-new-ws")
        .h(px(22.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(header_btn_bg)
        .border_1()
        .border_color(header_btn_border)
        .font(cap_font.clone())
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(theme.colors.texto)
        .cursor_pointer()
        .hover(move |s| s.bg(header_hover_bg).text_color(header_hover_fg));
    // The lone `+` sits in the column of the workspaces' `+` under it.
    let header_pad_right = if compact_new_ws {
        theme.geometry.spacing_sm
            + px(SECTION_BORDER_WIDTH
                + HEADER_PAD_RIGHT
                + (ACTION_SIZE - NEW_WS_BUTTON_WIDTH) / 2.0)
    } else {
        px(HEADER_SIDE_PAD)
    };
    let new_ws_button = if compact_new_ws {
        new_ws_button
            .w(px(NEW_WS_BUTTON_WIDTH))
            .tooltip(text_tooltip(
                theme,
                vec![SharedString::from("New Workspace")],
            ))
            .child(render_header_glyph(HeaderGlyph::Add))
    } else {
        new_ws_button.px(px(6.0)).child("+ Workspace")
    };
    let header = div()
        .w_full()
        .flex_shrink_0()
        .pl(px(HEADER_SIDE_PAD))
        .pr(header_pad_right)
        .pt(theme.geometry.spacing_sm)
        .pb(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(4.0))
        .child(
            div()
                .font(cap_font.clone())
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child("WORKSPACES"),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .h(px(16.0))
                .flex()
                .justify_center()
                // The marker can never reach the button's or the title's pixels.
                .overflow_hidden()
                .children(edge_marker(
                    theme,
                    hidden_above,
                    ClickTarget::WaitingAbove,
                    actions,
                )),
        )
        .child(sequenced_click(
            new_ws_button,
            actions,
            ClickTarget::NewWorkspace,
            move |_, _, window, cx| on_new_ws_header(window, cx),
        ));

    let on_quick_term_bg = Rc::clone(&actions.on_quick_terminal);
    let on_dismiss_list_bg = Rc::clone(&actions.on_dismiss_rename);
    let clicks_bg = Rc::clone(&actions.clicks);
    let on_scroll_list = Rc::clone(&actions.on_scroll_list);
    let mut project_list = div()
        .id("sidebar-project-list")
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .overflow_y_scroll()
        .track_scroll(&actions.list_scroll)
        .on_scroll(move |ev, window, cx| {
            if ev.delta.pixel_delta(px(1.0)).y != px(0.0) {
                on_scroll_list(window, cx);
            }
        })
        .flex()
        .flex_col()
        .px(theme.geometry.spacing_sm)
        .py(theme.geometry.spacing_xs)
        .gap(theme.geometry.spacing_sm)
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            on_dismiss_list_bg(window, cx);
            let target = ClickTarget::Background;
            clicks_bg.set(clicks_bg.get().press(target));
            if ev.click_count == 2 && clicks_bg.get().accepts(target) {
                on_quick_term_bg(window, cx);
            }
        });

    if projects.is_empty() {
        project_list = project_list.child(
            div()
                .px(theme.geometry.spacing_sm)
                .py(theme.geometry.spacing_md)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .font(body_font.clone())
                        .text_size(body_size)
                        .line_height(body_lh)
                        .text_color(theme.colors.apagado)
                        .child("No active workspaces"),
                )
                .child(
                    div()
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.apagado.alpha(0.75))
                        .child("Double-click here for Quick Terminal"),
                ),
        );
    }

    for (project_idx, project) in projects.iter().enumerate() {
        let project_id = project.id;
        let tab_count = project.tabs.len();
        let is_dragged_ws = dragging_workspace == Some(project_id);

        let preview_tabs: Vec<DraggedWorkspaceTabPreview> = project
            .tabs
            .iter()
            .take(MAX_WORKSPACE_DRAG_PREVIEW_TABS)
            .map(|t| DraggedWorkspaceTabPreview {
                title: t.title.clone(),
                subline_branch: t.subline_branch.clone(),
                subline_detail: t.subline_detail.clone(),
                badge: t.badge,
                cursor_state: t.cursor_state,
                active: t.active && project.active,
            })
            .collect();

        let ws_drag = DraggedWorkspace {
            project_id,
            name: project.name.clone(),
            color: project.color,
            collapsed: project.collapsed,
            tab_count,
            preview_tabs,
        };
        let on_start_drag_ws = Rc::clone(&actions.on_start_drag_workspace);
        let on_drag_move_ws = Rc::clone(&actions.on_drag_move_workspace);
        let on_finish_drag_ws = Rc::clone(&actions.on_finish_drag);
        let on_finish_drag_tab_section = Rc::clone(&actions.on_finish_drag);
        let on_hover_project = Rc::clone(&actions.on_hover_project);
        let on_dismiss_section = Rc::clone(&actions.on_dismiss_rename);

        let accent = workspace_accent(theme, project.color);
        let active_tab_surface = workspace_active_surface(theme, project.color);
        let hover_surface = workspace_hover_surface(theme, project.color);
        let section_surface = workspace_section_surface(theme, project.color);
        let muted = workspace_muted(theme, project.color);

        // Borderless editorial section. The transparent `1px` border only becomes visible as the
        // ghost slot outline of a dragged workspace, so dragging causes zero layout shift.
        let mut section = div()
            .id(SharedString::from(format!(
                "sidebar-ws-section-{}",
                project_id.0
            )))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .rounded(theme.geometry.radius_control)
            .bg(section_surface)
            .border(px(SECTION_BORDER_WIDTH))
            .border_color(if is_dragged_ws {
                theme.colors.luz.alpha(0.55)
            } else {
                gpui::transparent_black()
            })
            .on_hover(move |&is_hovered, window, cx| {
                on_hover_project(project_id, is_hovered, window, cx);
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss_section(window, cx);
            })
            .on_drag(ws_drag, move |drag, _, window, cx| {
                on_start_drag_ws(project_id, window, cx);
                cx.new(|_| DragPreviewView::workspace(drag, workspace_preview_width))
            })
            .on_drag_move::<DraggedWorkspace>(move |ev, window, cx| {
                if !ev.bounds.contains(&ev.event.position) {
                    return;
                }
                let drag = ev.drag(cx);
                if drag.project_id == project_id {
                    return;
                }
                on_drag_move_ws(
                    SidebarWorkspaceDragMove {
                        dragged_project_id: drag.project_id,
                        target_index: project_idx,
                        pointer_y: f32::from(ev.event.position.y),
                        bounds_top: f32::from(ev.bounds.origin.y),
                        bounds_height: f32::from(ev.bounds.size.height),
                    },
                    window,
                    cx,
                );
            })
            .on_drop::<DraggedWorkspace>(move |_, window, cx| {
                on_finish_drag_ws(window, cx);
            })
            .on_drop::<DraggedTab>(move |_, window, cx| {
                on_finish_drag_tab_section(window, cx);
            });

        if is_dragged_ws {
            section = section.bg(theme.colors.noite.alpha(0.45));
        }

        let mut section_content = div().relative().w_full().flex().flex_col();
        if is_dragged_ws {
            section_content = section_content.opacity(0.22);
        } else if project.closing {
            section_content = section_content.opacity(0.5);
        }

        // Single-row accordion header: chevron, color dot, editable name, tab count, the collapsed
        // ring, the waiting count and a fixed `+`; `× ⋮` float over the title on hover. The whole
        // row toggles the section.
        let on_toggle_collapse = Rc::clone(&actions.on_toggle_collapse_project);
        let clicks_name = Rc::clone(&actions.clicks);
        let on_new_tab_ws = Rc::clone(&actions.on_new_tab_in_project);
        let on_open_ws_menu_btn = Rc::clone(&actions.on_open_workspace_menu);
        let on_open_ws_menu_ctx = Rc::clone(&actions.on_open_workspace_menu);
        let on_close_ws = Rc::clone(&actions.on_close_project);
        let on_drag_enter_header = Rc::clone(&actions.on_drag_enter_section);
        let icon_hover_bg = theme.colors.papel.alpha(0.10);
        let icon_hover_fg = theme.colors.papel;
        let close_hover_bg = theme.colors.erro.alpha(0.22);
        let close_hover_fg = workspace_error_ink(theme, project.color);

        let is_renaming_ws = inline_rename.is_some_and(|r| {
            r.matches(RenameTarget::Workspace(project_id), RenameSurface::Sidebar)
        });

        let name_el = if is_renaming_ws && let Some(rename) = inline_rename {
            div()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .items_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(render_inline_rename_input(
                    theme,
                    rename,
                    semibold_font.clone(),
                    px(13.0),
                    px(17.0),
                ))
                .into_any_element()
        } else {
            // Shrink-wrapped so only the text itself is the rename double-click target. The
            // press bubbles on, so a single click still reaches the header.
            div()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .items_center()
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    let target = ClickTarget::WorkspaceName(project_id);
                    clicks_name.set(clicks_name.get().press(target));
                })
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .font(semibold_font.clone())
                        .text_size(px(13.0))
                        .line_height(px(17.0))
                        .text_color(if project.active {
                            theme.colors.papel
                        } else {
                            theme.colors.texto
                        })
                        .child(project.name.clone()),
                )
                .into_any_element()
        };

        let mut title_block = div()
            .w_full()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(name_el);
        if !is_renaming_ws {
            title_block = title_block.child(
                div()
                    .flex_shrink_0()
                    .font(metric_font.clone())
                    .text_size(px(11.0))
                    .line_height(px(14.0))
                    .text_color(muted)
                    .child(SharedString::from(tab_count.to_string())),
            );
        }
        let waiting_tabs = project.tabs.iter().filter(|t| t.waiting.is_some()).count();
        // Stays up during an inline rename, where the input gives up the width. The waiting count
        // already says `NeedsYou`.
        let waiting_chip_el =
            (waiting_tabs > 0).then(|| waiting_count(theme, project_id, waiting_tabs, actions));
        if project.collapsed
            && let Some(state) = section_attention(project)
            && (state == CursorState::Stuck || waiting_tabs == 0)
        {
            // A ring, so it never reads as a second workspace color dot.
            title_block = title_block.child(
                div()
                    .w(px(8.0))
                    .h(px(8.0))
                    .flex_shrink_0()
                    .rounded(theme.geometry.radius_pill)
                    .border(px(1.5))
                    .border_color(theme.cursor_color(state)),
            );
        }

        // Header actions (`× ⋮ +`):
        // - `+` is ALWAYS anchored flush-right (optically aligned with `⌘1` in the tab row below),
        //   brightening from 58% -> 90% on section hover and 100% on direct hover.
        // - `×` (furthest left to avoid misclick next to `+`) and `⋮` appear on section hover in a
        //   pill floating over the end of the title. The name keeps that room at rest and gives
        //   it up, ending in an ellipsis, only while the pill is there.
        let mut hover_actions = None;
        // On a narrow sidebar the count and both buttons leave no room for the name, so `×` stays
        // in the menu.
        let offers_close = waiting_chip_el.is_none()
            || theme.geometry.sidebar_width >= px(FULL_NEW_WORKSPACE_MIN_WIDTH);
        let pill_width = if offers_close {
            HOVER_PILL_WIDTH
        } else {
            ACTION_SIZE
        };
        // Without a count, `⋮` sits against `+`, reaching past the title into the gap.
        let pill_right = if waiting_chip_el.is_some() {
            0.0
        } else {
            2.0 - HEADER_GAP
        };
        let header_actions = if !is_dragged_ws {
            let add_btn = div()
                .id(SharedString::from(format!(
                    "sidebar-ws-new-tab-{}",
                    project_id.0
                )))
                .w(px(20.0))
                .h(px(20.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .text_color(theme.colors.papel)
                .opacity(if project.hovered { 0.90 } else { 0.58 })
                .cursor_pointer()
                .hover(move |s| s.opacity(1.0).bg(icon_hover_bg).text_color(icon_hover_fg))
                .child(render_header_glyph(HeaderGlyph::Add));
            let add_btn = sequenced_click(
                add_btn,
                actions,
                ClickTarget::AddTab(project_id),
                move |_, _, window, cx| on_new_tab_ws(project_id, window, cx),
            );

            if project.hovered && !is_renaming_ws {
                let close_btn = div()
                    .id(SharedString::from(format!(
                        "sidebar-ws-close-{}",
                        project_id.0
                    )))
                    .w(px(20.0))
                    .h(px(20.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.0))
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
                    .child(render_header_glyph(HeaderGlyph::Close));
                let menu_btn = div()
                    .id(SharedString::from(format!(
                        "sidebar-ws-menu-{}",
                        project_id.0
                    )))
                    .w(px(20.0))
                    .h(px(20.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.0))
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(icon_hover_bg).text_color(icon_hover_fg))
                    .child(render_header_glyph(HeaderGlyph::Menu));
                let close_btn = sequenced_click(
                    close_btn,
                    actions,
                    ClickTarget::CloseWorkspace(project_id),
                    move |_, _, window, cx| on_close_ws(project_id, window, cx),
                );
                let menu_btn = sequenced_click(
                    menu_btn,
                    actions,
                    ClickTarget::WorkspaceMenu(project_id),
                    move |ev, _, window, cx| {
                        on_open_ws_menu_btn(project_id, ev.position(), window, cx);
                    },
                );
                hover_actions = Some(
                    div()
                        .absolute()
                        .top(px((SECTION_HEADER_HEIGHT - 22.0) / 2.0))
                        .right(px(pill_right))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .gap(px(HOVER_ACTION_GAP))
                        .rounded(px(5.0))
                        .bg(theme.colors.grafite)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .children(offers_close.then_some(close_btn))
                        .child(menu_btn),
                );
            }

            div()
                .w(px(ACTION_SIZE))
                .h(px(ACTION_SIZE))
                .flex_shrink_0()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(add_btn)
        } else {
            div().w(px(ACTION_SIZE)).h(px(ACTION_SIZE)).flex_shrink_0()
        };

        if hover_actions.is_some() {
            title_block = title_block.pr(px(pill_width + pill_right + HOVER_ACTION_GAP));
        }

        let clicks_header_press = Rc::clone(&actions.clicks);
        let clicks_header = Rc::clone(&actions.clicks);
        let project_header = div()
            .id(SharedString::from(format!(
                "sidebar-project-{}",
                project_id.0
            )))
            .w_full()
            .h(px(SECTION_HEADER_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(HEADER_GAP))
            .pl(px(HEADER_PAD_LEFT))
            .pr(px(HEADER_PAD_RIGHT))
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_surface))
            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                cx.stop_propagation();
                on_open_ws_menu_ctx(project_id, ev.position, window, cx);
            })
            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                let target = ClickTarget::WorkspaceHeader(project_id);
                clicks_header_press.set(clicks_header_press.get().press(target));
            })
            .on_click(move |ev, window, cx| {
                cx.stop_propagation();
                // The click also covers the name, whose press keeps the header out of a repeat.
                let target = ClickTarget::WorkspaceHeader(project_id);
                if ev.is_keyboard() || clicks_header.get().accepts(target) {
                    on_toggle_collapse(project_id, window, cx);
                }
            })
            .on_drag_move::<DraggedTab>(move |ev, window, cx| {
                if !ev.bounds.contains(&ev.event.position)
                    || !is_in_center_drop_band(
                        f32::from(ev.event.position.y),
                        f32::from(ev.bounds.origin.y),
                        f32::from(ev.bounds.size.height),
                    )
                {
                    return;
                }
                let drag = ev.drag(cx);
                on_drag_enter_header(drag.tab_id, project_id, window, cx);
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(muted)
                    .child(render_collapse_chevron(project.collapsed)),
            )
            .child(
                div()
                    .w(px(COLOR_DOT_PAINT))
                    .h(px(COLOR_DOT_PAINT))
                    .mx(px((COLOR_DOT_SIZE - COLOR_DOT_PAINT) / 2.0))
                    .flex_shrink_0()
                    .rounded(theme.geometry.radius_pill)
                    .bg(accent),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .child(title_block)
                    .children(hover_actions),
            )
            .children(waiting_chip_el)
            .child(header_actions);

        section_content = section_content.child(project_header);

        let body_id = SharedString::from(format!("sidebar-ws-body-{}", project_id.0));
        if !project.body_mounted {
            section_content = section_content.child(Accordion::new(
                body_id,
                false,
                animate_accordion,
                px(0.0),
                div(),
            ));
            project_list = project_list.child(section.child(section_content));
            continue;
        }

        // Collapsible body. Every row has a fixed height, summed here for the accordion and
        // mirrored by `tab_spans`.
        let mut body = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .pt(px(BODY_TOP_PADDING))
            .gap(px(ROW_GAP));
        let mut body_height = BODY_TOP_PADDING;

        // Discreet git status / broken-worktree alert sublines when present.
        if let Some(git) = project.git.as_ref() {
            let on_drag_enter_git = Rc::clone(&actions.on_drag_enter_section);
            let mut git_row = div()
                .w_full()
                .h(px(SUBLINE_HEIGHT))
                .flex_shrink_0()
                .pl(px(GIT_PAD_LEFT))
                .pr(px(ACTION_INSET))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .min_w(px(0.0))
                .overflow_hidden()
                .font(metric_font.clone())
                .text_size(px(11.0))
                .line_height(px(14.0))
                .text_color(muted)
                .on_drag_move::<DraggedTab>(move |ev, window, cx| {
                    if !ev.bounds.contains(&ev.event.position)
                        || !is_in_center_drop_band(
                            f32::from(ev.event.position.y),
                            f32::from(ev.bounds.origin.y),
                            f32::from(ev.bounds.size.height),
                        )
                    {
                        return;
                    }
                    let drag = ev.drag(cx);
                    on_drag_enter_git(drag.tab_id, project_id, window, cx);
                });

            let head = match git.worktree_tag.as_ref() {
                Some(wt_tag) => format!("{} ({wt_tag})", git.head_label),
                None => git.head_label.to_string(),
            };
            git_row = git_row.child(
                div()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(GIT_ICON_GAP))
                    .child(
                        div()
                            .w(px(GIT_ICON_SLOT))
                            .flex_shrink_0()
                            .flex()
                            .justify_center()
                            .child("\u{e725}"),
                    )
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .child(SharedString::from(head)),
                    ),
            );

            if git.is_dirty {
                let mut counts = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0();

                if git.staged > 0 {
                    counts = counts.child(
                        div()
                            .text_color(theme.colors.luz)
                            .child(SharedString::from(format!("+{}", git.staged))),
                    );
                }
                if git.unstaged > 0 {
                    counts = counts.child(
                        div()
                            .text_color(theme.colors.cursor)
                            .child(SharedString::from(format!("~{}", git.unstaged))),
                    );
                }
                if git.untracked > 0 {
                    counts = counts
                        .child(div().child(SharedString::from(format!("?{}", git.untracked))));
                }
                git_row = git_row.child(counts);
            } else {
                git_row = git_row.child(div().flex_shrink_0().child("clean"));
            }

            body = body.child(git_row);
            body_height += SUBLINE_HEIGHT + ROW_GAP;

            if git.broken_worktree {
                body = body.child(
                    div()
                        .w_full()
                        .h(px(SUBLINE_HEIGHT))
                        .flex_shrink_0()
                        .pl(px(NAME_X))
                        .pr(px(ACTION_INSET))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .rounded(theme.geometry.radius_compact)
                        .bg(theme.colors.erro.alpha(0.16))
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(workspace_error_ink(theme, project.color))
                        .child("Worktree volume unmounted"),
                );
                body_height += SUBLINE_HEIGHT + ROW_GAP;
            }
        }

        // Tabs list, hung off the workspace color rail.
        let mut tabs_col = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(ROW_GAP));
        // The rail hangs from the section, not the clipped body, so it keeps the section's
        // corner while the accordion moves.
        let rail_top = SECTION_HEADER_HEIGHT + body_height;
        let tabs_height = tab_list_height(&project.tabs);
        body_height += tabs_height + ROW_INSET;

        if project.tabs.is_empty() {
            let on_new_tab_empty = Rc::clone(&actions.on_new_tab_in_project);
            let on_drag_enter_empty = Rc::clone(&actions.on_drag_enter_section);
            let empty_row = div()
                .id(SharedString::from(format!(
                    "sidebar-empty-ws-add-{}",
                    project_id.0
                )))
                .w_full()
                .h(px(EMPTY_ROW_HEIGHT))
                .pl(px(8.0 + SECTION_BORDER_WIDTH))
                .pr(px(8.0 - ROW_INSET))
                .flex()
                .items_center()
                .rounded(px(6.0))
                .font(cap_font.clone())
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(muted)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_surface))
                .on_drag_move::<DraggedTab>(move |ev, window, cx| {
                    if !ev.bounds.contains(&ev.event.position)
                        || !is_in_center_drop_band(
                            f32::from(ev.event.position.y),
                            f32::from(ev.bounds.origin.y),
                            f32::from(ev.bounds.size.height),
                        )
                    {
                        return;
                    }
                    let drag = ev.drag(cx);
                    on_drag_enter_empty(drag.tab_id, project_id, window, cx);
                })
                .child("Drop tab here or click to open");
            tabs_col = tabs_col.child(sequenced_click(
                empty_row,
                actions,
                ClickTarget::EmptyRowAdd(project_id),
                move |_, _, window, cx| on_new_tab_empty(project_id, window, cx),
            ));
        }

        for (tab_idx, tab) in project.tabs.iter().enumerate() {
            let tab_id = tab.id;
            let is_tab_active = tab.active && project.active;
            let is_dragged_ghost = dragging_tab == Some(tab_id);
            let badge_ring_bg = if is_dragged_ghost {
                theme.colors.noite
            } else if is_tab_active {
                active_tab_surface
            } else if tab.hovered {
                hover_surface
            } else {
                section_surface
            };
            // The row's own surface takes the amber tint, and so does the badge's cutout ring.
            let waiting = tab.waiting.as_ref().filter(|_| !is_dragged_ghost);
            let badge_ring_bg = if waiting.is_some() && !is_tab_active {
                blend_hsla(badge_ring_bg, theme.colors.cursor, WAITING_TINT)
            } else {
                badge_ring_bg
            };
            // The amber tint needs the lifted ink to keep secondary text at 4.5:1.
            let row_muted = if is_tab_active || waiting.is_some() {
                workspace_active_muted(theme)
            } else {
                muted
            };

            let tab_drag = DraggedTab {
                tab_id,
                source_project_id: project_id,
                title: tab.title.clone(),
                subline_branch: tab.subline_branch.clone(),
                subline_detail: tab.subline_detail.clone(),
                badge: tab.badge,
                cursor_state: tab.cursor_state,
                pinned: tab.pinned,
                workspace_color: project.color,
            };

            let on_select_tab = Rc::clone(&actions.on_select_tab);
            let on_start_rename_tab = Rc::clone(&actions.on_start_rename_tab);
            let on_start_drag_tab = Rc::clone(&actions.on_start_drag_tab);
            let on_drag_move_tab = Rc::clone(&actions.on_drag_move_tab);
            let on_finish_drag_tab = Rc::clone(&actions.on_finish_drag);
            let on_open_tab_menu_ctx = Rc::clone(&actions.on_open_tab_menu);
            let on_open_tab_menu_btn = Rc::clone(&actions.on_open_tab_menu);
            let on_close_tab = Rc::clone(&actions.on_close_tab);
            let on_toggle_pin = Rc::clone(&actions.on_toggle_pin_tab);
            let on_hover_tab = Rc::clone(&actions.on_hover_tab);

            let mut tab_row = div()
                .id(SharedString::from(format!("sidebar-tab-row-{}", tab_id.0)))
                .w_full()
                .h(px(TAB_ROW_HEIGHT))
                .flex_shrink_0()
                .pl(px(TAB_ROW_PAD_LEFT))
                .pr(px(TAB_ROW_PAD_RIGHT))
                .flex()
                .flex_row()
                .items_center()
                .rounded(px(6.0))
                .border_1()
                .border_color(if is_dragged_ghost {
                    theme.colors.luz.alpha(0.55)
                } else {
                    gpui::transparent_black()
                })
                .cursor_pointer()
                .on_hover(move |&is_hovered, window, cx| {
                    on_hover_tab(tab_id, is_hovered, window, cx);
                })
                .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                    cx.stop_propagation();
                    on_open_tab_menu_ctx(project_id, tab_id, ev.position, window, cx);
                })
                .on_drag(tab_drag, move |drag, _, window, cx| {
                    on_start_drag_tab(tab_id, window, cx);
                    cx.new(|_| DragPreviewView::tab(drag, tab_preview_width))
                });
            tab_row = sequenced_click(
                tab_row,
                actions,
                ClickTarget::Tab(tab_id),
                move |_, repeat, window, cx| {
                    if repeat {
                        on_start_rename_tab(tab_id, window, cx);
                    } else {
                        on_select_tab(project_id, tab_id, window, cx);
                    }
                },
            );

            if is_dragged_ghost {
                tab_row = tab_row.bg(theme.colors.noite.alpha(0.45));
            } else if is_tab_active {
                tab_row = tab_row.bg(active_tab_surface).shadow(vec![
                    BoxShadow::new(px(0.0), px(1.0), theme.colors.papel.alpha(0.07)).inset(),
                ]);
            } else {
                tab_row = tab_row.hover(move |s| s.bg(hover_surface));
            }

            // Left: 22px quiet tool/agent badge with crisp 2px cutout ring matching the row surface.
            let badge_el = quiet_session_badge_with_status(
                theme,
                tab.badge,
                tab.cursor_state,
                badge_ring_bg,
                22.0,
            );

            // Middle: smart title (or zero-CLS single-surface inline rename) + deduplicated subline.
            let is_renaming_tab = inline_rename
                .is_some_and(|r| r.matches(RenameTarget::Tab(tab_id), RenameSurface::Sidebar));

            let title_line = if is_renaming_tab && let Some(rename) = inline_rename {
                render_inline_rename_input(theme, rename, label_font.clone(), px(12.5), px(16.0))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .font(if is_tab_active {
                                label_font.clone()
                            } else {
                                body_font.clone()
                            })
                            .text_size(px(12.5))
                            .line_height(px(16.0))
                            .text_color(if is_tab_active {
                                theme.colors.papel
                            } else {
                                theme.colors.texto
                            })
                            .child(tab.title.clone()),
                    )
                    .into_any_element()
            };

            let subline_el = if let Some(waiting) = tab.waiting.as_ref() {
                div()
                    .w_full()
                    .h(px(14.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .text_size(px(10.5))
                    .line_height(px(13.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font(label_font.clone())
                            .text_color(theme.colors.cursor)
                            .child(waiting.label),
                    )
                    .children(waiting.age.as_ref().map(|age| {
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .font(metric_font.clone())
                            .text_color(row_muted)
                            .child(age.clone())
                    }))
            } else if let Some(branch) = tab.subline_branch.as_ref() {
                div()
                    .w_full()
                    .h(px(14.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_shrink_0()
                            .font(mono_font(FontWeight::NORMAL))
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(workspace_branch_ink(theme, project.color, is_tab_active))
                            .child("\u{e725}"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .font(cap_font.clone())
                            .text_size(px(10.5))
                            .line_height(px(13.0))
                            .text_color(row_muted)
                            .child(branch.clone()),
                    )
            } else {
                div()
                    .w_full()
                    .h(px(14.0))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .font(cap_font.clone())
                            .text_size(px(10.5))
                            .line_height(px(13.0))
                            .text_color(row_muted)
                            .child(tab.subline_detail.clone()),
                    )
            };

            // On a waiting row the slot sits on the title line, so the state under it has the whole
            // width and reads in full on a narrow sidebar.
            let right_slot_height = if waiting.is_some() { 20.0 } else { 24.0 };

            // Right: fixed-width zero-CLS slot toggling between `⌘1..9` + pin when unhovered
            // and opaque `⋮ ×` / `⋮ pin` action pill ONLY when hovered.
            let right_slot = if tab.hovered && !is_dragged_ghost && !is_dragged_ws {
                let action_hover_bg = theme.colors.papel.alpha(0.10);
                let action_hover_fg = theme.colors.papel;
                let tab_close_hover_bg = theme.colors.erro.alpha(0.22);
                let tab_close_hover_fg = theme.colors.erro;
                let second_btn = if tab.pinned {
                    let unpin_btn = div()
                        .id(SharedString::from(format!(
                            "sidebar-tab-unpin-{}",
                            tab_id.0
                        )))
                        .w(px(18.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme.geometry.radius_compact)
                        .font(mono_font(FontWeight::MEDIUM))
                        .text_size(px(10.0))
                        .text_color(theme.colors.cursor)
                        .cursor_pointer()
                        .hover(move |s| s.bg(action_hover_bg).text_color(action_hover_fg))
                        .child("\u{f435}");
                    sequenced_click(
                        unpin_btn,
                        actions,
                        ClickTarget::UnpinTab(tab_id),
                        move |_, _, window, cx| on_toggle_pin(tab_id, window, cx),
                    )
                } else {
                    let close_btn = div()
                        .id(SharedString::from(format!(
                            "sidebar-tab-close-{}",
                            tab_id.0
                        )))
                        .w(px(18.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme.geometry.radius_compact)
                        .text_size(px(12.0))
                        .text_color(theme.colors.apagado)
                        .cursor_pointer()
                        .hover(move |s| s.bg(tab_close_hover_bg).text_color(tab_close_hover_fg))
                        .child("×");
                    sequenced_click(
                        close_btn,
                        actions,
                        ClickTarget::CloseTab(tab_id),
                        move |_, _, window, cx| on_close_tab(tab_id, window, cx),
                    )
                };
                let menu_btn = div()
                    .id(SharedString::from(format!("sidebar-tab-menu-{}", tab_id.0)))
                    .w(px(18.0))
                    .h(px(18.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme.geometry.radius_compact)
                    .text_size(px(12.0))
                    .text_color(theme.colors.apagado)
                    .cursor_pointer()
                    .hover(move |s| s.bg(action_hover_bg).text_color(action_hover_fg))
                    .child("⋮");
                let menu_btn = sequenced_click(
                    menu_btn,
                    actions,
                    ClickTarget::TabMenu(tab_id),
                    move |ev, _, window, cx| {
                        on_open_tab_menu_btn(project_id, tab_id, ev.position(), window, cx);
                    },
                );

                div()
                    .w(right_slot_width)
                    .h(px(right_slot_height))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        div()
                            .h(px(22.0))
                            .px(px(2.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(2.0))
                            .rounded(px(5.0))
                            .bg(theme.colors.grafite)
                            .border_1()
                            .border_color(overlay_hairline(theme))
                            .child(menu_btn)
                            .child(second_btn),
                    )
            } else {
                let mut default_meta = div()
                    .w(right_slot_width)
                    .h(px(right_slot_height))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(3.0));

                if tab.pinned {
                    default_meta = default_meta.child(
                        div()
                            .flex_shrink_0()
                            .font(mono_font(FontWeight::MEDIUM))
                            .text_size(px(10.0))
                            .text_color(theme.colors.cursor)
                            .child("\u{f435}"),
                    );
                }
                if tab.panes.len() > 1 {
                    default_meta = default_meta.child(
                        div()
                            .flex_shrink_0()
                            .px(px(3.0))
                            .rounded(theme.geometry.radius_compact)
                            .bg(theme.colors.noite.alpha(0.75))
                            .font(metric_font.clone())
                            .text_size(px(9.5))
                            .line_height(px(13.0))
                            .text_color(row_muted)
                            .child(SharedString::from(format!("{}p", tab.panes.len()))),
                    );
                }
                if let Some(hint) = tab.shortcut_hint.as_ref() {
                    default_meta = default_meta.child(
                        div()
                            .flex_shrink_0()
                            .font(metric_font.clone())
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(row_muted)
                            .child(hint.clone()),
                    );
                }
                default_meta
            };

            let middle_col = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(1.0));
            let (middle_col, trailing_slot) = if waiting.is_some() {
                let title_row = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_1().min_w(px(0.0)).child(title_line))
                    .child(right_slot);
                (middle_col.child(title_row).child(subline_el), None)
            } else {
                (
                    middle_col.child(title_line).child(subline_el),
                    Some(right_slot),
                )
            };

            let mut row_inner = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(badge_el)
                .child(middle_col)
                .children(trailing_slot);

            if is_dragged_ghost {
                row_inner = row_inner.opacity(0.25);
            }

            if waiting.is_some() {
                tab_row = tab_row
                    .relative()
                    .child(waiting_mark(theme, tab_id, is_tab_active));
            }
            tab_row = tab_row.child(row_inner);

            // Unified tab slot wrapping the tab row and any indented split sub-pane rows so
            // dragging across a split tab's children has zero dead zone and smooth hysteresis.
            let mut tab_group = div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(ROW_GAP))
                .on_drag_move::<DraggedTab>(move |ev, window, cx| {
                    if !ev.bounds.contains(&ev.event.position) {
                        return;
                    }
                    let drag = ev.drag(cx);
                    if drag.tab_id == tab_id {
                        return;
                    }
                    on_drag_move_tab(
                        SidebarTabDragMove {
                            dragged_tab_id: drag.tab_id,
                            target_project_id: project_id,
                            target_index: tab_idx,
                            pointer_y: f32::from(ev.event.position.y),
                            bounds_top: f32::from(ev.bounds.origin.y),
                            bounds_height: f32::from(ev.bounds.size.height),
                        },
                        window,
                        cx,
                    );
                })
                .on_drop::<DraggedTab>(move |_, window, cx| {
                    on_finish_drag_tab(window, cx);
                })
                .child(tab_row);

            // Pixel-aligned indented split sub-pane rows underneath when the tab is split.
            if tab.panes.len() > 1 {
                for pane in &tab.panes {
                    let pane_id = pane.id;
                    let on_select_pane = Rc::clone(&actions.on_select_pane);
                    let on_rename_pane = Rc::clone(&actions.on_start_rename_pane);
                    let on_pane_menu = Rc::clone(&actions.on_open_pane_menu);
                    let is_renaming_pane = inline_rename.is_some_and(|r| {
                        r.matches(RenameTarget::Pane(pane_id), RenameSurface::Sidebar)
                    });

                    let pane_label_el = if is_renaming_pane && let Some(rename) = inline_rename {
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .child(render_inline_rename_input(
                                theme,
                                rename,
                                metric_font.clone(),
                                px(11.5),
                                px(15.0),
                            ))
                            .into_any_element()
                    } else {
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .h(px(20.0))
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .child(div().w_full().truncate().child(pane.label.clone()))
                            .into_any_element()
                    };

                    let mut pane_row = div()
                        .id(SharedString::from(format!(
                            "sidebar-pane-row-{}",
                            pane_id.0
                        )))
                        .w_full()
                        .h(px(PANE_ROW_HEIGHT))
                        .flex_shrink_0()
                        .pl(px(19.0 + SECTION_BORDER_WIDTH))
                        .pr(px(6.0 - ROW_INSET))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .font(metric_font.clone())
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .hover(move |s| s.bg(hover_surface))
                        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                            cx.stop_propagation();
                            on_pane_menu(tab_id, pane_id, ev.position, window, cx);
                        })
                        // Vertically centered 2px moss active indicator bar.
                        .child(
                            div()
                                .w(px(2.0))
                                .h(px(14.0))
                                .flex_shrink_0()
                                .rounded(theme.geometry.radius_pill)
                                .bg(if pane.active {
                                    theme.colors.luz
                                } else {
                                    idle_mark(theme, section_surface)
                                }),
                        )
                        // Clean inline 14px glyph + 6px status dot (zero clipped circular dots).
                        .child(session_glyph_with_status(
                            theme,
                            pane.badge,
                            pane.cursor_state,
                            14.0,
                            pane.active,
                            workspace_glyph_ink(theme, project.color),
                        ))
                        .child(pane_label_el);

                    pane_row = pane_row.text_color(if pane.active {
                        theme.colors.papel
                    } else {
                        muted
                    });
                    if is_dragged_ghost {
                        pane_row = pane_row.opacity(0.25);
                    }

                    tab_group = tab_group.child(sequenced_click(
                        pane_row,
                        actions,
                        ClickTarget::Pane(pane_id),
                        move |_, repeat, window, cx| {
                            if repeat {
                                on_rename_pane(pane_id, window, cx);
                            } else {
                                on_select_pane(pane_id, window, cx);
                            }
                        },
                    ));
                }
            }

            tabs_col = tabs_col.child(tab_group);
        }

        body = body.child(
            div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .gap(px(RAIL_GAP))
                .pr(px(ROW_INSET))
                .pb(px(ROW_INSET))
                .child(div().w(px(RAIL_SPACE)).flex_shrink_0())
                .child(tabs_col),
        );
        section_content = section_content.child(Accordion::new(
            body_id,
            !project.collapsed,
            animate_accordion,
            px(body_height),
            body,
        ));
        // Anchored to the bottom and cropped from above: a shorter quad would shrink its radius.
        section_content = section_content.child(
            div()
                .absolute()
                .left(px(-SECTION_BORDER_WIDTH))
                .top(px(rail_top))
                .bottom(px(-SECTION_BORDER_WIDTH))
                .w(theme.geometry.radius_control * 2.0)
                .overflow_hidden()
                .child(
                    workspace_edge(theme, project.color)
                        .bottom_0()
                        .h(px(tabs_height + RAIL_GAP)),
                ),
        );
        project_list = project_list.child(section.child(section_content));
    }

    // Spacious empty-canvas zone below workspace sections:
    // - Double-click opens a Quick Terminal cleanly.
    // - Dragging a workspace past the last section live-reorders it to the end.
    let on_drag_ws_tail = Rc::clone(&actions.on_drag_workspace_to_end);
    let on_finish_drag_tail = Rc::clone(&actions.on_finish_drag);
    project_list = project_list.child(
        div()
            .id("sidebar-empty-drop-tail")
            .flex_1()
            .min_h(px(48.0))
            .w_full()
            .on_drag_move::<DraggedWorkspace>(move |ev, window, cx| {
                if !ev.bounds.contains(&ev.event.position) {
                    return;
                }
                let drag = ev.drag(cx);
                on_drag_ws_tail(drag.project_id, window, cx);
            })
            .on_drop::<DraggedWorkspace>(move |_, window, cx| {
                on_finish_drag_tail(window, cx);
            }),
    );

    // Window-wide, so the sequence also sees presses outside the sidebar and on occluding
    // overlays, and a workspace rename completes wherever its second click is released.
    let clicks_begin = Rc::clone(&actions.clicks);
    let clicks_release = Rc::clone(&actions.clicks);
    let on_double_click_name = Rc::clone(&actions.on_double_click_workspace_name);
    let sequence_listeners = canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, _| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let clicks = clicks_begin.get();
                clicks_begin.set(if ev.button == MouseButton::Left {
                    clicks.begin(ev.click_count)
                } else {
                    clicks.forget()
                });
            });
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                // macOS reports the release of a left press as Right while Ctrl is down. A real
                // right press ends the sequence first, so it cannot complete a rename.
                if phase != DispatchPhase::Capture
                    || !matches!(ev.button, MouseButton::Left | MouseButton::Right)
                {
                    return;
                }
                let (clicks, rename) = clicks_release.get().release();
                clicks_release.set(clicks);
                if let Some((project_id, reverse_toggle)) = rename {
                    on_double_click_name(project_id, reverse_toggle, window, cx);
                }
            });
        },
    )
    .absolute()
    .size_0();

    let clicks = Rc::clone(&actions.clicks);
    let on_press = Rc::clone(&actions.on_press);

    div()
        .id("termoth-sidebar")
        .w_full()
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .bg(theme.colors.carvao)
        // Runs before any row. A drag that starts from the second press of a workspace
        // double-click drops the rename and restores the section.
        .capture_any_mouse_down(move |ev, window, cx| {
            on_press(window, cx);
            if ev.button != MouseButton::Left {
                return;
            }
            match clicks.get().claim(ev.click_count) {
                PressClaim::Pass => {}
                PressClaim::RenameOnRelease => clicks.set(clicks.get().arm_rename()),
                PressClaim::Swallow => cx.stop_propagation(),
            }
        })
        .child(sequence_listeners)
        .child(header)
        .child(project_list)
        .child(waiting_recheck(&actions.list_scroll, waiting_spans, hidden))
        .child(
            div()
                .w_full()
                .h(px(WAITING_STRIP_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .children(edge_marker(
                    theme,
                    hidden_below,
                    ClickTarget::WaitingBelow,
                    actions,
                )),
        )
        .into_any_element()
}
