use std::sync::Arc;

use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use termoth_theme::CursorState;
use termoth_ui::TermothTheme;
use termoth_ui::layout::TabId;

use crate::chrome::{format_primary_shortcut, status_dot, ui_label_font};

/// Left inset reserved on macOS for native traffic light buttons (`14px` origin + 3 controls).
const MACOS_TRAFFIC_LIGHT_INSET_PX: f32 = 84.0;

/// Single tab summary rendered inside the integrated `42px` titlebar tab strip.
#[derive(Debug, Clone)]
pub struct TitlebarTabItem {
    pub id: TabId,
    pub title: SharedString,
    pub active: bool,
    pub cursor_state: CursorState,
}

/// Callbacks wired from the integrated titlebar back into `WorkspaceView`.
pub struct TitlebarActions {
    pub on_select_tab: Arc<dyn Fn(TabId, &mut Window, &mut App)>,
    pub on_close_tab: Arc<dyn Fn(TabId, &mut Window, &mut App)>,
    pub on_new_tab: Arc<dyn Fn(&mut Window, &mut App)>,
    pub on_toggle_sidebar: Arc<dyn Fn(&mut Window, &mut App)>,
    pub on_split_right: Arc<dyn Fn(&mut Window, &mut App)>,
    pub on_split_down: Arc<dyn Fn(&mut Window, &mut App)>,
    pub on_toggle_palette: Arc<dyn Fn(&mut Window, &mut App)>,
}

impl std::fmt::Debug for TitlebarActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TitlebarActions").finish_non_exhaustive()
    }
}

/// Renders the single-row `42px` integrated titlebar combining platform window chrome,
/// zero-CLS tab strip, draggable empty bar, and the `32px` right action pill dock.
#[must_use]
pub fn render_titlebar(
    theme: &TermothTheme,
    tabs: &[TitlebarTabItem],
    sidebar_open: bool,
    actions: &TitlebarActions,
) -> AnyElement {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let left_inset = if cfg!(target_os = "macos") {
        px(MACOS_TRAFFIC_LIGHT_INSET_PX)
    } else {
        theme.geometry.spacing_md
    };

    let mut tab_strip = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .min_w(px(0.0))
        .overflow_hidden();

    for tab in tabs {
        let tab_id = tab.id;
        let group_name = SharedString::from(format!("titlebar-tab-{}", tab_id.0));
        let on_select = Arc::clone(&actions.on_select_tab);
        let on_close = Arc::clone(&actions.on_close_tab);

        let mut pill = div()
            .id(SharedString::from(format!("tab-pill-{}", tab_id.0)))
            .group(group_name.clone())
            .flex()
            .flex_row()
            .items_center()
            .h(px(28.0))
            .max_w(px(196.0))
            .pl(px(10.0))
            .pr(px(5.0))
            .gap(px(7.0))
            .rounded(px(6.0))
            .border_1()
            .cursor_pointer()
            .font(label_font.clone())
            .text_size(label_size)
            .line_height(label_lh)
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                on_select(tab_id, window, cx);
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

        // Fixed-width zero-CLS close button: always reserves 18px x 18px and reveals strictly via
        // opacity transition on tab pill hover (design-spec §1 & §7).
        let close_hover_bg = theme.colors.linha.alpha(0.55);
        let close_hover_fg = theme.colors.papel;
        let close_btn = div()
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
            .opacity(0.0)
            .group_hover(group_name, |s| s.opacity(1.0))
            .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_close(tab_id, window, cx);
            })
            .child("×");

        pill = pill
            .child(status_dot(theme, tab.cursor_state))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .child(tab.title.clone()),
            )
            .child(close_btn);

        tab_strip = tab_strip.child(pill);
    }

    let on_new_tab = Arc::clone(&actions.on_new_tab);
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
        .rounded(px(6.0))
        .text_color(theme.colors.apagado)
        .text_size(px(15.0))
        .cursor_pointer()
        .hover(move |s| s.bg(new_tab_hover_bg).text_color(new_tab_hover_fg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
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
        .on_mouse_down(MouseButton::Left, |event, window, _| {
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
        .child(div().ml(px(4.0)).child(new_tab_btn))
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
    let on_sidebar = Arc::clone(&actions.on_toggle_sidebar);
    let on_split_right = Arc::clone(&actions.on_split_right);
    let on_split_down = Arc::clone(&actions.on_split_down);
    let on_palette = Arc::clone(&actions.on_toggle_palette);

    let dock_btn = |id: &'static str,
                    label: SharedString,
                    active: bool,
                    handler: Arc<dyn Fn(&mut Window, &mut App)>| {
        let hover_bg = theme.colors.linha.alpha(0.45);
        let hover_fg = theme.colors.papel;
        let mut btn = div()
            .id(id)
            .h(px(24.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.geometry.radius_compact)
            .cursor_pointer()
            .text_size(px(11.0))
            .font(crate::chrome::mono_medium_font())
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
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
        .rounded(px(6.0))
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(theme.colors.linha)
        .shadow(theme.chrome_shadows())
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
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
