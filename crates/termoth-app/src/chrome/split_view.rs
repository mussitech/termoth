use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Empty, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use termoth_protocol::PaneId;
use termoth_ui::TermothTheme;
use termoth_ui::layout::{
    MAX_SPLIT_DEPTH, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, SplitAxis, SplitBranch, SplitNode,
};

/// Callback invoked continuously while dragging a split divider handle.
pub type SplitResizeCallback = Arc<dyn Fn(Vec<SplitBranch>, f32, &mut Window, &mut App)>;

/// Drag payload identifying which internal [`SplitNode::Split`] divider is actively being dragged.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SplitDragPayload {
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

/// Renders a recursive binary [`SplitNode`] workspace tree with `1px` visual hairline dividers
/// (`theme.colors.linha`) centered inside an `8px` interactive drag hitbox (zero CLS).
///
/// Accepts `render_pane: &dyn Fn(PaneId, bool, &mut Window, &mut App) -> AnyElement` so a
/// dedicated GPU terminal canvas plugs directly in with zero coupling.
#[must_use]
pub fn render_split_node(
    node: &SplitNode,
    active_pane: PaneId,
    theme: &TermothTheme,
    on_resize: &SplitResizeCallback,
    render_pane: &dyn Fn(PaneId, bool, &mut Window, &mut App) -> AnyElement,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let mut path = Vec::new();
    render_split_node_recursive(
        node,
        active_pane,
        &mut path,
        0,
        theme,
        on_resize,
        render_pane,
        window,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_split_node_recursive(
    node: &SplitNode,
    active_pane: PaneId,
    path: &mut Vec<SplitBranch>,
    depth: usize,
    theme: &TermothTheme,
    on_resize: &SplitResizeCallback,
    render_pane: &dyn Fn(PaneId, bool, &mut Window, &mut App) -> AnyElement,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if depth > MAX_SPLIT_DEPTH {
        return div().size_full().bg(theme.colors.noite).into_any_element();
    }

    match node {
        SplitNode::Leaf(pane_id) => {
            let is_focused = *pane_id == active_pane;
            div()
                .size_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .child(render_pane(*pane_id, is_focused, window, cx))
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
            let first_elem = render_split_node_recursive(
                first,
                active_pane,
                path,
                depth + 1,
                theme,
                on_resize,
                render_pane,
                window,
                cx,
            );
            path.pop();

            path.push(SplitBranch::Second);
            let second_elem = render_split_node_recursive(
                second,
                active_pane,
                path,
                depth + 1,
                theme,
                on_resize,
                render_pane,
                window,
                cx,
            );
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

            let divider = build_divider(theme, *axis, &current_path, &path_key);

            let resize_cb = Arc::clone(on_resize);
            let move_path = current_path;
            let split_axis = *axis;

            let container = match split_axis {
                SplitAxis::Horizontal => div().flex().flex_row(),
                SplitAxis::Vertical => div().flex().flex_col(),
            };

            container
                .size_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .on_drag_move::<SplitDragPayload>(move |event, window, cx| {
                    let drag = event.drag(cx);
                    if drag.path != move_path || drag.axis != split_axis {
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
                .child(divider)
                .child(second_box)
                .into_any_element()
        }
    }
}

fn build_divider(
    theme: &TermothTheme,
    axis: SplitAxis,
    path: &[SplitBranch],
    path_key: &str,
) -> AnyElement {
    let visual_px = theme.geometry.split_divider_visual;
    let hitbox_px = theme.geometry.split_divider_hitbox;
    let overhang = px((f32::from(hitbox_px) - f32::from(visual_px)) * 0.5);
    let hover_group = SharedString::from(format!("split-divider-group-{path_key}"));
    let drag_payload = SplitDragPayload {
        path: path.to_vec(),
        axis,
    };
    let accent = theme.colors.asa;

    match axis {
        SplitAxis::Horizontal => {
            // 1px vertical hairline occupying exact 1px layout width, with an 8px centered
            // transparent drag hitbox overlaid via absolute positioning (zero CLS).
            let hitbox = div()
                .id(SharedString::from(format!("split-hitbox-{path_key}")))
                .group(hover_group.clone())
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .left(-overhang)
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
                        .bg(theme.colors.linha)
                        .group_hover(hover_group, move |s| s.bg(accent)),
                );

            div()
                .relative()
                .w(visual_px)
                .h_full()
                .flex_shrink_0()
                .bg(theme.colors.linha)
                .child(hitbox)
                .into_any_element()
        }
        SplitAxis::Vertical => {
            // 1px horizontal hairline occupying exact 1px layout height, with an 8px centered
            // transparent drag hitbox overlaid via absolute positioning (zero CLS).
            let hitbox = div()
                .id(SharedString::from(format!("split-hitbox-{path_key}")))
                .group(hover_group.clone())
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .top(-overhang)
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
                        .bg(theme.colors.linha)
                        .group_hover(hover_group, move |s| s.bg(accent)),
                );

            div()
                .relative()
                .h(visual_px)
                .w_full()
                .flex_shrink_0()
                .bg(theme.colors.linha)
                .child(hitbox)
                .into_any_element()
        }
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
