use std::rc::Rc;

use gpui::{
    AnyElement, AppContext as _, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Point, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use termoth_protocol::PaneId;
use termoth_theme::{CursorState, WorkspaceColor};
use termoth_ui::layout::{ProjectId, TabId};
use termoth_ui::{SessionBadgeKind, TermothTheme, mono_font};

use crate::chrome::drag_preview::{DragPreviewView, DraggedTab, DraggedWorkspace};
use crate::chrome::{
    InlineRenameState, RenameTarget, SanitizedGitSummary, UiAction, UiCallback, UiCallback2,
    UiCallback3, caption_font, mono_metric_font, render_inline_rename_input,
    session_badge_with_status, ui_body_font, ui_label_font,
};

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
    pub subline_path: SharedString,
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
    pub on_reorder_project: UiCallback2<ProjectId, usize>,
    pub on_start_rename_workspace: UiCallback<ProjectId>,
    pub on_open_workspace_menu: UiCallback2<ProjectId, Point<Pixels>>,
    pub on_hover_project: UiCallback2<ProjectId, bool>,
    pub on_select_tab: UiCallback2<ProjectId, TabId>,
    pub on_close_tab: UiCallback<TabId>,
    pub on_toggle_pin_tab: UiCallback<TabId>,
    pub on_reorder_tab: UiCallback3<TabId, ProjectId, usize>,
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

/// Renders the collapsible `244px` Workspaces sidebar with curated dark tinted cards (`10px`
/// radius), inline rename, circular `SessionBadgeKind` tool/agent icons with live status overlays,
/// zero-CLS right shortcut/action slots, full vertical & cross-workspace drag-and-drop, and
/// empty-background double-click Quick Terminal trigger.
#[must_use]
pub fn render_sidebar(
    theme: &TermothTheme,
    projects: &[SidebarProjectItem],
    inline_rename: Option<&InlineRenameState>,
    actions: &SidebarActions,
) -> AnyElement {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);

    let drop_highlight = theme.colors.luz;
    let right_slot_width = if cfg!(target_os = "macos") {
        px(46.0)
    } else {
        px(54.0)
    };

    let on_new_ws_header = Rc::clone(&actions.on_new_workspace);
    let on_dismiss_header_btn = Rc::clone(&actions.on_dismiss_rename);
    let header_hover_bg = theme.colors.linha.alpha(0.45);
    let header_hover_fg = theme.colors.papel;
    let header = div()
        .w_full()
        .flex_shrink_0()
        .px(theme.geometry.spacing_md)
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
                .px(px(7.0))
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(3.0))
                .rounded(theme.geometry.radius_compact)
                .bg(theme.colors.grafite)
                .border_1()
                .border_color(theme.colors.linha.alpha(0.8))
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

        let ws_drag = DraggedWorkspace {
            project_id,
            name: project.name.clone(),
            color: project.color,
            tab_count,
        };
        let on_reorder_project = Rc::clone(&actions.on_reorder_project);
        let on_drop_tab_to_card = Rc::clone(&actions.on_reorder_tab);
        let on_hover_project = Rc::clone(&actions.on_hover_project);
        let on_dismiss_card = Rc::clone(&actions.on_dismiss_rename);

        let border_color = if project.active {
            card_colors.swatch.alpha(0.55)
        } else {
            card_colors.card_border
        };

        let mut card = div()
            .id(SharedString::from(format!(
                "sidebar-ws-card-{}",
                project_id.0
            )))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(7.0))
            .rounded(px(10.0))
            .bg(card_colors.card_bg)
            .border_1()
            .border_color(border_color)
            .on_hover(move |&is_hovered, window, cx| {
                on_hover_project(project_id, is_hovered, window, cx);
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss_card(window, cx);
            })
            .on_drag(ws_drag, |drag, _, _, cx| {
                cx.new(|_| DragPreviewView::workspace(drag))
            })
            .drag_over::<DraggedWorkspace>(move |s, _, _, _| {
                s.border_t_2().border_color(drop_highlight)
            })
            .on_drop::<DraggedWorkspace>(move |drag, window, cx| {
                if drag.project_id != project_id {
                    on_reorder_project(drag.project_id, project_idx, window, cx);
                }
            })
            .drag_over::<DraggedTab>(move |s, _, _, _| s.border_color(drop_highlight))
            .on_drop::<DraggedTab>(move |drag, window, cx| {
                on_drop_tab_to_card(drag.tab_id, project_id, tab_count, window, cx);
            });

        if project.active {
            card = card.shadow(theme.chrome_shadows());
        }

        // Card header: collapse chevron, editable workspace name + tab count, fixed-width hover ⋮ + ×.
        let on_toggle_collapse = Rc::clone(&actions.on_toggle_collapse_project);
        let on_select_project = Rc::clone(&actions.on_select_project);
        let on_start_rename_ws = Rc::clone(&actions.on_start_rename_workspace);
        let on_open_ws_menu_btn = Rc::clone(&actions.on_open_workspace_menu);
        let on_open_ws_menu_ctx = Rc::clone(&actions.on_open_workspace_menu);
        let on_close_ws = Rc::clone(&actions.on_close_project);
        let on_dismiss_chevron = Rc::clone(&actions.on_dismiss_rename);
        let icon_hover_bg = theme.colors.linha.alpha(0.5);
        let icon_hover_fg = theme.colors.papel;
        let close_hover_bg = theme.colors.erro.alpha(0.24);

        let chevron_btn = div()
            .id(SharedString::from(format!(
                "sidebar-ws-collapse-{}",
                project_id.0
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
            .hover(move |s| s.bg(icon_hover_bg).text_color(icon_hover_fg))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss_chevron(window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_toggle_collapse(project_id, window, cx);
            })
            .child(if project.collapsed { "›" } else { "⌄" });

        let is_renaming_ws =
            inline_rename.is_some_and(|r| r.target == RenameTarget::Workspace(project_id));

        let title_block = if is_renaming_ws && let Some(rename) = inline_rename {
            render_inline_rename_input(
                theme,
                &rename.draft,
                label_font.clone(),
                label_size,
                label_lh,
            )
            .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .font(label_font.clone())
                        .text_size(label_size)
                        .line_height(px(16.0))
                        .text_color(if project.active {
                            theme.colors.papel
                        } else {
                            theme.colors.texto
                        })
                        .child(project.name.clone()),
                )
                .child(
                    div()
                        .font(cap_font.clone())
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(theme.colors.apagado)
                        .child(tab_count_label),
                )
                .into_any_element()
        };

        // Fixed-width zero-CLS header action slot: interactive buttons mount only while hovered so
        // invisible controls can never intercept pointer clicks.
        let header_actions = if project.hovered {
            let on_dismiss_ws_menu = Rc::clone(&actions.on_dismiss_rename);
            let on_dismiss_ws_close = Rc::clone(&actions.on_dismiss_rename);
            div()
                .w(px(38.0))
                .h(px(18.0))
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(2.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "sidebar-ws-menu-{}",
                            project_id.0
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
                        .hover(move |s| s.bg(icon_hover_bg).text_color(icon_hover_fg))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_ws_menu(window, cx);
                        })
                        .on_click(move |ev, window, cx| {
                            cx.stop_propagation();
                            on_open_ws_menu_btn(project_id, ev.position(), window, cx);
                        })
                        .child("⋮"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "sidebar-ws-close-{}",
                            project_id.0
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
                        .hover(move |s| s.bg(close_hover_bg).text_color(icon_hover_fg))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_ws_close(window, cx);
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_close_ws(project_id, window, cx);
                        })
                        .child("×"),
                )
        } else {
            div().w(px(38.0)).h(px(18.0)).flex_shrink_0()
        };

        let project_header = div()
            .id(SharedString::from(format!(
                "sidebar-project-{}",
                project_id.0
            )))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(2.0))
            .py(px(1.0))
            .rounded(theme.geometry.radius_compact)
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
            .child(chevron_btn)
            .child(title_block)
            .child(header_actions);

        card = card.child(project_header);

        if project.collapsed {
            project_list = project_list.child(card);
            continue;
        }

        // Compact git status / broken-worktree alert row when present.
        if let Some(git) = project.git.as_ref() {
            let mut git_row = div()
                .w_full()
                .px(px(4.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .min_w(px(0.0))
                .overflow_hidden();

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

            card = card.child(git_row);

            if git.broken_worktree {
                card = card.child(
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
        let mut tabs_col = div().w_full().flex().flex_col().gap(px(3.0)).mt(px(2.0));

        if project.tabs.is_empty() {
            let on_new_tab_empty = Rc::clone(&actions.on_new_tab_in_project);
            let on_dismiss_empty = Rc::clone(&actions.on_dismiss_rename);
            let empty_hover_bg = card_colors.tab_active_bg.alpha(0.65);
            tabs_col = tabs_col.child(
                div()
                    .id(SharedString::from(format!(
                        "sidebar-empty-ws-add-{}",
                        project_id.0
                    )))
                    .w_full()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(theme.geometry.radius_control)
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
                    .child("Drop tab here or click to open"),
            );
        }

        for (tab_idx, tab) in project.tabs.iter().enumerate() {
            let tab_id = tab.id;
            let is_tab_active = tab.active && project.active;
            let row_bg = if is_tab_active {
                card_colors.tab_active_bg
            } else {
                card_colors.card_bg
            };
            let hover_bg = card_colors.tab_active_bg.alpha(0.65);

            let tab_drag = DraggedTab {
                tab_id,
                source_project_id: project_id,
                title: tab.title.clone(),
                badge: tab.badge,
                pinned: tab.pinned,
            };

            let on_select_tab = Rc::clone(&actions.on_select_tab);
            let on_start_rename_tab = Rc::clone(&actions.on_start_rename_tab);
            let on_reorder_tab = Rc::clone(&actions.on_reorder_tab);
            let on_open_tab_menu_ctx = Rc::clone(&actions.on_open_tab_menu);
            let on_open_tab_menu_btn = Rc::clone(&actions.on_open_tab_menu);
            let on_close_tab = Rc::clone(&actions.on_close_tab);
            let on_toggle_pin = Rc::clone(&actions.on_toggle_pin_tab);
            let on_hover_tab = Rc::clone(&actions.on_hover_tab);
            let on_dismiss_tab = Rc::clone(&actions.on_dismiss_rename);

            let mut tab_row = div()
                .id(SharedString::from(format!("sidebar-tab-row-{}", tab_id.0)))
                .w_full()
                .h(px(40.0))
                .px(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .rounded(theme.geometry.radius_control)
                .border_1()
                .border_color(if is_tab_active {
                    card_colors.card_border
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
                .on_drag(tab_drag, |drag, _, _, cx| {
                    cx.new(|_| DragPreviewView::tab(drag))
                })
                .drag_over::<DraggedTab>(move |s, _, _, _| {
                    s.border_t_2().border_color(drop_highlight)
                })
                .on_drop::<DraggedTab>(move |drag, window, cx| {
                    if drag.tab_id != tab_id {
                        on_reorder_tab(drag.tab_id, project_id, tab_idx, window, cx);
                    }
                });

            if is_tab_active {
                tab_row = tab_row.bg(card_colors.tab_active_bg);
            } else {
                tab_row = tab_row.hover(move |s| s.bg(hover_bg));
            }

            // Left: 24px circular tool/agent badge with bottom-right status dot overlay.
            let badge_el =
                session_badge_with_status(theme, tab.badge, tab.cursor_state, row_bg, 24.0);

            // Middle: smart title (or inline rename input) + muted branch / folded path sub-line.
            let is_renaming_tab =
                inline_rename.is_some_and(|r| r.target == RenameTarget::Tab(tab_id));

            let title_line = if is_renaming_tab && let Some(rename) = inline_rename {
                render_inline_rename_input(
                    theme,
                    &rename.draft,
                    body_font.clone(),
                    body_size,
                    body_lh,
                )
                .into_any_element()
            } else {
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
                    .child(tab.title.clone())
                    .into_any_element()
            };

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
                            .font(cap_font.clone())
                            .text_size(px(10.5))
                            .line_height(px(13.0))
                            .text_color(theme.colors.apagado)
                            .child(branch.clone()),
                    )
            } else {
                div()
                    .w_full()
                    .truncate()
                    .font(cap_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(13.0))
                    .text_color(theme.colors.apagado)
                    .child(tab.subline_path.clone())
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

            // Right: fixed-width zero-CLS slot toggling between `⌘1..9` + pin icon when unhovered
            // and opaque `⋮ ×` / `⋮ pin` action pill ONLY when hovered (never invisible buttons).
            let right_slot = if tab.hovered {
                let action_hover_bg = theme.colors.linha.alpha(0.55);
                let action_hover_fg = theme.colors.papel;
                let tab_close_hover_bg = theme.colors.erro.alpha(0.24);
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
                        .hover(move |s| s.bg(tab_close_hover_bg).text_color(action_hover_fg))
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
                            .rounded(theme.geometry.radius_compact)
                            .bg(theme.colors.grafite)
                            .border_1()
                            .border_color(theme.colors.linha)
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

            tab_row = tab_row.child(badge_el).child(middle_col).child(right_slot);
            tabs_col = tabs_col.child(tab_row);

            // Individual split panes underneath when the tab is split.
            if tab.panes.len() > 1 {
                for pane in &tab.panes {
                    let pane_id = pane.id;
                    let on_select_pane = Rc::clone(&actions.on_select_pane);
                    let on_rename_pane = Rc::clone(&actions.on_start_rename_pane);
                    let on_pane_menu = Rc::clone(&actions.on_open_pane_menu);
                    let on_dismiss_pane = Rc::clone(&actions.on_dismiss_rename);
                    let pane_hover_bg = card_colors.tab_active_bg.alpha(0.5);
                    let is_renaming_pane =
                        inline_rename.is_some_and(|r| r.target == RenameTarget::Pane(pane_id));

                    let pane_label_el = if is_renaming_pane && let Some(rename) = inline_rename {
                        render_inline_rename_input(
                            theme,
                            &rename.draft,
                            metric_font.clone(),
                            px(11.0),
                            px(15.0),
                        )
                        .into_any_element()
                    } else {
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .child(pane.label.clone())
                            .into_any_element()
                    };

                    let mut pane_row = div()
                        .id(SharedString::from(format!(
                            "sidebar-pane-row-{}",
                            pane_id.0
                        )))
                        .w_full()
                        .h(px(24.0))
                        .pl(px(14.0))
                        .pr(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(theme.geometry.radius_compact)
                        .border_l_2()
                        .border_color(if pane.active {
                            theme.colors.luz
                        } else {
                            card_colors.card_border
                        })
                        .cursor_pointer()
                        .font(metric_font.clone())
                        .text_size(px(11.0))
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
                        .child(session_badge_with_status(
                            theme,
                            pane.badge,
                            pane.cursor_state,
                            card_colors.card_bg,
                            16.0,
                        ))
                        .child(pane_label_el);

                    pane_row = pane_row.text_color(if pane.active {
                        theme.colors.papel
                    } else {
                        theme.colors.apagado
                    });

                    tabs_col = tabs_col.child(pane_row);
                }
            }
        }

        card = card.child(tabs_col);
        project_list = project_list.child(card);
    }

    // Flexible empty-space zone: double-click opens Quick Terminal; dropping a workspace card here
    // moves it to the end of the sidebar list.
    let project_count = projects.len();
    let on_reorder_project_end = Rc::clone(&actions.on_reorder_project);
    project_list = project_list.child(
        div()
            .id("sidebar-empty-drop-tail")
            .flex_1()
            .min_h(px(28.0))
            .w_full()
            .drag_over::<DraggedWorkspace>(move |s, _, _, _| {
                s.border_t_2().border_color(drop_highlight)
            })
            .on_drop::<DraggedWorkspace>(move |drag, window, cx| {
                on_reorder_project_end(drag.project_id, project_count, window, cx);
            }),
    );

    let on_new_ws_footer = Rc::clone(&actions.on_new_workspace);
    let on_dismiss_footer_btn = Rc::clone(&actions.on_dismiss_rename);
    let new_ws_hover_bg = theme.colors.linha.alpha(0.4);
    let footer_btn = div()
        .w_full()
        .flex_shrink_0()
        .p(theme.geometry.spacing_sm)
        .border_t_1()
        .border_color(theme.colors.linha)
        .child(
            div()
                .id("sidebar-new-workspace-btn")
                .w_full()
                .h(px(30.0))
                .px(theme.geometry.spacing_sm)
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .rounded(theme.geometry.radius_control)
                .bg(theme.colors.grafite)
                .border_1()
                .border_color(theme.colors.linha)
                .shadow(theme.chrome_shadows())
                .cursor_pointer()
                .font(label_font)
                .text_size(label_size)
                .line_height(label_lh)
                .text_color(theme.colors.papel)
                .hover(move |s| s.bg(new_ws_hover_bg))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_dismiss_footer_btn(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_new_ws_footer(window, cx);
                })
                .child("+ New Workspace"),
        );

    div()
        .id("termoth-sidebar")
        .w(theme.geometry.sidebar_width)
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .bg(theme.colors.carvao)
        .border_r_1()
        .border_color(theme.colors.linha)
        .shadow(theme.chrome_shadows())
        .child(header)
        .child(project_list)
        .child(footer_btn)
        .into_any_element()
}
