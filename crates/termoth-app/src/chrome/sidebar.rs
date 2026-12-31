use std::rc::Rc;

use gpui::{
    AnyElement, AppContext as _, BoxShadow, FontWeight, InteractiveElement, IntoElement, LineCap,
    LineJoin, MouseButton, ParentElement, PathBuilder, PathStyle, Pixels, Point, SharedString,
    StatefulInteractiveElement, StrokeOptions, Styled, canvas, div, point, px,
};
use termoth_protocol::PaneId;
use termoth_theme::{CursorState, WorkspaceColor};
use termoth_ui::layout::{ProjectId, TabId};
use termoth_ui::{SessionBadgeKind, TermothTheme, mono_font};

use crate::chrome::drag_preview::{
    DragPreviewView, DraggedTab, DraggedWorkspace, DraggedWorkspaceTabPreview,
    MAX_WORKSPACE_DRAG_PREVIEW_TABS, is_in_center_drop_band,
};
use crate::chrome::{
    InlineRenameState, RenameSurface, RenameTarget, SanitizedGitSummary, UiAction, UiCallback,
    UiCallback2, UiCallback3, blend_hsla, caption_font, chrome_hairline,
    default_workspace_card_surface, mono_metric_font, overlay_hairline, render_inline_rename_input,
    session_badge_with_status, session_glyph_with_status, ui_body_font, ui_label_font,
    ui_semibold_font,
};

/// Live vertical drag-move geometry when a dragged workspace card hovers over another card.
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

/// Tab entry displayed beneath a workspace card in the sidebar.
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
    pub panes: Vec<SidebarPaneItem>,
}

/// Tinted workspace card rendered inside the `244px` collapsible sidebar.
#[derive(Debug, Clone)]
pub struct SidebarProjectItem {
    pub id: ProjectId,
    pub name: SharedString,
    pub color: WorkspaceColor,
    pub collapsed: bool,
    pub active: bool,
    pub hovered: bool,
    pub git: Option<SanitizedGitSummary>,
    pub tabs: Vec<SidebarTabItem>,
}

/// Callbacks wired from the sidebar back into `WorkspaceView`.
pub struct SidebarActions {
    pub on_select_project: UiCallback<ProjectId>,
    pub on_toggle_collapse_project: UiCallback<ProjectId>,
    pub on_close_project: UiCallback<ProjectId>,
    pub on_start_drag_workspace: UiCallback<ProjectId>,
    pub on_drag_move_workspace: UiCallback<SidebarWorkspaceDragMove>,
    pub on_drag_workspace_to_end: UiCallback<ProjectId>,
    pub on_start_rename_workspace: UiCallback<ProjectId>,
    pub on_open_workspace_menu: UiCallback2<ProjectId, Point<Pixels>>,
    pub on_hover_project: UiCallback2<ProjectId, bool>,
    pub on_select_tab: UiCallback2<ProjectId, TabId>,
    pub on_close_tab: UiCallback<TabId>,
    pub on_toggle_pin_tab: UiCallback<TabId>,
    pub on_start_drag_tab: UiCallback<TabId>,
    pub on_drag_move_tab: UiCallback<SidebarTabDragMove>,
    pub on_drag_enter_card: UiCallback2<TabId, ProjectId>,
    pub on_finish_drag: UiAction,
    pub on_start_rename_tab: UiCallback<TabId>,
    pub on_open_tab_menu: UiCallback3<ProjectId, TabId, Point<Pixels>>,
    pub on_hover_tab: UiCallback2<TabId, bool>,
    pub on_select_pane: UiCallback<PaneId>,
    pub on_start_rename_pane: UiCallback<PaneId>,
    pub on_open_pane_menu: UiCallback3<TabId, PaneId, Point<Pixels>>,
    pub on_new_tab_in_project: UiCallback<ProjectId>,
    pub on_new_workspace: UiAction,
    pub on_quick_terminal: UiAction,
    pub on_dismiss_rename: UiAction,
}

impl std::fmt::Debug for SidebarActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidebarActions").finish_non_exhaustive()
    }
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
                builder.move_to(point(px(cx - 3.5), px(cy - 1.5)));
                builder.line_to(point(px(cx), px(cy + 2.0)));
                builder.line_to(point(px(cx + 3.5), px(cy - 1.5)));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, stroke_color);
            }
        },
    )
    .w(px(10.0))
    .h(px(10.0))
    .flex_shrink_0()
}

/// Renders the collapsible `244px` Workspaces sidebar with curated dark tinted cards (`12px`
/// outer / `6px` concentric inner radius), single-surface zero-CLS inline rename, circular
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
    actions: &SidebarActions,
) -> AnyElement {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (semibold_font, _, _) = ui_semibold_font(theme);
    let (label_font, _, _) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);

    let right_slot_width = if cfg!(target_os = "macos") {
        px(52.0)
    } else {
        px(64.0)
    };

    // Calm `WORKSPACES` header aligned strictly (`15px` inset) to the card inner content edges.
    let on_new_ws_header = Rc::clone(&actions.on_new_workspace);
    let on_dismiss_header_btn = Rc::clone(&actions.on_dismiss_rename);
    let header_btn_bg = theme.colors.papel.alpha(0.05);
    let header_hover_bg = theme.colors.papel.alpha(0.10);
    let header_hover_fg = theme.colors.papel;
    let header_btn_border = chrome_hairline(theme);
    let header = div()
        .w_full()
        .flex_shrink_0()
        .px(px(15.0))
        .pt(theme.geometry.spacing_sm)
        .pb(px(6.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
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
                .id("sidebar-header-new-ws")
                .h(px(22.0))
                .px(px(8.0))
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(3.0))
                .rounded(px(6.0))
                .bg(header_btn_bg)
                .border_1()
                .border_color(header_btn_border)
                .font(cap_font.clone())
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.texto)
                .cursor_pointer()
                .hover(move |s| s.bg(header_hover_bg).text_color(header_hover_fg))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_dismiss_header_btn(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_new_ws_header(window, cx);
                })
                .child("+ Workspace"),
        );

    let on_quick_term_bg = Rc::clone(&actions.on_quick_terminal);
    let on_dismiss_list_bg = Rc::clone(&actions.on_dismiss_rename);
    let mut project_list = div()
        .id("sidebar-project-list")
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .px(theme.geometry.spacing_sm)
        .py(theme.geometry.spacing_xs)
        .gap(theme.geometry.spacing_sm)
        .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            on_dismiss_list_bg(window, cx);
            if ev.click_count == 2 {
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
        let card_colors = theme.workspace_card_colors(project.color);
        let tab_count = project.tabs.len();
        let tab_count_label = if tab_count == 1 {
            SharedString::from("1 tab")
        } else {
            SharedString::from(format!("{tab_count} tabs"))
        };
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
        let on_finish_drag_tab_card = Rc::clone(&actions.on_finish_drag);
        let on_hover_project = Rc::clone(&actions.on_hover_project);
        let on_dismiss_card = Rc::clone(&actions.on_dismiss_rename);

        let is_default_color = project.color == WorkspaceColor::Default;
        let card_surface = if is_default_color {
            default_workspace_card_surface()
        } else {
            card_colors.card_bg
        };
        let active_tab_surface = if is_default_color {
            blend_hsla(card_surface, theme.colors.papel, 0.07)
        } else {
            card_colors.tab_active_bg
        };

        let border_color = if is_dragged_ws {
            theme.colors.luz.alpha(0.55)
        } else if is_default_color {
            if project.active {
                theme.colors.papel.alpha(0.11)
            } else {
                theme.colors.papel.alpha(0.07)
            }
        } else if project.active {
            card_colors.swatch.alpha(0.32)
        } else {
            card_colors.card_border.alpha(0.65)
        };

        let card_bg = if is_dragged_ws {
            theme.colors.noite.alpha(0.45)
        } else {
            card_surface
        };

        let mut card = div()
            .id(SharedString::from(format!(
                "sidebar-ws-card-{}",
                project_id.0
            )))
            .w_full()
            .flex_shrink_0()
            .p(px(6.0))
            .rounded(px(12.0))
            .bg(card_bg)
            .border_1()
            .border_color(border_color)
            .on_hover(move |&is_hovered, window, cx| {
                on_hover_project(project_id, is_hovered, window, cx);
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss_card(window, cx);
            })
            .on_drag(ws_drag, move |drag, _, window, cx| {
                on_start_drag_ws(project_id, window, cx);
                cx.new(|_| DragPreviewView::workspace(drag))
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
                on_finish_drag_tab_card(window, cx);
            });

        if project.active && !is_dragged_ws {
            card = card.shadow(vec![
                BoxShadow::new(px(0.0), px(1.0), theme.colors.papel.alpha(0.06)).inset(),
            ]);
        }

        let mut card_content = div().w_full().flex().flex_col().gap(px(5.0));
        if is_dragged_ws {
            card_content = card_content.opacity(0.22);
        }

        // Card header: collapse chevron (`24×20` aligned on `cx=35px` vertical spine), editable
        // workspace name + tab count (`x=55px`), and fixed-width `[× ⋮ +]` right action cluster.
        let on_toggle_collapse = Rc::clone(&actions.on_toggle_collapse_project);
        let on_select_project = Rc::clone(&actions.on_select_project);
        let on_start_rename_ws = Rc::clone(&actions.on_start_rename_workspace);
        let on_new_tab_ws = Rc::clone(&actions.on_new_tab_in_project);
        let on_open_ws_menu_btn = Rc::clone(&actions.on_open_workspace_menu);
        let on_open_ws_menu_ctx = Rc::clone(&actions.on_open_workspace_menu);
        let on_close_ws = Rc::clone(&actions.on_close_project);
        let on_dismiss_chevron = Rc::clone(&actions.on_dismiss_rename);
        let on_drag_enter_header = Rc::clone(&actions.on_drag_enter_card);
        let icon_hover_bg = theme.colors.papel.alpha(0.10);
        let icon_hover_fg = theme.colors.papel;
        let close_hover_bg = theme.colors.erro.alpha(0.22);
        let close_hover_fg = theme.colors.erro;

        let chevron_btn = div()
            .id(SharedString::from(format!(
                "sidebar-ws-collapse-{}",
                project_id.0
            )))
            .w(px(24.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.0))
            .text_color(theme.colors.apagado)
            .cursor_pointer()
            .hover(move |s| s.bg(icon_hover_bg).text_color(icon_hover_fg))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss_chevron(window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_toggle_collapse(project_id, window, cx);
            })
            .child(render_collapse_chevron(project.collapsed));

        // Single-surface zero-CLS workspace header: keeps exact 34px (20px name + 14px count) while editing.
        let is_renaming_ws = inline_rename.is_some_and(|r| {
            r.matches(RenameTarget::Workspace(project_id), RenameSurface::Sidebar)
        });

        let title_top_line = if is_renaming_ws && let Some(rename) = inline_rename {
            render_inline_rename_input(theme, rename, semibold_font.clone(), px(13.0), px(17.0))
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

        let title_block = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .child(title_top_line)
            .child(
                div()
                    .h(px(14.0))
                    .flex()
                    .items_center()
                    .font(cap_font.clone())
                    .text_size(px(11.0))
                    .line_height(px(14.0))
                    .text_color(theme.colors.apagado)
                    .child(tab_count_label),
            );

        // Fixed-width zero-CLS header action slot (`[× ⋮ +]`):
        // - `+` is ALWAYS anchored flush-right (optically aligned with `⌘1` in the tab row below),
        //   brightening from 58% -> 90% on card hover and 100% on direct hover.
        // - `×` (furthest left to avoid misclick next to `+`) and `⋮` (middle) appear on card hover
        //   inside reserved `20×20px` left slots so `+` never shifts 1px and title truncation has 0px CLS.
        let header_actions = if !is_dragged_ws {
            let on_dismiss_ws_new_tab = Rc::clone(&actions.on_dismiss_rename);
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
                .text_size(px(14.0))
                .line_height(px(14.0))
                .text_color(theme.colors.papel)
                .opacity(if project.hovered { 0.90 } else { 0.58 })
                .cursor_pointer()
                .hover(move |s| s.opacity(1.0).bg(icon_hover_bg).text_color(icon_hover_fg))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_dismiss_ws_new_tab(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_new_tab_ws(project_id, window, cx);
                })
                .child("+");

            let (close_slot, menu_slot) = if project.hovered {
                let on_dismiss_ws_close = Rc::clone(&actions.on_dismiss_rename);
                let on_dismiss_ws_menu = Rc::clone(&actions.on_dismiss_rename);
                (
                    div()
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
                        .text_size(px(12.5))
                        .text_color(theme.colors.apagado)
                        .cursor_pointer()
                        .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_ws_close(window, cx);
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_close_ws(project_id, window, cx);
                        })
                        .child("×")
                        .into_any_element(),
                    div()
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
                        .text_size(px(12.0))
                        .text_color(theme.colors.apagado)
                        .cursor_pointer()
                        .hover(move |s| s.bg(icon_hover_bg).text_color(icon_hover_fg))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_ws_menu(window, cx);
                        })
                        .on_click(move |ev, window, cx| {
                            cx.stop_propagation();
                            on_open_ws_menu_btn(project_id, ev.position(), window, cx);
                        })
                        .child("⋮")
                        .into_any_element(),
                )
            } else {
                (
                    div()
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex_shrink_0()
                        .into_any_element(),
                    div()
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex_shrink_0()
                        .into_any_element(),
                )
            };

            div()
                .w(px(64.0))
                .h(px(20.0))
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(2.0))
                .child(close_slot)
                .child(menu_slot)
                .child(add_btn)
        } else {
            div().w(px(64.0)).h(px(20.0)).flex_shrink_0()
        };

        let project_header = div()
            .id(SharedString::from(format!(
                "sidebar-project-{}",
                project_id.0
            )))
            .w_full()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(8.0))
            .pl(px(8.0))
            .pr(px(3.0))
            .py(px(1.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                cx.stop_propagation();
                on_open_ws_menu_ctx(project_id, ev.position, window, cx);
            })
            .on_click(move |ev, window, cx| {
                cx.stop_propagation();
                if ev.click_count() >= 2 {
                    on_start_rename_ws(project_id, window, cx);
                } else {
                    on_select_project(project_id, window, cx);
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
            .child(chevron_btn)
            .child(title_block)
            .child(header_actions);

        card_content = card_content.child(project_header);

        if project.collapsed {
            card = card.child(card_content);
            project_list = project_list.child(card);
            continue;
        }

        // Compact git status / broken-worktree alert row when present.
        if let Some(git) = project.git.as_ref() {
            let on_drag_enter_git = Rc::clone(&actions.on_drag_enter_card);
            let mut git_row = div()
                .w_full()
                .px(px(4.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .min_w(px(0.0))
                .overflow_hidden()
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

            let mut branch_pill = div()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(theme.geometry.radius_compact)
                .bg(theme.colors.noite.alpha(0.75))
                .border_1()
                .border_color(card_colors.card_border)
                .max_w(px(124.0))
                .truncate()
                .font(metric_font.clone())
                .text_size(px(11.0))
                .line_height(px(14.0))
                .text_color(theme.colors.texto)
                .child(SharedString::from(format!("\u{e725} {}", git.head_label)));

            if let Some(wt_tag) = git.worktree_tag.as_ref() {
                branch_pill = branch_pill.child(SharedString::from(format!(" ({wt_tag})")));
            }
            git_row = git_row.child(branch_pill);

            if git.is_dirty {
                let mut counts = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .font(metric_font.clone())
                    .text_size(px(11.0))
                    .line_height(px(14.0));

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
                    counts = counts.child(
                        div()
                            .text_color(theme.colors.apagado)
                            .child(SharedString::from(format!("?{}", git.untracked))),
                    );
                }
                git_row = git_row.child(counts);
            } else {
                git_row = git_row.child(
                    div()
                        .font(metric_font.clone())
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .text_color(theme.colors.apagado)
                        .child("clean"),
                );
            }

            card_content = card_content.child(git_row);

            if git.broken_worktree {
                card_content = card_content.child(
                    div()
                        .mx(px(4.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(theme.geometry.radius_compact)
                        .bg(theme.colors.erro.alpha(0.16))
                        .border_1()
                        .border_color(theme.colors.erro)
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.erro)
                        .child("Worktree volume unmounted"),
                );
            }
        }

        // Tabs list inside the workspace card.
        let mut tabs_col = div().w_full().flex().flex_col().gap(px(3.0));

        if project.tabs.is_empty() {
            let on_new_tab_empty = Rc::clone(&actions.on_new_tab_in_project);
            let on_dismiss_empty = Rc::clone(&actions.on_dismiss_rename);
            let on_drag_enter_empty = Rc::clone(&actions.on_drag_enter_card);
            let empty_hover_bg = card_colors.tab_active_bg.alpha(0.65);
            tabs_col = tabs_col.child(
                div()
                    .id(SharedString::from(format!(
                        "sidebar-empty-ws-add-{}",
                        project_id.0
                    )))
                    .w_full()
                    .h(px(36.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(card_colors.card_border)
                    .font(cap_font.clone())
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(theme.colors.apagado)
                    .cursor_pointer()
                    .hover(move |s| s.bg(empty_hover_bg))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_dismiss_empty(window, cx);
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_new_tab_empty(project_id, window, cx);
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
                        on_drag_enter_empty(drag.tab_id, project_id, window, cx);
                    })
                    .child("Drop tab here or click to open"),
            );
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
                if is_default_color {
                    blend_hsla(card_surface, theme.colors.papel, 0.045)
                } else {
                    blend_hsla(card_surface, card_colors.tab_active_bg, 0.65)
                }
            } else {
                card_surface
            };
            let hover_bg = if is_default_color {
                theme.colors.papel.alpha(0.045)
            } else {
                card_colors.tab_active_bg.alpha(0.65)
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
                card_color: project.color,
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
            let on_dismiss_tab = Rc::clone(&actions.on_dismiss_rename);

            let mut tab_row = div()
                .id(SharedString::from(format!("sidebar-tab-row-{}", tab_id.0)))
                .w_full()
                .h(px(46.0))
                .flex_shrink_0()
                .px(px(7.0))
                .flex()
                .flex_row()
                .items_center()
                .rounded(px(6.0))
                .border_1()
                .border_color(if is_dragged_ghost {
                    theme.colors.luz.alpha(0.55)
                } else if is_tab_active {
                    theme.colors.papel.alpha(0.09)
                } else {
                    gpui::transparent_black()
                })
                .cursor_pointer()
                .on_hover(move |&is_hovered, window, cx| {
                    on_hover_tab(tab_id, is_hovered, window, cx);
                })
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_dismiss_tab(window, cx);
                })
                .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                    cx.stop_propagation();
                    on_open_tab_menu_ctx(project_id, tab_id, ev.position, window, cx);
                })
                .on_click(move |ev, window, cx| {
                    cx.stop_propagation();
                    if ev.click_count() >= 2 {
                        on_start_rename_tab(tab_id, window, cx);
                    } else {
                        on_select_tab(project_id, tab_id, window, cx);
                    }
                })
                .on_drag(tab_drag, move |drag, _, window, cx| {
                    on_start_drag_tab(tab_id, window, cx);
                    cx.new(|_| DragPreviewView::tab(drag))
                });

            if is_dragged_ghost {
                tab_row = tab_row.bg(theme.colors.noite.alpha(0.45));
            } else if is_tab_active {
                tab_row = tab_row.bg(active_tab_surface).shadow(vec![
                    BoxShadow::new(px(0.0), px(1.0), theme.colors.papel.alpha(0.07)).inset(),
                ]);
            } else {
                tab_row = tab_row.hover(move |s| s.bg(hover_bg));
            }

            // Left: 24px circular tool/agent badge with crisp 2px cutout ring matching the row surface.
            let badge_el =
                session_badge_with_status(theme, tab.badge, tab.cursor_state, badge_ring_bg, 24.0);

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

            let subline_el = if let Some(branch) = tab.subline_branch.as_ref() {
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
                            .text_color(theme.colors.asa)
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
                            .text_color(theme.colors.apagado)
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
                            .text_color(theme.colors.apagado)
                            .child(tab.subline_detail.clone()),
                    )
            };

            let middle_col = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(1.0))
                .child(title_line)
                .child(subline_el);

            // Right: fixed-width zero-CLS slot toggling between `⌘1..9` + pin when unhovered
            // and opaque `⋮ ×` / `⋮ pin` action pill ONLY when hovered.
            let right_slot = if tab.hovered && !is_dragged_ghost && !is_dragged_ws {
                let action_hover_bg = theme.colors.papel.alpha(0.10);
                let action_hover_fg = theme.colors.papel;
                let tab_close_hover_bg = theme.colors.erro.alpha(0.22);
                let tab_close_hover_fg = theme.colors.erro;
                let on_dismiss_menu = Rc::clone(&actions.on_dismiss_rename);
                let on_dismiss_second = Rc::clone(&actions.on_dismiss_rename);
                let second_btn = if tab.pinned {
                    div()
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
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_second(window, cx);
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_toggle_pin(tab_id, window, cx);
                        })
                        .child("\u{f435}")
                } else {
                    div()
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
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_second(window, cx);
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_close_tab(tab_id, window, cx);
                        })
                        .child("×")
                };

                div()
                    .w(right_slot_width)
                    .h(px(24.0))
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
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "sidebar-tab-menu-{}",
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
                                    .hover(move |s| {
                                        s.bg(action_hover_bg).text_color(action_hover_fg)
                                    })
                                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                        cx.stop_propagation();
                                        on_dismiss_menu(window, cx);
                                    })
                                    .on_click(move |ev, window, cx| {
                                        cx.stop_propagation();
                                        on_open_tab_menu_btn(
                                            project_id,
                                            tab_id,
                                            ev.position(),
                                            window,
                                            cx,
                                        );
                                    })
                                    .child("⋮"),
                            )
                            .child(second_btn),
                    )
            } else {
                let mut default_meta = div()
                    .w(right_slot_width)
                    .h(px(24.0))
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
                            .text_color(theme.colors.apagado)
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
                            .text_color(theme.colors.apagado)
                            .child(hint.clone()),
                    );
                }
                default_meta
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
                .child(right_slot);

            if is_dragged_ghost {
                row_inner = row_inner.opacity(0.25);
            }

            tab_row = tab_row.child(row_inner);

            // Unified tab slot wrapping the tab row and any indented split sub-pane rows so
            // dragging across a split tab's children has zero dead zone and smooth hysteresis.
            let mut tab_group = div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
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
                    let on_dismiss_pane = Rc::clone(&actions.on_dismiss_rename);
                    let pane_hover_bg = card_colors.tab_active_bg.alpha(0.5);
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
                        .h(px(26.0))
                        .flex_shrink_0()
                        .pl(px(19.0))
                        .pr(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .font(metric_font.clone())
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .hover(move |s| s.bg(pane_hover_bg))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_pane(window, cx);
                        })
                        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                            cx.stop_propagation();
                            on_pane_menu(tab_id, pane_id, ev.position, window, cx);
                        })
                        .on_click(move |ev, window, cx| {
                            cx.stop_propagation();
                            if ev.click_count() >= 2 {
                                on_rename_pane(pane_id, window, cx);
                            } else {
                                on_select_pane(pane_id, window, cx);
                            }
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
                                    card_colors.card_border
                                }),
                        )
                        // Clean inline 14px glyph + 6px status dot (zero clipped circular dots).
                        .child(session_glyph_with_status(
                            theme,
                            pane.badge,
                            pane.cursor_state,
                            14.0,
                            pane.active,
                        ))
                        .child(pane_label_el);

                    pane_row = pane_row.text_color(if pane.active {
                        theme.colors.papel
                    } else {
                        theme.colors.apagado
                    });
                    if is_dragged_ghost {
                        pane_row = pane_row.opacity(0.25);
                    }

                    tab_group = tab_group.child(pane_row);
                }
            }

            tabs_col = tabs_col.child(tab_group);
        }

        card_content = card_content.child(tabs_col);
        card = card.child(card_content);
        project_list = project_list.child(card);
    }

    // Spacious empty-canvas zone below workspace cards:
    // - Double-click opens a Quick Terminal cleanly.
    // - Dragging a workspace card past the last card live-reorders it to the end.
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

    div()
        .id("termoth-sidebar")
        .w_full()
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .bg(theme.colors.carvao)
        .child(header)
        .child(project_list)
        .into_any_element()
}
