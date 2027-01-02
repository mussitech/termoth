use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, BoxShadow, Context, Div, Empty, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point, Render,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, px, relative,
};
use termoth_protocol::PaneId;
use termoth_theme::CursorState;
use termoth_ui::layout::{
    MAX_SPLIT_DEPTH, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, SplitAxis, SplitBranch, SplitNode, TabId,
};
use termoth_ui::{SessionBadgeKind, TermothTheme, mono_font};

use crate::agent_panes::{PaneBar, pane_bar};
use crate::chrome::agent_header::{AgentHeader, render_agent_items};
use crate::chrome::drag_preview::{DragPreviewView, DraggedPane};
use crate::chrome::resume_header::{
    CLOSE_WIDTH, PaneControls, ResumeActions, ResumeHeader, render_resume_items,
};
use crate::chrome::{
    InlineRenameState, RenameSurface, RenameTarget, UiAction, UiCallback, UiCallback2, UiCallback3,
    chrome_glyph_ink, quiet_session_badge_with_status, render_inline_rename_input,
    session_glyph_with_status, srgb, ui_label_font,
};

/// Callback invoked continuously while dragging a split divider handle.
pub type SplitResizeCallback = UiCallback2<Vec<SplitBranch>, f32>;

/// Pane renderer callback injected into [`render_split_node`].
pub type PaneRenderer<'a> = &'a dyn Fn(PaneId, bool, PaneSpan, &mut Window, &mut App) -> AnyElement;

/// Per-pane header metadata used to render the `26px` split pane usability bar.
#[derive(Debug, Clone)]
pub struct PaneHeaderInfo {
    pub title: SharedString,
    pub badge: SessionBadgeKind,
    pub cursor_state: CursorState,
    /// Takes the title's place, and shows the header on a lone pane too.
    pub resume: Option<ResumeHeader>,
    /// The same for the agent running there; the resume offer comes first.
    pub agent: Option<AgentHeader>,
}

/// Interactive callbacks exposed by each `26px` split pane usability header bar.
pub struct SplitPaneActions {
    pub on_focus_pane: UiCallback<PaneId>,
    pub on_split_pane: UiCallback2<PaneId, SplitAxis>,
    pub on_toggle_zoom: UiCallback2<TabId, PaneId>,
    pub on_close_pane: UiCallback<PaneId>,
    pub on_start_drag_pane: UiCallback2<TabId, PaneId>,
    pub on_swap_panes: UiCallback3<TabId, PaneId, PaneId>,
    pub on_finish_drag: UiAction,
    pub on_start_rename_pane: UiCallback<PaneId>,
    pub on_open_pane_menu: UiCallback3<TabId, PaneId, Point<Pixels>>,
    pub on_dismiss_rename: UiAction,
    pub resume: ResumeActions,
    pub on_open_ask: UiCallback<PaneId>,
}

impl fmt::Debug for SplitPaneActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitPaneActions").finish_non_exhaustive()
    }
}

/// Drag payload identifying which tab and internal [`SplitNode::Split`] divider is actively dragged.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SplitDragPayload {
    tab_id: TabId,
    path: Vec<SplitBranch>,
    axis: SplitAxis,
}

/// Invisible drag ghost view so divider resizing updates the live split layout directly without
/// floating a visual copy under the pointer.
pub(crate) struct EmptyDragGhost;

impl Render for EmptyDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Where a pane is across its tab.
#[derive(Debug, Clone, Copy)]
pub struct PaneSpan {
    /// From the tab's left edge.
    pub left: f32,
    pub width: f32,
    /// The pane reaches the tab's bottom edge.
    pub at_bottom: bool,
}

/// Shared rendering context passed into [`render_split_node`].
pub struct SplitViewContext<'a> {
    pub tab_id: TabId,
    pub active_pane: PaneId,
    pub zoomed_pane: Option<PaneId>,
    pub pane_count: usize,
    /// Logical pixels the whole tab is wide.
    pub width: f32,
    pub pane_headers: &'a HashMap<PaneId, PaneHeaderInfo>,
    pub inline_rename: Option<&'a InlineRenameState>,
    pub dragging_pane: Option<PaneId>,
    pub theme: &'a TermothTheme,
    pub on_resize: &'a SplitResizeCallback,
    pub pane_actions: &'a SplitPaneActions,
    pub render_pane: PaneRenderer<'a>,
}

impl fmt::Debug for SplitViewContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitViewContext")
            .field("tab_id", &self.tab_id)
            .field("active_pane", &self.active_pane)
            .field("zoomed_pane", &self.zoomed_pane)
            .field("pane_count", &self.pane_count)
            .field("dragging_pane", &self.dragging_pane)
            .finish_non_exhaustive()
    }
}

/// Renders a recursive binary [`SplitNode`] workspace tree with single-pixel `1px` structural
/// hairlines centered inside an `8px` interactive drag hitbox, unified full-pane active focus
/// framing across header + terminal canvas (zero double borders, zero layout shift on focus
/// change), and pixel-aligned `26px` per-pane usability bars (hidden on single unzoomed panes).
#[must_use]
pub fn render_split_node(
    node: &SplitNode,
    ctx: &SplitViewContext<'_>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if let Some(zoomed_id) = ctx.zoomed_pane
        && node.contains_pane(zoomed_id)
    {
        return render_pane_leaf(
            zoomed_id,
            true,
            PaneSpan {
                left: 0.0,
                width: ctx.width,
                at_bottom: true,
            },
            ctx,
            window,
            cx,
        );
    }

    let mut path = Vec::new();
    render_split_node_recursive(
        node,
        &mut path,
        0,
        PaneSpan {
            left: 0.0,
            width: ctx.width,
            at_bottom: true,
        },
        ctx,
        window,
        cx,
    )
}

fn render_pane_leaf(
    pane_id: PaneId,
    is_focused: bool,
    span: PaneSpan,
    ctx: &SplitViewContext<'_>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let info = ctx.pane_headers.get(&pane_id);
    let show_header = pane_bar(
        ctx.pane_count >= 2 || ctx.zoomed_pane.is_some(),
        info.is_some_and(|info| info.resume.is_some()),
        info.is_some_and(|info| info.agent.is_some()),
    ) != PaneBar::None;
    let is_tiled_multi = ctx.pane_count >= 2 && ctx.zoomed_pane.is_none();
    let canvas_el = (ctx.render_pane)(pane_id, is_focused, span, window, cx);

    if !show_header {
        return div()
            .size_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .child(canvas_el)
            .into_any_element();
    }

    let theme = ctx.theme;
    let tab_id = ctx.tab_id;
    let header_bar = render_pane_header_bar(pane_id, is_focused, span.width, ctx);
    let drop_highlight = theme.colors.luz;
    let on_swap = Rc::clone(&ctx.pane_actions.on_swap_panes);
    let on_finish_drag = Rc::clone(&ctx.pane_actions.on_finish_drag);

    // Unified full-pane panel: in multi-pane mode BOTH active and inactive reserve an exact `1px`
    // border box so focus switches cause 0px layout shift while inactive panes stay transparent
    // (avoiding double borders against the shared 1px split hairline) and the active pane is
    // distinguished cleanly via surface elevation + crisp neutral hairline (zero loud neon box).
    let mut container = div()
        .id(SharedString::from(format!(
            "split-pane-container-{}",
            pane_id.0
        )))
        .size_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .bg(theme.colors.noite)
        .can_drop(move |drag_any, _, _| {
            drag_any
                .downcast_ref::<DraggedPane>()
                .is_some_and(|drag| drag.tab_id == tab_id && drag.pane_id != pane_id)
        })
        .drag_over::<DraggedPane>(move |s, _, _, _| s.border_color(drop_highlight))
        .on_drop::<DraggedPane>(move |drag, window, cx| {
            if drag.tab_id == tab_id && drag.pane_id != pane_id {
                on_swap(tab_id, drag.pane_id, pane_id, window, cx);
            } else {
                on_finish_drag(window, cx);
            }
        });

    if is_tiled_multi {
        container = container.border_1().border_color(if is_focused {
            theme.colors.papel.alpha(0.14)
        } else {
            gpui::transparent_black()
        });
    }

    container
        .child(header_bar)
        .child(
            div()
                .flex_1()
                .w_full()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .overflow_hidden()
                .child(canvas_el),
        )
        .into_any_element()
}

/// Padding, the glyph and its gap, and the start of a title.
const PLAIN_HEADER_WIDTH: f32 = 16.0 + 20.0 + 32.0;

fn render_pane_header_bar(
    pane_id: PaneId,
    is_focused: bool,
    width: f32,
    ctx: &SplitViewContext<'_>,
) -> AnyElement {
    let theme = ctx.theme;
    let tab_id = ctx.tab_id;
    let is_zoomed = ctx.zoomed_pane == Some(pane_id);
    let is_dragged_source = ctx.dragging_pane == Some(pane_id);
    let (label_font, _, _) = ui_label_font(theme);

    // A lone pane shows the header only for a session or an agent: nothing to split or drag.
    let lone = ctx.pane_count < 2 && ctx.zoomed_pane.is_none();
    let resume = ctx
        .pane_headers
        .get(&pane_id)
        .and_then(|info| info.resume.as_ref());
    let agent = ctx
        .pane_headers
        .get(&pane_id)
        .and_then(|info| info.agent.as_ref())
        .filter(|_| resume.is_none());
    let fallback_title = SharedString::from("Shell");
    let (title, badge, cursor_state) = match ctx.pane_headers.get(&pane_id) {
        Some(info) => (info.title.clone(), info.badge, info.cursor_state),
        None => (fallback_title, SessionBadgeKind::Shell, CursorState::Idle),
    };

    let header_bg = if is_focused {
        srgb(0x1f, 0x21, 0x24)
    } else {
        srgb(0x15, 0x16, 0x18)
    };
    let header_bottom_border = if is_focused {
        theme.colors.papel.alpha(0.09)
    } else {
        theme.colors.papel.alpha(0.06)
    };
    let inactive_title_color = theme.colors.apagado.alpha(0.75);

    let drag_payload = DraggedPane {
        tab_id,
        pane_id,
        title: title.clone(),
        badge,
        cursor_state,
    };

    let on_focus = Rc::clone(&ctx.pane_actions.on_focus_pane);
    let on_rename = Rc::clone(&ctx.pane_actions.on_start_rename_pane);
    let on_start_drag = Rc::clone(&ctx.pane_actions.on_start_drag_pane);
    let on_menu = Rc::clone(&ctx.pane_actions.on_open_pane_menu);
    let on_split_right = Rc::clone(&ctx.pane_actions.on_split_pane);
    let on_split_down = Rc::clone(&ctx.pane_actions.on_split_pane);
    let on_zoom = Rc::clone(&ctx.pane_actions.on_toggle_zoom);
    let on_close = Rc::clone(&ctx.pane_actions.on_close_pane);
    let on_dismiss_header = Rc::clone(&ctx.pane_actions.on_dismiss_rename);
    let on_dismiss_close = Rc::clone(&ctx.pane_actions.on_dismiss_rename);

    // Single-surface zero-CLS inline rename: mounts ONLY when initiated on PaneHeader.
    let is_renaming = ctx
        .inline_rename
        .is_some_and(|r| r.matches(RenameTarget::Pane(pane_id), RenameSurface::PaneHeader));

    let fit = resume
        .filter(|_| !is_renaming)
        .map(|resume| resume.fit(width, lone));
    let agent_fit = agent
        .filter(|_| !is_renaming)
        .map(|agent| agent.fit(width, lone));
    // Padding, the glyph and the start of the title are kept before any control but close.
    let controls = match (lone, fit, agent_fit) {
        (true, ..) => PaneControls::default(),
        (false, Some(fit), _) => fit.controls,
        (false, None, Some(fit)) => fit.controls,
        (false, None, None) => PaneControls::fit(width - PLAIN_HEADER_WIDTH - CLOSE_WIDTH),
    };
    let title_el = if let Some(resume) = resume
        && let Some(fit) = fit
    {
        let actions = &ctx.pane_actions.resume;
        render_resume_items(theme, pane_id, resume, fit, actions, is_focused)
    } else if is_renaming && let Some(rename) = ctx.inline_rename {
        div()
            .flex_1()
            .min_w(px(0.0))
            .h(px(20.0))
            .flex()
            .items_center()
            .child(render_inline_rename_input(
                theme,
                rename,
                label_font,
                px(12.0),
                px(16.0),
            ))
            .into_any_element()
    } else if let Some(agent) = agent
        && let Some(fit) = agent_fit
    {
        let on_open_ask = &ctx.pane_actions.on_open_ask;
        render_agent_items(theme, pane_id, agent, fit, on_open_ask, is_focused)
    } else {
        div()
            .flex_1()
            .min_w(px(0.0))
            .h(px(20.0))
            .flex()
            .items_center()
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .truncate()
                    .font(label_font)
                    .text_size(px(12.0))
                    .line_height(px(16.0))
                    .text_color(if is_focused {
                        theme.colors.papel
                    } else {
                        inactive_title_color
                    })
                    .child(title),
            )
            .into_any_element()
    };

    let hover_bg = theme.colors.papel.alpha(0.12);
    let hover_fg = theme.colors.papel;
    let close_hover_bg = theme.colors.erro.alpha(0.22);
    let close_hover_fg = theme.colors.erro;
    let resting_icon_opacity = if is_focused { 0.65 } else { 0.35 };

    let action_btn = |id: SharedString, symbol: &'static str, active: bool| {
        let on_dismiss = Rc::clone(&ctx.pane_actions.on_dismiss_rename);
        let mut btn = div()
            .id(id)
            .w(px(22.0))
            .h(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.0))
            .font(mono_font(FontWeight::MEDIUM))
            .text_size(px(13.0))
            .line_height(px(14.0))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss(window, cx);
            });
        if active {
            btn = btn
                .bg(theme.colors.papel.alpha(0.14))
                .text_color(theme.colors.papel);
        } else {
            btn = btn
                .text_color(theme.colors.papel)
                .opacity(resting_icon_opacity)
                .hover(move |s| s.opacity(1.0).bg(hover_bg).text_color(hover_fg));
        }
        btn.child(symbol)
    };

    let split_r_btn = action_btn(
        SharedString::from(format!("pane-hdr-split-r-{}", pane_id.0)),
        "\u{eb56}",
        false,
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        on_split_right(pane_id, SplitAxis::Horizontal, window, cx);
    });

    let split_d_btn = action_btn(
        SharedString::from(format!("pane-hdr-split-d-{}", pane_id.0)),
        "\u{eb57}",
        false,
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        on_split_down(pane_id, SplitAxis::Vertical, window, cx);
    });

    let zoom_btn = action_btn(
        SharedString::from(format!("pane-hdr-zoom-{}", pane_id.0)),
        if is_zoomed { "\u{f066}" } else { "\u{f065}" },
        is_zoomed,
    )
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        on_zoom(tab_id, pane_id, window, cx);
    });

    let close_btn = div()
        .id(SharedString::from(format!("pane-hdr-close-{}", pane_id.0)))
        .w(px(22.0))
        .h(px(22.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .text_size(px(13.5))
        .line_height(px(14.0))
        .text_color(theme.colors.papel)
        .opacity(resting_icon_opacity)
        .cursor_pointer()
        .hover(move |s| s.opacity(1.0).bg(close_hover_bg).text_color(close_hover_fg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_close(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_close(pane_id, window, cx);
        })
        .child("×");

    let header_group = SharedString::from(format!("pane-header-grp-{}", pane_id.0));
    let grip_hover_color = theme.colors.texto;
    let drop_header_bg = theme.colors.dobra.alpha(0.32);

    let mut bar = div()
        .id(SharedString::from(format!("pane-header-{}", pane_id.0)))
        .group(header_group.clone())
        .w_full()
        .h(theme.geometry.pane_header_height)
        .flex_shrink_0()
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .bg(header_bg)
        .border_b_1()
        .border_color(header_bottom_border)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_header(window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
            cx.stop_propagation();
            on_menu(tab_id, pane_id, ev.position, window, cx);
        })
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            if ev.click_count() >= 2 {
                on_rename(pane_id, window, cx);
            } else {
                on_focus(pane_id, window, cx);
            }
        })
        .can_drop(move |drag_any, _, _| {
            drag_any
                .downcast_ref::<DraggedPane>()
                .is_some_and(|drag| drag.tab_id == tab_id && drag.pane_id != pane_id)
        })
        .drag_over::<DraggedPane>(move |s, _, _, _| s.bg(drop_header_bg))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .children(controls.grip.then(|| {
                    div()
                        .flex_shrink_0()
                        .text_size(px(10.0))
                        .line_height(px(12.0))
                        .text_color(theme.colors.apagado.alpha(if is_focused {
                            0.55
                        } else {
                            0.35
                        }))
                        .group_hover(header_group, move |s| s.text_color(grip_hover_color))
                        .child("⋮⋮")
                }))
                .child(match agent {
                    Some(agent) => quiet_session_badge_with_status(
                        theme,
                        agent.kind,
                        agent.cursor_state(),
                        header_bg,
                        18.0,
                    ),
                    None => session_glyph_with_status(
                        theme,
                        resume.map_or(badge, |resume| resume.badge),
                        cursor_state,
                        14.0,
                        is_focused,
                        chrome_glyph_ink(theme),
                    ),
                })
                .child(title_el),
        )
        .children((!lone).then(|| {
            div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .children(controls.split_right.then_some(split_r_btn))
                .children(controls.split_down.then_some(split_d_btn))
                .children(controls.zoom.then_some(zoom_btn))
                .child(close_btn)
        }));

    if !lone {
        bar = bar
            .cursor_grab()
            .on_drag(drag_payload, move |drag, _, window, cx| {
                on_start_drag(tab_id, pane_id, window, cx);
                cx.new(|_| DragPreviewView::pane(drag))
            });
    }
    if is_focused {
        // Subtle `inset 0 1px 0` neutral top-rim specular reinforcing active surface elevation.
        bar = bar.shadow(vec![
            BoxShadow::new(px(0.0), px(1.0), theme.colors.papel.alpha(0.10)).inset(),
        ]);
    }
    if is_dragged_source {
        bar = bar.opacity(0.45);
    }

    bar.into_any_element()
}

fn render_split_node_recursive(
    node: &SplitNode,
    path: &mut Vec<SplitBranch>,
    depth: usize,
    span: PaneSpan,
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
            render_pane_leaf(*pane_id, is_focused, span, ctx, window, cx)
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
            let (first_span, second_span) = match axis {
                SplitAxis::Horizontal => {
                    let divider = f32::from(ctx.theme.geometry.split_divider_visual);
                    let shared = span.width - divider;
                    let first = PaneSpan {
                        width: shared * clamped_ratio,
                        ..span
                    };
                    let second = PaneSpan {
                        left: span.left + first.width + divider,
                        width: shared * second_ratio,
                        ..span
                    };
                    (first, second)
                }
                SplitAxis::Vertical => (
                    PaneSpan {
                        at_bottom: false,
                        ..span
                    },
                    span,
                ),
            };
            let current_path = path.clone();
            let path_key = format_split_path(&current_path);

            path.push(SplitBranch::First);
            let first_elem =
                render_split_node_recursive(first, path, depth + 1, first_span, ctx, window, cx);
            path.pop();

            path.push(SplitBranch::Second);
            let second_elem =
                render_split_node_recursive(second, path, depth + 1, second_span, ctx, window, cx);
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
            let divider_color = ctx.theme.colors.papel.alpha(0.10);
            let hairline = match *axis {
                SplitAxis::Horizontal => div()
                    .w(visual_px)
                    .h_full()
                    .flex_shrink_0()
                    .bg(divider_color),
                SplitAxis::Vertical => div()
                    .h(visual_px)
                    .w_full()
                    .flex_shrink_0()
                    .bg(divider_color),
            };

            let divider_overlay = build_divider_overlay(
                ctx.theme,
                ctx.tab_id,
                *axis,
                clamped_ratio,
                &current_path,
                &path_key,
            );

            let resize_cb = Rc::clone(ctx.on_resize);
            let move_tab_id = ctx.tab_id;
            let move_path = current_path;
            let split_axis = *axis;

            let container = match split_axis {
                SplitAxis::Horizontal => div().flex().flex_row(),
                SplitAxis::Vertical => div().flex().flex_col(),
            };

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
    let drag_payload = SplitDragPayload {
        tab_id,
        path: path.to_vec(),
        axis,
    };
    let id = SharedString::from(format!("split-hitbox-{}-{path_key}", tab_id.0));
    let handle = divider_handle(theme, id, axis, false);
    let handle = match axis {
        SplitAxis::Horizontal => handle
            .top(px(0.0))
            .bottom(px(0.0))
            .left(relative(clamped_ratio)),
        SplitAxis::Vertical => handle
            .left(px(0.0))
            .right(px(0.0))
            .top(relative(clamped_ratio)),
    };
    handle
        .on_drag(drag_payload, |_, _, _, cx| cx.new(|_| EmptyDragGhost))
        .into_any_element()
}

/// The drag handle of a divider: a transparent hit area centered on the position the caller sets,
/// with the accent line shown on hover and while `dragged`. [`SplitAxis::Horizontal`] separates
/// left from right.
pub(crate) fn divider_handle(
    theme: &TermothTheme,
    id: SharedString,
    axis: SplitAxis,
    dragged: bool,
) -> Stateful<Div> {
    let visual_px = theme.geometry.split_divider_visual;
    let hitbox_px = theme.geometry.split_divider_hitbox;
    let half_hitbox = px(f32::from(hitbox_px) * 0.5);
    let overhang = px((f32::from(hitbox_px) - f32::from(visual_px)) * 0.5);
    let accent = theme.colors.asa;
    let line_color = if dragged {
        accent
    } else {
        gpui::transparent_black()
    };
    let line = div()
        .absolute()
        .bg(line_color)
        .group_hover(id.clone(), move |s| s.bg(accent));
    let handle = div().id(id.clone()).group(id).absolute();

    match axis {
        SplitAxis::Horizontal => handle
            .ml(-half_hitbox)
            .w(hitbox_px)
            .cursor_col_resize()
            .child(
                line.top(px(0.0))
                    .bottom(px(0.0))
                    .left(overhang)
                    .w(visual_px),
            ),
        SplitAxis::Vertical => handle
            .mt(-half_hitbox)
            .h(hitbox_px)
            .cursor_row_resize()
            .child(line.left(px(0.0)).right(px(0.0)).top(overhang).h(visual_px)),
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
