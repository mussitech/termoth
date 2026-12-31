use std::sync::Arc;

use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use termoth_git::{RepoSnapshot, WorktreeKind};
use termoth_protocol::PaneId;
use termoth_theme::CursorState;
use termoth_ui::TermothTheme;
use termoth_ui::layout::{ProjectId, TabId};

use crate::chrome::{caption_font, mono_metric_font, status_dot, ui_body_font, ui_label_font};
use crate::git_bridge::{format_head_ref, is_broken_worktree};

/// Pane leaf summary displayed beneath a split tab in the sidebar tree.
#[derive(Debug, Clone)]
pub struct SidebarPaneItem {
    pub id: PaneId,
    pub label: SharedString,
    pub active: bool,
    pub cursor_state: CursorState,
}

/// Tab entry displayed beneath a project card in the sidebar.
#[derive(Debug, Clone)]
pub struct SidebarTabItem {
    pub id: TabId,
    pub title: SharedString,
    pub active: bool,
    pub cursor_state: CursorState,
    pub panes: Vec<SidebarPaneItem>,
}

/// Project workspace card rendered inside the `244px` collapsible sidebar.
#[derive(Debug, Clone)]
pub struct SidebarProjectItem {
    pub id: ProjectId,
    pub name: SharedString,
    pub active: bool,
    pub git: Option<RepoSnapshot>,
    pub tabs: Vec<SidebarTabItem>,
}

/// Callbacks wired from the sidebar back into `WorkspaceView`.
pub struct SidebarActions {
    pub on_select_project: Arc<dyn Fn(ProjectId, &mut Window, &mut App)>,
    pub on_select_tab: Arc<dyn Fn(ProjectId, TabId, &mut Window, &mut App)>,
    pub on_select_pane: Arc<dyn Fn(PaneId, &mut Window, &mut App)>,
    pub on_close_tab: Arc<dyn Fn(TabId, &mut Window, &mut App)>,
    pub on_new_tab_in_project: Arc<dyn Fn(ProjectId, &mut Window, &mut App)>,
    pub on_new_workspace: Arc<dyn Fn(&mut Window, &mut App)>,
}

impl std::fmt::Debug for SidebarActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidebarActions").finish_non_exhaustive()
    }
}

/// Renders the collapsible `244px` Projects & Workspaces sidebar (`#1c1d1f`, `1px` right border,
/// top-rim specular, live `termoth-git` branch/dirty pills, broken-worktree warning badges, and
/// zero-CLS opacity-revealed row actions).
#[must_use]
pub fn render_sidebar(
    theme: &TermothTheme,
    projects: &[SidebarProjectItem],
    actions: &SidebarActions,
) -> AnyElement {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let on_new_ws_header = Arc::clone(&actions.on_new_workspace);
    let header_hover_bg = theme.colors.grafite;
    let header_hover_fg = theme.colors.papel;
    let header = div()
        .w_full()
        .px(theme.geometry.spacing_md)
        .pt(theme.geometry.spacing_sm)
        .pb(theme.geometry.spacing_xs)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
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
                .w(px(22.0))
                .h(px(22.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme.geometry.radius_compact)
                .text_color(theme.colors.apagado)
                .text_size(px(14.0))
                .cursor_pointer()
                .hover(move |s| s.bg(header_hover_bg).text_color(header_hover_fg))
                .on_click(move |_, window, cx| {
                    on_new_ws_header(window, cx);
                })
                .child("+"),
        );

    let mut project_list = div()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .px(theme.geometry.spacing_sm)
        .py(theme.geometry.spacing_xs)
        .gap(theme.geometry.spacing_sm);

    if projects.is_empty() {
        project_list = project_list.child(
            div()
                .px(theme.geometry.spacing_sm)
                .py(theme.geometry.spacing_md)
                .font(body_font.clone())
                .text_size(body_size)
                .line_height(body_lh)
                .text_color(theme.colors.apagado)
                .child("No active workspaces"),
        );
    }

    for project in projects {
        let project_id = project.id;
        let on_select_project = Arc::clone(&actions.on_select_project);
        let on_new_tab = Arc::clone(&actions.on_new_tab_in_project);
        let project_group = SharedString::from(format!("sidebar-proj-{}", project_id.0));

        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(6.0))
            .rounded(theme.geometry.radius_control)
            .border_1();

        if project.active {
            card = card
                .bg(theme.colors.grafite)
                .border_color(theme.colors.linha)
                .shadow(theme.chrome_shadows());
        } else {
            card = card
                .bg(theme.colors.carvao)
                .border_color(theme.colors.linha.alpha(0.45));
        }

        // Project header row with zero-CLS hover-revealed "+" new tab action.
        let new_tab_hover_bg = theme.colors.linha.alpha(0.55);
        let new_tab_hover_fg = theme.colors.papel;
        let project_header = div()
            .id(SharedString::from(format!(
                "sidebar-project-{}",
                project_id.0
            )))
            .group(project_group.clone())
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .px(px(4.0))
            .py(px(2.0))
            .rounded(theme.geometry.radius_compact)
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                on_select_project(project_id, window, cx);
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .font(label_font.clone())
                    .text_size(label_size)
                    .line_height(label_lh)
                    .text_color(if project.active {
                        theme.colors.papel
                    } else {
                        theme.colors.texto
                    })
                    .child(project.name.clone()),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "sidebar-project-new-tab-{}",
                        project_id.0
                    )))
                    .w(px(18.0))
                    .h(px(18.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme.geometry.radius_compact)
                    .text_size(px(13.0))
                    .text_color(theme.colors.apagado)
                    .opacity(0.0)
                    .group_hover(project_group, |s| s.opacity(1.0))
                    .hover(move |s| s.bg(new_tab_hover_bg).text_color(new_tab_hover_fg))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_new_tab(project_id, window, cx);
                    })
                    .child("+"),
            );

        card = card.child(project_header);

        // Live `termoth-git` status row (branch pill + dirty tabular-nums counts + worktree alert).
        if let Some(snapshot) = project.git.as_ref() {
            let branch_text = format_head_ref(&snapshot.head_ref);
            let worktree_suffix = match &snapshot.worktree_kind {
                WorktreeKind::Main => None,
                WorktreeKind::Linked { name } => Some(format!("wt:{name}")),
            };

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
                .px(px(6.0))
                .py(px(1.0))
                .rounded(theme.geometry.radius_compact)
                .bg(theme.colors.noite)
                .border_1()
                .border_color(theme.colors.linha.alpha(0.75))
                .max_w(px(124.0))
                .truncate()
                .font(metric_font.clone())
                .text_size(metric_size)
                .line_height(metric_lh)
                .text_color(theme.colors.texto)
                .child(branch_text);

            if let Some(wt_tag) = worktree_suffix {
                branch_pill = branch_pill.child(SharedString::from(format!(" ({wt_tag})")));
            }
            git_row = git_row.child(branch_pill);

            if snapshot.is_dirty {
                let mut counts = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .font(metric_font.clone())
                    .text_size(metric_size)
                    .line_height(metric_lh);

                if snapshot.staged > 0 {
                    counts = counts.child(
                        div()
                            .text_color(theme.colors.luz)
                            .child(SharedString::from(format!("+{}", snapshot.staged))),
                    );
                }
                if snapshot.unstaged > 0 {
                    counts = counts.child(
                        div()
                            .text_color(theme.colors.cursor)
                            .child(SharedString::from(format!("~{}", snapshot.unstaged))),
                    );
                }
                if snapshot.untracked > 0 {
                    counts = counts.child(
                        div()
                            .text_color(theme.colors.apagado)
                            .child(SharedString::from(format!("?{}", snapshot.untracked))),
                    );
                }
                git_row = git_row.child(counts);
            } else {
                git_row = git_row.child(
                    div()
                        .font(metric_font.clone())
                        .text_size(metric_size)
                        .line_height(metric_lh)
                        .text_color(theme.colors.apagado)
                        .child("clean"),
                );
            }

            card = card.child(git_row);

            if is_broken_worktree(snapshot) {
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

        // Tab & pane tree rows beneath this project.
        let mut tabs_col = div().w_full().flex().flex_col().gap(px(2.0)).mt(px(2.0));
        for tab in &project.tabs {
            let tab_id = tab.id;
            let on_select_tab = Arc::clone(&actions.on_select_tab);
            let on_close_tab = Arc::clone(&actions.on_close_tab);
            let row_group = SharedString::from(format!("sidebar-tab-{}", tab_id.0));

            let hover_bg = theme.colors.noite.alpha(0.65);
            let close_hover_bg = theme.colors.linha.alpha(0.55);
            let close_hover_fg = theme.colors.papel;

            let mut tab_row = div()
                .id(SharedString::from(format!("sidebar-tab-row-{}", tab_id.0)))
                .group(row_group.clone())
                .w_full()
                .h(px(26.0))
                .px(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .rounded(theme.geometry.radius_compact)
                .cursor_pointer()
                .font(body_font.clone())
                .text_size(body_size)
                .line_height(body_lh)
                .on_click(move |_, window, cx| {
                    on_select_tab(project_id, tab_id, window, cx);
                });

            if tab.active && project.active {
                tab_row = tab_row
                    .bg(theme.colors.noite)
                    .text_color(theme.colors.papel);
            } else {
                tab_row = tab_row
                    .text_color(theme.colors.texto)
                    .hover(move |s| s.bg(hover_bg));
            }

            tab_row = tab_row.child(status_dot(theme, tab.cursor_state)).child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .child(tab.title.clone()),
            );

            if tab.panes.len() > 1 {
                tab_row = tab_row.child(
                    div()
                        .px(px(4.0))
                        .rounded(theme.geometry.radius_compact)
                        .bg(theme.colors.carvao)
                        .font(metric_font.clone())
                        .text_size(px(10.0))
                        .line_height(metric_lh)
                        .text_color(theme.colors.apagado)
                        .child(SharedString::from(format!("{}", tab.panes.len()))),
                );
            }

            // Fixed-width zero-CLS hover-revealed close button.
            tab_row = tab_row.child(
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
                    .opacity(0.0)
                    .group_hover(row_group, |s| s.opacity(1.0))
                    .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_close_tab(tab_id, window, cx);
                    })
                    .child("×"),
            );

            tabs_col = tabs_col.child(tab_row);

            // Show individual split panes underneath when the tab is split.
            if tab.panes.len() > 1 {
                for pane in &tab.panes {
                    let pane_id = pane.id;
                    let on_select_pane = Arc::clone(&actions.on_select_pane);
                    let pane_hover_bg = theme.colors.noite.alpha(0.5);
                    let mut pane_row = div()
                        .id(SharedString::from(format!(
                            "sidebar-pane-row-{}",
                            pane_id.0
                        )))
                        .w_full()
                        .h(px(22.0))
                        .pl(px(16.0))
                        .pr(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(theme.geometry.radius_compact)
                        .border_l_2()
                        .border_color(if pane.active {
                            theme.colors.asa
                        } else {
                            theme.colors.linha.alpha(0.45)
                        })
                        .cursor_pointer()
                        .font(metric_font.clone())
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .hover(move |s| s.bg(pane_hover_bg))
                        .on_click(move |_, window, cx| {
                            on_select_pane(pane_id, window, cx);
                        })
                        .child(status_dot(theme, pane.cursor_state))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .child(pane.label.clone()),
                        );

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

    let on_new_ws_footer = Arc::clone(&actions.on_new_workspace);
    let new_ws_hover_bg = theme.colors.linha.alpha(0.4);
    let footer_btn = div()
        .w_full()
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
                .on_click(move |_, window, cx| {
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
