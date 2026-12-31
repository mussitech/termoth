use std::fmt;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Empty, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
    relative,
};
use termoth_protocol::PaneId;
use termoth_ui::TermothTheme;
use termoth_ui::layout::{
    MAX_SPLIT_DEPTH, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, SplitAxis, SplitBranch, SplitNode, TabId,
};

use crate::chrome::UiCallback2;

/// Callback invoked continuously while dragging a split divider handle.
pub type SplitResizeCallback = UiCallback2<Vec<SplitBranch>, f32>;

/// Pane renderer callback injected into [`render_split_node`].
pub type PaneRenderer<'a> = &'a dyn Fn(PaneId, bool, &mut Window, &mut App) -> AnyElement;

/// Drag payload identifying which tab and internal [`SplitNode::Split`] divider is actively dragged.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SplitDragPayload {
    tab_id: TabId,
    path: Vec<SplitBranch>,
    axis: SplitAxis,
}

/// Invisible drag ghost view so divider resizing updates the live split layout directly without
/// floating a visual copy under the pointer.
struct EmptyDragGhost;

impl Render for EmptyDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Shared rendering context passed into [`render_split_node`].
pub struct SplitViewContext<'a> {
    pub tab_id: TabId,
    pub active_pane: PaneId,
    pub theme: &'a TermothTheme,
    pub on_resize: &'a SplitResizeCallback,
    pub render_pane: PaneRenderer<'a>,
}

impl fmt::Debug for SplitViewContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitViewContext")
            .field("tab_id", &self.tab_id)
            .field("active_pane", &self.active_pane)
            .finish_non_exhaustive()
    }
}

/// Renders a recursive binary [`SplitNode`] workspace tree with `1px` visual hairline dividers
/// (`theme.colors.linha`) centered inside an `8px` interactive drag hitbox overlaid above both
/// child panes (zero CLS, zero hitbox stealing).
#[must_use]
pub fn render_split_node(
    node: &SplitNode,
    ctx: &SplitViewContext<'_>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let mut path = Vec::new();
    render_split_node_recursive(node, &mut path, 0, ctx, window, cx)
}

fn render_split_node_recursive(
    node: &SplitNode,
    path: &mut Vec<SplitBranch>,
    depth: usize,
    ctx: &SplitViewContext<'_>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if depth > MAX_SPLIT_DEPTH {
        return div()
            .size_full()
            .bg(ctx.theme.colors.noite)
            .into_any_element();
    }

    match node {
        SplitNode::Leaf(pane_id) => {
            let is_focused = *pane_id == ctx.active_pane;
            div()
                .size_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .child((ctx.render_pane)(*pane_id, is_focused, window, cx))
                .into_any_element()
        }
        SplitNode::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let clamped_ratio = if ratio.is_finite() {
                ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
            } else {
                0.5
            };
            let second_ratio = 1.0 - clamped_ratio;
            let current_path = path.clone();
            let path_key = format_split_path(&current_path);

            path.push(SplitBranch::First);
            let first_elem = render_split_node_recursive(first, path, depth + 1, ctx, window, cx);
            path.pop();

            path.push(SplitBranch::Second);
            let second_elem = render_split_node_recursive(second, path, depth + 1, ctx, window, cx);
            path.pop();

            let first_box = div()
                .flex_grow(clamped_ratio)
                .flex_shrink_1()
                .flex_basis(px(0.0))
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .child(first_elem);

            let second_box = div()
                .flex_grow(second_ratio)
                .flex_shrink_1()
                .flex_basis(px(0.0))
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .child(second_elem);

            let visual_px = ctx.theme.geometry.split_divider_visual;
            let hairline = match *axis {
                SplitAxis::Horizontal => div()
                    .w(visual_px)
                    .h_full()
                    .flex_shrink_0()
                    .bg(ctx.theme.colors.linha),
                SplitAxis::Vertical => div()
                    .h(visual_px)
                    .w_full()
                    .flex_shrink_0()
                    .bg(ctx.theme.colors.linha),
            };

            let divider_overlay = build_divider_overlay(
                ctx.theme,
                ctx.tab_id,
                *axis,
                clamped_ratio,
                &current_path,
                &path_key,
            );

            let resize_cb = Arc::clone(ctx.on_resize);
            let move_tab_id = ctx.tab_id;
            let move_path = current_path;
            let split_axis = *axis;

            let container = match split_axis {
                SplitAxis::Horizontal => div().flex().flex_row(),
                SplitAxis::Vertical => div().flex().flex_col(),
            };

            // Render `divider_overlay` AFTER `second_box` inside this `.relative()` flex container
            // so GPUI hit-testing evaluates the full `8px` drag hitbox above both `first_box` and
            // `second_box` without either pane stealing half of the drag target.
            container
                .relative()
                .size_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .on_drag_move::<SplitDragPayload>(move |event, window, cx| {
                    let drag = event.drag(cx);
                    if drag.tab_id != move_tab_id
                        || drag.path != move_path
                        || drag.axis != split_axis
                    {
                        return;
                    }
                    let new_ratio = match split_axis {
                        SplitAxis::Horizontal => {
                            let width = f32::from(event.bounds.size.width);
                            if width <= 0.0 {
                                return;
                            }
                            f32::from(event.event.position.x - event.bounds.origin.x) / width
                        }
                        SplitAxis::Vertical => {
                            let height = f32::from(event.bounds.size.height);
                            if height <= 0.0 {
                                return;
                            }
                            f32::from(event.event.position.y - event.bounds.origin.y) / height
                        }
                    };
                    if new_ratio.is_finite() {
                        resize_cb(move_path.clone(), new_ratio, window, cx);
                    }
                })
                .child(first_box)
                .child(hairline)
                .child(second_box)
                .child(divider_overlay)
                .into_any_element()
        }
    }
}

fn build_divider_overlay(
    theme: &TermothTheme,
    tab_id: TabId,
    axis: SplitAxis,
    clamped_ratio: f32,
    path: &[SplitBranch],
    path_key: &str,
) -> AnyElement {
    let visual_px = theme.geometry.split_divider_visual;
    let hitbox_px = theme.geometry.split_divider_hitbox;
    let half_hitbox = px(f32::from(hitbox_px) * 0.5);
    let overhang = px((f32::from(hitbox_px) - f32::from(visual_px)) * 0.5);
    let hover_group = SharedString::from(format!("split-divider-group-{}-{path_key}", tab_id.0));
    let drag_payload = SplitDragPayload {
        tab_id,
        path: path.to_vec(),
        axis,
    };
    let accent = theme.colors.asa;

    match axis {
        SplitAxis::Horizontal => div()
            .id(SharedString::from(format!(
                "split-hitbox-{}-{path_key}",
                tab_id.0
            )))
            .group(hover_group.clone())
            .absolute()
            .top(px(0.0))
            .bottom(px(0.0))
            .left(relative(clamped_ratio))
            .ml(-half_hitbox)
            .w(hitbox_px)
            .cursor_col_resize()
            .on_drag(drag_payload, |_, _, _, cx| cx.new(|_| EmptyDragGhost))
            .child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .left(overhang)
                    .w(visual_px)
                    .bg(gpui::transparent_black())
                    .group_hover(hover_group, move |s| s.bg(accent)),
            )
            .into_any_element(),
        SplitAxis::Vertical => div()
            .id(SharedString::from(format!(
                "split-hitbox-{}-{path_key}",
                tab_id.0
            )))
            .group(hover_group.clone())
            .absolute()
            .left(px(0.0))
            .right(px(0.0))
            .top(relative(clamped_ratio))
            .mt(-half_hitbox)
            .h(hitbox_px)
            .cursor_row_resize()
            .on_drag(drag_payload, |_, _, _, cx| cx.new(|_| EmptyDragGhost))
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .top(overhang)
                    .h(visual_px)
                    .bg(gpui::transparent_black())
                    .group_hover(hover_group, move |s| s.bg(accent)),
            )
            .into_any_element(),
    }
}

fn format_split_path(path: &[SplitBranch]) -> String {
    if path.is_empty() {
        return "root".to_owned();
    }
    let mut out = String::with_capacity(path.len());
    for branch in path {
        match branch {
            SplitBranch::First => out.push('L'),
            SplitBranch::Second => out.push('R'),
        }
    }
    out
}
