use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, SharedString, Styled, Window, div, px,
};
use termoth_protocol::PaneId;
use termoth_theme::{CursorState, WorkspaceColor};
use termoth_ui::layout::{ProjectId, TabId};
use termoth_ui::{SessionBadgeKind, TermothTheme, mono_font};

use crate::chrome::{session_badge_with_status, ui_label_font};

/// Drag payload for vertical workspace-card reordering inside the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedWorkspace {
    pub project_id: ProjectId,
    pub name: SharedString,
    pub color: WorkspaceColor,
    pub tab_count: usize,
}

/// Drag payload for intra-workspace and cross-workspace tab reordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedTab {
    pub tab_id: TabId,
    pub source_project_id: ProjectId,
    pub title: SharedString,
    pub badge: SessionBadgeKind,
    pub pinned: bool,
}

/// Drag payload for swapping tiled split panes inside the active tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedPane {
    pub tab_id: TabId,
    pub pane_id: PaneId,
    pub title: SharedString,
    pub badge: SessionBadgeKind,
}

#[derive(Debug, Clone)]
enum PreviewKind {
    Workspace {
        name: SharedString,
        color: WorkspaceColor,
        tab_count: usize,
    },
    Tab {
        title: SharedString,
        badge: SessionBadgeKind,
        pinned: bool,
    },
    Pane {
        title: SharedString,
        badge: SessionBadgeKind,
    },
}

/// Strictly 100% opaque floating ghost card rendered automatically by GPUI during drag-and-drop.
#[derive(Debug, Clone)]
pub struct DragPreviewView {
    kind: PreviewKind,
}

impl DragPreviewView {
    /// Builds a floating ghost preview for a dragged workspace card.
    #[must_use]
    pub fn workspace(drag: &DraggedWorkspace) -> Self {
        Self {
            kind: PreviewKind::Workspace {
                name: drag.name.clone(),
                color: drag.color,
                tab_count: drag.tab_count,
            },
        }
    }

    /// Builds a floating ghost preview for a dragged tab pill/row.
    #[must_use]
    pub fn tab(drag: &DraggedTab) -> Self {
        Self {
            kind: PreviewKind::Tab {
                title: drag.title.clone(),
                badge: drag.badge,
                pinned: drag.pinned,
            },
        }
    }

    /// Builds a floating ghost preview for a dragged split pane header.
    #[must_use]
    pub fn pane(drag: &DraggedPane) -> Self {
        Self {
            kind: PreviewKind::Pane {
                title: drag.title.clone(),
                badge: drag.badge,
            },
        }
    }
}

impl Render for DragPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<TermothTheme>().clone();
        let (label_font, label_size, label_lh) = ui_label_font(&theme);

        match &self.kind {
            PreviewKind::Workspace {
                name,
                color,
                tab_count,
            } => {
                let card_colors = theme.workspace_card_colors(*color);
                let count_label = if *tab_count == 1 {
                    SharedString::from("1 tab")
                } else {
                    SharedString::from(format!("{tab_count} tabs"))
                };
                div()
                    .w(px(210.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .rounded(px(10.0))
                    .bg(card_colors.card_bg)
                    .border_1()
                    .border_color(theme.colors.luz)
                    .shadow(theme.overlay_shadows())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .child(
                                div()
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .flex_shrink_0()
                                    .rounded(theme.geometry.radius_pill)
                                    .bg(card_colors.swatch),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .font(label_font)
                                    .text_size(label_size)
                                    .line_height(label_lh)
                                    .text_color(theme.colors.papel)
                                    .child(name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font(mono_font(FontWeight::MEDIUM))
                            .text_size(px(10.0))
                            .text_color(theme.colors.apagado)
                            .child(count_label),
                    )
            }
            PreviewKind::Tab {
                title,
                badge,
                pinned,
            } => {
                let mut pill = div()
                    .max_w(px(210.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .rounded(theme.geometry.radius_control)
                    .bg(theme.colors.grafite)
                    .border_1()
                    .border_color(theme.colors.luz)
                    .shadow(theme.overlay_shadows())
                    .child(session_badge_with_status(
                        &theme,
                        *badge,
                        CursorState::Idle,
                        theme.colors.grafite,
                        18.0,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .font(label_font)
                            .text_size(label_size)
                            .line_height(label_lh)
                            .text_color(theme.colors.papel)
                            .child(title.clone()),
                    );
                if *pinned {
                    pill = pill.child(
                        div()
                            .flex_shrink_0()
                            .font(mono_font(FontWeight::MEDIUM))
                            .text_size(px(10.0))
                            .text_color(theme.colors.cursor)
                            .child("\u{f435}"),
                    );
                }
                pill
            }
            PreviewKind::Pane { title, badge } => div()
                .max_w(px(210.0))
                .px(px(10.0))
                .py(px(5.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .rounded(theme.geometry.radius_control)
                .bg(theme.colors.grafite)
                .border_1()
                .border_color(theme.colors.luz)
                .shadow(theme.overlay_shadows())
                .child(session_badge_with_status(
                    &theme,
                    *badge,
                    CursorState::Idle,
                    theme.colors.grafite,
                    16.0,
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
                        .child(title.clone()),
                ),
        }
    }
}
