use std::rc::Rc;

use gpui::{
    AnyElement, AppContext as _, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Point, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use termoth_theme::CursorState;
use termoth_ui::layout::{ProjectId, TabId};
use termoth_ui::{SessionBadgeKind, TermothTheme, mono_font};

use crate::chrome::drag_preview::{DragPreviewView, DraggedTab};
use crate::chrome::{
    InlineRenameState, RenameTarget, UiAction, UiCallback, UiCallback2, UiCallback3,
    format_primary_shortcut, render_inline_rename_input, session_badge_with_status, ui_label_font,
};

/// Left inset reserved on macOS for native traffic light buttons (`14px` origin + 3 controls).
const MACOS_TRAFFIC_LIGHT_INSET_PX: f32 = 84.0;

/// Single tab summary rendered inside the integrated `42px` titlebar tab strip.
#[derive(Debug, Clone)]
pub struct TitlebarTabItem {
    pub id: TabId,
    pub project_id: ProjectId,
    pub title: SharedString,
    pub badge: SessionBadgeKind,
    pub pinned: bool,
    pub active: bool,
    pub hovered: bool,
    pub cursor_state: CursorState,
}

/// Callbacks wired from the integrated titlebar back into `WorkspaceView`.
pub struct TitlebarActions {
    pub on_select_tab: UiCallback<TabId>,
    pub on_close_tab: UiCallback<TabId>,
    pub on_toggle_pin_tab: UiCallback<TabId>,
    pub on_reorder_tab: UiCallback3<TabId, ProjectId, usize>,
    pub on_start_rename_tab: UiCallback<TabId>,
    pub on_open_tab_menu: UiCallback3<ProjectId, TabId, Point<Pixels>>,
    pub on_hover_tab: UiCallback2<TabId, bool>,
    pub on_dismiss_rename: UiAction,
    pub on_new_tab: UiAction,
    pub on_toggle_sidebar: UiAction,
    pub on_split_right: UiAction,
    pub on_split_down: UiAction,
    pub on_toggle_palette: UiAction,
}

impl std::fmt::Debug for TitlebarActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TitlebarActions").finish_non_exhaustive()
    }
}

/// Renders the single-row `42px` integrated titlebar combining platform window chrome,
/// draggable/pinnable zero-CLS tab strip with compact circular session badges, right-click
/// context menu, draggable empty bar, and the `32px` right action pill dock.
#[must_use]
pub fn render_titlebar(
    theme: &TermothTheme,
    tabs: &[TitlebarTabItem],
    sidebar_open: bool,
    inline_rename: Option<&InlineRenameState>,
    actions: &TitlebarActions,
) -> AnyElement {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let left_inset = if cfg!(target_os = "macos") {
        px(MACOS_TRAFFIC_LIGHT_INSET_PX)
    } else {
        theme.geometry.spacing_md
    };
    let drop_highlight = theme.colors.luz;

    let mut tab_strip = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .min_w(px(0.0))
        .overflow_hidden();

    for (tab_idx, tab) in tabs.iter().enumerate() {
        let tab_id = tab.id;
        let project_id = tab.project_id;
        let on_select = Rc::clone(&actions.on_select_tab);
        let on_close = Rc::clone(&actions.on_close_tab);
        let on_toggle_pin = Rc::clone(&actions.on_toggle_pin_tab);
        let on_reorder = Rc::clone(&actions.on_reorder_tab);
        let on_rename = Rc::clone(&actions.on_start_rename_tab);
        let on_menu = Rc::clone(&actions.on_open_tab_menu);
        let on_hover = Rc::clone(&actions.on_hover_tab);
        let on_dismiss_rename = Rc::clone(&actions.on_dismiss_rename);

        let pill_bg = if tab.active {
            theme.colors.grafite
        } else {
            theme.colors.carvao
        };

        let drag_payload = DraggedTab {
            tab_id,
            source_project_id: project_id,
            title: tab.title.clone(),
            badge: tab.badge,
            pinned: tab.pinned,
        };

        let mut pill = div()
            .id(SharedString::from(format!("tab-pill-{}", tab_id.0)))
            .flex()
            .flex_row()
            .items_center()
            .h(px(28.0))
            .max_w(px(210.0))
            .pl(px(7.0))
            .pr(px(5.0))
            .gap(px(6.0))
            .rounded(theme.geometry.radius_control)
            .border_1()
            .cursor_pointer()
            .font(label_font.clone())
            .text_size(label_size)
            .line_height(label_lh)
            .on_hover(move |&is_hovered, window, cx| {
                on_hover(tab_id, is_hovered, window, cx);
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss_rename(window, cx);
            })
            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                cx.stop_propagation();
                on_menu(project_id, tab_id, ev.position, window, cx);
            })
            .on_click(move |ev, window, cx| {
                cx.stop_propagation();
                if ev.click_count() >= 2 {
                    on_rename(tab_id, window, cx);
                } else {
                    on_select(tab_id, window, cx);
                }
            })
            .on_drag(drag_payload, |drag, _, _, cx| {
                cx.new(|_| DragPreviewView::tab(drag))
            })
            .drag_over::<DraggedTab>(move |s, _, _, _| s.border_l_2().border_color(drop_highlight))
            .on_drop::<DraggedTab>(move |drag, window, cx| {
                if drag.tab_id != tab_id {
                    on_reorder(drag.tab_id, project_id, tab_idx, window, cx);
                }
            });

        if tab.active {
            pill = pill
                .bg(theme.colors.grafite)
                .border_color(theme.colors.linha)
                .text_color(theme.colors.papel)
                .shadow(theme.chrome_shadows());
        } else {
            let hover_bg = theme.colors.grafite.alpha(0.6);
            let hover_text = theme.colors.texto;
            pill = pill
                .border_color(gpui::transparent_black())
                .text_color(theme.colors.apagado)
                .hover(move |s| s.bg(hover_bg).text_color(hover_text));
        }

        // Fixed-width zero-CLS trailing slot:
        // - Pinned tabs show a pin icon protecting them from accidental `×` close (clicking unpins).
        // - Unpinned tabs show `×` only when active or hovered.
        let trailing_slot = if tab.pinned {
            let pin_hover_bg = theme.colors.linha.alpha(0.55);
            let pin_hover_fg = theme.colors.papel;
            let on_dismiss_pin = Rc::clone(&actions.on_dismiss_rename);
            div()
                .id(SharedString::from(format!("tab-unpin-{}", tab_id.0)))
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
                .hover(move |s| s.bg(pin_hover_bg).text_color(pin_hover_fg))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_dismiss_pin(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_toggle_pin(tab_id, window, cx);
                })
                .child("\u{f435}")
                .into_any_element()
        } else if tab.active || tab.hovered {
            let close_hover_bg = theme.colors.linha.alpha(0.55);
            let close_hover_fg = theme.colors.papel;
            let on_dismiss_close = Rc::clone(&actions.on_dismiss_rename);
            div()
                .id(SharedString::from(format!("tab-close-{}", tab_id.0)))
                .w(px(18.0))
                .h(px(18.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme.geometry.radius_compact)
                .text_color(theme.colors.apagado)
                .text_size(px(12.0))
                .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_dismiss_close(window, cx);
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_close(tab_id, window, cx);
                })
                .child("×")
                .into_any_element()
        } else {
            div()
                .w(px(18.0))
                .h(px(18.0))
                .flex_shrink_0()
                .into_any_element()
        };

        let is_renaming = inline_rename.is_some_and(|r| r.target == RenameTarget::Tab(tab_id));
        let title_el = if is_renaming && let Some(rename) = inline_rename {
            render_inline_rename_input(
                theme,
                &rename.draft,
                label_font.clone(),
                label_size,
                label_lh,
            )
            .w(px(110.0))
            .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .child(tab.title.clone())
                .into_any_element()
        };

        pill = pill
            .child(session_badge_with_status(
                theme,
                tab.badge,
                tab.cursor_state,
                pill_bg,
                18.0,
            ))
            .child(title_el)
            .child(trailing_slot);

        tab_strip = tab_strip.child(pill);
    }

    let on_new_tab = Rc::clone(&actions.on_new_tab);
    let on_dismiss_new_tab = Rc::clone(&actions.on_dismiss_rename);
    let on_dismiss_bar = Rc::clone(&actions.on_dismiss_rename);
    let new_tab_hover_bg = theme.colors.grafite;
    let new_tab_hover_fg = theme.colors.papel;
    let new_tab_btn = div()
        .id("titlebar-new-tab")
        .w(px(26.0))
        .h(px(26.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.geometry.radius_control)
        .text_color(theme.colors.apagado)
        .text_size(px(15.0))
        .cursor_pointer()
        .hover(move |s| s.bg(new_tab_hover_bg).text_color(new_tab_hover_fg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_new_tab(window, cx);
        })
        .on_click(move |_, window, cx| {
            on_new_tab(window, cx);
        })
        .child("+");

    let right_dock = render_right_pill_dock(theme, sidebar_open, actions);

    let bar = div()
        .id("termoth-titlebar")
        .w_full()
        .h(theme.geometry.titlebar_height)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .bg(theme.colors.carvao)
        .border_b_1()
        .border_color(theme.colors.linha)
        .shadow(theme.chrome_shadows())
        .pr(theme.geometry.spacing_sm)
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            on_dismiss_bar(window, cx);
            if event.click_count >= 2 {
                window.zoom_window();
            } else {
                window.start_window_move();
            }
        })
        // Left traffic-light / drag inset.
        .child(div().w(left_inset).h_full().flex_shrink_0())
        // Tab strip + new-tab action.
        .child(tab_strip)
        .child(div().ml(px(4.0)).flex_shrink_0().child(new_tab_btn))
        // Flexible draggable empty bar.
        .child(div().flex_1().h_full().min_w(px(24.0)))
        // Right 32px pill dock.
        .child(right_dock);

    #[cfg(not(target_os = "macos"))]
    let bar = bar.child(render_csd_window_controls(theme));

    bar.into_any_element()
}

fn render_right_pill_dock(
    theme: &TermothTheme,
    sidebar_open: bool,
    actions: &TitlebarActions,
) -> AnyElement {
    let on_sidebar = Rc::clone(&actions.on_toggle_sidebar);
    let on_split_right = Rc::clone(&actions.on_split_right);
    let on_split_down = Rc::clone(&actions.on_split_down);
    let on_palette = Rc::clone(&actions.on_toggle_palette);
    let on_dismiss_dock = Rc::clone(&actions.on_dismiss_rename);

    let dock_btn = |id: &'static str, label: SharedString, active: bool, handler: UiAction| {
        let hover_bg = theme.colors.linha.alpha(0.45);
        let hover_fg = theme.colors.papel;
        let on_dismiss = Rc::clone(&actions.on_dismiss_rename);
        let mut btn = div()
            .id(id)
            .h(px(24.0))
            .px(px(8.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.geometry.radius_compact)
            .cursor_pointer()
            .text_size(px(11.0))
            .font(crate::chrome::mono_medium_font())
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss(window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                handler(window, cx);
            })
            .child(label);

        if active {
            btn = btn
                .bg(theme.colors.dobra.alpha(0.4))
                .text_color(theme.colors.papel);
        } else {
            btn = btn.text_color(theme.colors.apagado);
        }
        btn
    };

    let dock_sep = || {
        div()
            .w(px(1.0))
            .h(px(14.0))
            .mx(px(1.0))
            .flex_shrink_0()
            .bg(theme.colors.linha.alpha(0.6))
    };

    div()
        .id("titlebar-pill-dock")
        .h(theme.geometry.titlebar_pill_dock_height)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .px(px(4.0))
        .gap(px(2.0))
        .rounded(theme.geometry.radius_control)
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(theme.colors.linha)
        .shadow(theme.chrome_shadows())
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_dock(window, cx);
        })
        .child(dock_btn(
            "dock-toggle-sidebar",
            SharedString::from("Sidebar"),
            sidebar_open,
            on_sidebar,
        ))
        .child(dock_sep())
        .child(dock_btn(
            "dock-split-right",
            SharedString::from("Split ▸"),
            false,
            on_split_right,
        ))
        .child(dock_btn(
            "dock-split-down",
            SharedString::from("Split ▾"),
            false,
            on_split_down,
        ))
        .child(dock_sep())
        .child(dock_btn(
            "dock-command-palette",
            format_primary_shortcut("K"),
            false,
            on_palette,
        ))
        .into_any_element()
}

#[cfg(not(target_os = "macos"))]
fn render_csd_window_controls(theme: &TermothTheme) -> AnyElement {
    let hover_bg = theme.colors.grafite;
    let close_hover_bg = theme.colors.erro.alpha(0.35);
    let hover_fg = theme.colors.papel;

    let ctrl_btn = |id: &'static str, symbol: &'static str| {
        div()
            .id(id)
            .w(px(28.0))
            .h(px(26.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.geometry.radius_compact)
            .text_size(px(12.0))
            .text_color(theme.colors.apagado)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(symbol)
    };

    div()
        .ml(theme.geometry.spacing_sm)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .child(
            ctrl_btn("csd-minimize", "−")
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .on_click(|_, window, _| window.minimize_window()),
        )
        .child(
            ctrl_btn("csd-maximize", "□")
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .on_click(|_, window, _| window.zoom_window()),
        )
        .child(
            ctrl_btn("csd-close", "×")
                .hover(move |s| s.bg(close_hover_bg).text_color(hover_fg))
                .on_click(|_, window, _| window.remove_window()),
        )
        .into_any_element()
}
