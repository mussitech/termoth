use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, SharedString, Styled, Window, div, px,
};
use termoth_protocol::PaneId;
use termoth_theme::{CursorState, WorkspaceColor};
use termoth_ui::layout::{ProjectId, TabId};
use termoth_ui::{SessionBadgeKind, TermothTheme, mono_font};

use crate::chrome::{
    caption_font, session_badge_with_status, session_glyph_with_status, ui_body_font,
    ui_label_font, ui_semibold_font,
};

/// Maximum number of inner tab rows shown inside a dragged workspace card preview.
pub const MAX_WORKSPACE_DRAG_PREVIEW_TABS: usize = 3;

/// Chrome surface where a tab drag originated so its floating preview matches the grabbed element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragSurface {
    Sidebar,
    Titlebar,
}

/// Compact snapshot of a tab row embedded inside a dragged workspace card preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedWorkspaceTabPreview {
    pub title: SharedString,
    pub subline_branch: Option<SharedString>,
    pub subline_detail: SharedString,
    pub badge: SessionBadgeKind,
    pub cursor_state: CursorState,
    pub active: bool,
}

/// Drag payload for vertical workspace-card live reordering inside the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedWorkspace {
    pub project_id: ProjectId,
    pub name: SharedString,
    pub color: WorkspaceColor,
    pub collapsed: bool,
    pub tab_count: usize,
    pub preview_tabs: Vec<DraggedWorkspaceTabPreview>,
}

/// Drag payload for intra-workspace, cross-workspace, and titlebar live tab reordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedTab {
    pub tab_id: TabId,
    pub source_project_id: ProjectId,
    pub surface: DragSurface,
    pub title: SharedString,
    pub subline_branch: Option<SharedString>,
    pub subline_detail: SharedString,
    pub badge: SessionBadgeKind,
    pub cursor_state: CursorState,
    pub pinned: bool,
    pub card_color: WorkspaceColor,
}

/// Drag payload for swapping tiled split panes inside the active tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedPane {
    pub tab_id: TabId,
    pub pane_id: PaneId,
    pub title: SharedString,
    pub badge: SessionBadgeKind,
    pub cursor_state: CursorState,
}

/// Computes the post-removal live reorder slot during pointer drag-and-drop with midpoint
/// hysteresis and monotonic pointer-direction guards so tall-vs-short swaps never oscillate.
///
/// - Pass `current_idx = Some(cur)` when reordering inside the same container (workspace cards,
///   same-workspace sidebar tabs, or titlebar header tabs).
/// - Pass `current_idx = None` when dragging a tab across into a different workspace container.
/// - Returns `None` when no reorder should occur for this pointer sample.
#[must_use]
pub fn compute_live_reorder_target(
    current_idx: Option<usize>,
    target_idx: usize,
    pointer: f32,
    last_pointer: Option<f32>,
    bounds_start: f32,
    bounds_extent: f32,
) -> Option<usize> {
    if !pointer.is_finite()
        || !bounds_start.is_finite()
        || !bounds_extent.is_finite()
        || bounds_extent <= 0.0
    {
        return None;
    }

    let center = bounds_start + bounds_extent * 0.5;
    let hysteresis = (bounds_extent * 0.12).clamp(4.0, 12.0);
    let moving_backward = last_pointer.is_some_and(|prev| prev.is_finite() && pointer < prev);
    let moving_forward = last_pointer.is_some_and(|prev| prev.is_finite() && pointer > prev);

    match current_idx {
        Some(cur) if cur == target_idx => None,
        Some(cur) if cur < target_idx => {
            if pointer > center + hysteresis && !moving_backward {
                Some(target_idx)
            } else if pointer < center - hysteresis && cur.saturating_add(1) < target_idx {
                Some(target_idx.saturating_sub(1))
            } else {
                None
            }
        }
        Some(cur) => {
            if pointer < center - hysteresis && !moving_forward {
                Some(target_idx)
            } else if pointer > center + hysteresis && cur > target_idx.saturating_add(1) {
                Some(target_idx.saturating_add(1))
            } else {
                None
            }
        }
        None => {
            if pointer < center {
                Some(target_idx)
            } else {
                Some(target_idx.saturating_add(1))
            }
        }
    }
}

#[derive(Debug, Clone)]
enum PreviewKind {
    Workspace(DraggedWorkspace),
    Tab(DraggedTab),
    Pane(DraggedPane),
}

/// Elevated full-component floating drag preview rendered by GPUI during drag-and-drop.
///
/// Note: GPUI 0.3 automatically subtracts `active_drag.cursor_offset` (`mouse - hitbox.origin`)
/// when prepainting the drag view, so this view renders directly at the grabbed component's exact
/// footprint without applying any manual offset.
#[derive(Debug, Clone)]
pub struct DragPreviewView {
    kind: PreviewKind,
}

impl DragPreviewView {
    /// Builds a full-width floating workspace card preview preserving its color tint and tabs.
    #[must_use]
    pub fn workspace(drag: &DraggedWorkspace) -> Self {
        Self {
            kind: PreviewKind::Workspace(drag.clone()),
        }
    }

    /// Builds a floating preview matching either a full sidebar tab row or a sleek header tab pill.
    #[must_use]
    pub fn tab(drag: &DraggedTab) -> Self {
        Self {
            kind: PreviewKind::Tab(drag.clone()),
        }
    }

    /// Builds a floating preview matching a `26px` split pane header bar.
    #[must_use]
    pub fn pane(drag: &DraggedPane) -> Self {
        Self {
            kind: PreviewKind::Pane(drag.clone()),
        }
    }
}

impl Render for DragPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<TermothTheme>().clone();
        let (semibold_font, _, _) = ui_semibold_font(&theme);
        let (label_font, _, _) = ui_label_font(&theme);
        let (body_font, _, _) = ui_body_font(&theme);
        let (cap_font, _, _) = caption_font(&theme);

        match &self.kind {
            PreviewKind::Workspace(ws) => {
                let card_colors = theme.workspace_card_colors(ws.color);
                let count_label = if ws.tab_count == 1 {
                    SharedString::from("1 tab")
                } else {
                    SharedString::from(format!("{} tabs", ws.tab_count))
                };

                let mut card = div()
                    .w(px(228.0))
                    .p(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .rounded(px(10.0))
                    .bg(card_colors.card_bg)
                    .border_1()
                    .border_color(theme.colors.luz)
                    .shadow(theme.overlay_shadows())
                    .opacity(0.94)
                    .child(
                        div()
                            .w_full()
                            .px(px(2.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(12.0))
                                    .text_color(theme.colors.apagado)
                                    .child(if ws.collapsed { "›" } else { "⌄" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .h(px(18.0))
                                            .flex()
                                            .items_center()
                                            .truncate()
                                            .font(semibold_font)
                                            .text_size(px(13.0))
                                            .line_height(px(17.0))
                                            .text_color(theme.colors.papel)
                                            .child(ws.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .h(px(14.0))
                                            .flex()
                                            .items_center()
                                            .font(cap_font.clone())
                                            .text_size(px(11.0))
                                            .line_height(px(14.0))
                                            .text_color(theme.colors.apagado)
                                            .child(count_label),
                                    ),
                            ),
                    );

                if !ws.collapsed && !ws.preview_tabs.is_empty() {
                    let mut rows = div().w_full().flex().flex_col().gap(px(3.0));
                    for tab in ws.preview_tabs.iter().take(MAX_WORKSPACE_DRAG_PREVIEW_TABS) {
                        let row_bg = if tab.active {
                            card_colors.tab_active_bg
                        } else {
                            card_colors.card_bg
                        };
                        let subline = if let Some(branch) = tab.subline_branch.as_ref() {
                            SharedString::from(format!("\u{e725} {branch}"))
                        } else {
                            tab.subline_detail.clone()
                        };
                        rows = rows.child(
                            div()
                                .w_full()
                                .h(px(40.0))
                                .px(px(6.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .rounded(theme.geometry.radius_control)
                                .bg(row_bg)
                                .border_1()
                                .border_color(if tab.active {
                                    card_colors.card_border
                                } else {
                                    gpui::transparent_black()
                                })
                                .child(session_badge_with_status(
                                    &theme,
                                    tab.badge,
                                    tab.cursor_state,
                                    row_bg,
                                    22.0,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .justify_center()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .font(if tab.active {
                                                    label_font.clone()
                                                } else {
                                                    body_font.clone()
                                                })
                                                .text_size(px(12.0))
                                                .line_height(px(15.0))
                                                .text_color(if tab.active {
                                                    theme.colors.papel
                                                } else {
                                                    theme.colors.texto
                                                })
                                                .child(tab.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .font(cap_font.clone())
                                                .text_size(px(10.5))
                                                .line_height(px(13.0))
                                                .text_color(theme.colors.apagado)
                                                .child(subline),
                                        ),
                                ),
                        );
                    }
                    let remaining = ws.tab_count.saturating_sub(ws.preview_tabs.len());
                    if remaining > 0 {
                        rows = rows.child(
                            div()
                                .px(px(8.0))
                                .pt(px(1.0))
                                .font(cap_font)
                                .text_size(px(10.5))
                                .line_height(px(13.0))
                                .text_color(theme.colors.apagado)
                                .child(SharedString::from(format!("+{remaining} more"))),
                        );
                    }
                    card = card.child(rows);
                }

                card
            }
            PreviewKind::Tab(tab) => match tab.surface {
                DragSurface::Sidebar => {
                    let card_colors = theme.workspace_card_colors(tab.card_color);
                    let surface_bg = card_colors.tab_active_bg;
                    let subline_el = if let Some(branch) = tab.subline_branch.as_ref() {
                        div()
                            .w_full()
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
                                    .text_color(theme.colors.asa)
                                    .child("\u{e725}"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .font(cap_font)
                                    .text_size(px(10.5))
                                    .line_height(px(13.0))
                                    .text_color(theme.colors.apagado)
                                    .child(branch.clone()),
                            )
                    } else {
                        div()
                            .w_full()
                            .truncate()
                            .font(cap_font)
                            .text_size(px(10.5))
                            .line_height(px(13.0))
                            .text_color(theme.colors.apagado)
                            .child(tab.subline_detail.clone())
                    };

                    let mut row = div()
                        .w(px(212.0))
                        .h(px(46.0))
                        .px(px(7.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(theme.geometry.radius_control)
                        .bg(surface_bg)
                        .border_1()
                        .border_color(theme.colors.luz)
                        .shadow(theme.overlay_shadows())
                        .opacity(0.94)
                        .child(session_badge_with_status(
                            &theme,
                            tab.badge,
                            tab.cursor_state,
                            surface_bg,
                            24.0,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .justify_center()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .font(label_font)
                                        .text_size(px(12.5))
                                        .line_height(px(16.0))
                                        .text_color(theme.colors.papel)
                                        .child(tab.title.clone()),
                                )
                                .child(subline_el),
                        );

                    if tab.pinned {
                        row = row.child(
                            div()
                                .flex_shrink_0()
                                .font(mono_font(FontWeight::MEDIUM))
                                .text_size(px(10.0))
                                .text_color(theme.colors.cursor)
                                .child("\u{f435}"),
                        );
                    }
                    row
                }
                DragSurface::Titlebar => {
                    let pill_width = if tab.pinned { px(108.0) } else { px(156.0) };
                    let mut pill = div()
                        .w(pill_width)
                        .h(px(28.0))
                        .pl(px(9.0))
                        .pr(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(theme.geometry.radius_control)
                        .bg(theme.colors.grafite)
                        .border_1()
                        .border_color(theme.colors.luz)
                        .shadow(theme.overlay_shadows())
                        .opacity(0.94)
                        .child(session_glyph_with_status(
                            &theme,
                            tab.badge,
                            tab.cursor_state,
                            15.0,
                            true,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .font(label_font)
                                .text_size(px(12.5))
                                .line_height(px(16.0))
                                .text_color(theme.colors.papel)
                                .child(tab.title.clone()),
                        );

                    if tab.pinned {
                        pill = pill.child(
                            div()
                                .w(px(18.0))
                                .h(px(18.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .font(mono_font(FontWeight::MEDIUM))
                                .text_size(px(10.0))
                                .text_color(theme.colors.cursor)
                                .child("\u{f435}"),
                        );
                    }
                    pill
                }
            },
            PreviewKind::Pane(pane) => div()
                .w(px(204.0))
                .h(px(26.0))
                .px(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .rounded(px(6.0))
                .bg(theme.colors.grafite)
                .border_1()
                .border_color(theme.colors.luz)
                .shadow(theme.overlay_shadows())
                .opacity(0.94)
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(10.0))
                        .line_height(px(12.0))
                        .text_color(theme.colors.apagado)
                        .child("⋮⋮"),
                )
                .child(session_glyph_with_status(
                    &theme,
                    pane.badge,
                    pane.cursor_state,
                    14.0,
                    true,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .font(label_font)
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.papel)
                        .child(pane.title.clone()),
                ),
        }
    }
}
