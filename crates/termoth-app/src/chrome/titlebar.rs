use std::rc::Rc;

use gpui::{
    AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, WindowControlArea, div, px,
};
use termoth_ui::{TermothTheme, mono_font};

use crate::chrome::{
    UiAction, chrome_hairline, format_primary_shortcut, is_compact_chrome, srgb, ui_body_font,
};

/// Left inset reserved on macOS windowed mode for native traffic light buttons (`74px` span + `16px` gap).
pub const MACOS_TRAFFIC_LIGHT_INSET_PX: f32 = 90.0;

/// Standard horizontal left inset used on macOS fullscreen and non-macOS windows.
pub const TITLEBAR_STANDARD_LEFT_INSET_PX: f32 = 12.0;

/// Tighter horizontal left inset used on compact (`<= 760px`) non-macOS or fullscreen windows.
pub const TITLEBAR_COMPACT_LEFT_INSET_PX: f32 = 8.0;

/// Calm single-row Window Command Header height (`40px`).
pub const COMMAND_HEADER_HEIGHT_PX: f32 = 40.0;

/// Computes the exact horizontal left inset (in logical pixels) for the integrated header:
/// - macOS windowed: [`MACOS_TRAFFIC_LIGHT_INSET_PX`] (`90px`) to clear native traffic lights.
/// - macOS fullscreen (where traffic lights hide) or non-macOS:
///   [`TITLEBAR_COMPACT_LEFT_INSET_PX`] (`8px`) when compact (`<= 760px`), else
///   [`TITLEBAR_STANDARD_LEFT_INSET_PX`] (`12px`).
#[must_use]
pub fn resolve_titlebar_left_inset_px(
    is_macos: bool,
    is_fullscreen: bool,
    window_width: f32,
) -> f32 {
    if is_macos && !is_fullscreen {
        MACOS_TRAFFIC_LIGHT_INSET_PX
    } else if is_compact_chrome(window_width) {
        TITLEBAR_COMPACT_LEFT_INSET_PX
    } else {
        TITLEBAR_STANDARD_LEFT_INSET_PX
    }
}

/// Responsive viewport and active-session context passed into [`render_titlebar`].
#[derive(Debug, Clone, PartialEq)]
pub struct TitlebarState {
    pub sidebar_open: bool,
    pub is_fullscreen: bool,
    pub window_width: f32,
    pub active_workspace: Option<SharedString>,
    pub active_tab: Option<SharedString>,
}

/// Callbacks wired from the `40px` Window Command Header back into `WorkspaceView`.
pub struct TitlebarActions {
    pub on_dismiss_rename: UiAction,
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

/// Crisp pure-GPUI `14×11px` geometric sidebar toggle glyph (zero font fallback drift).
fn render_sidebar_icon(stroke: Hsla, active_fill: Option<Hsla>) -> Div {
    let mut left_panel = div().w(px(4.0)).h_full().border_r_1().border_color(stroke);
    if let Some(fill) = active_fill {
        left_panel = left_panel.bg(fill);
    }

    div()
        .w(px(14.0))
        .h(px(11.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .overflow_hidden()
        .rounded(px(2.5))
        .border_1()
        .border_color(stroke)
        .child(left_panel)
}

/// Renders the calm, minimalist `40px` Window Command Header (sidebar toggle + discreet hidden-
/// sidebar breadcrumb, centered recessed Command/Search trigger pill, minimalist right tool dock,
/// full empty-surface window drag, and native macOS fullscreen gutter collapse).
///
/// Session tabs live exclusively in the collapsible Sidebar so the top header stays uncluttered
/// and reserved for navigation, commands, settings, and tools.
#[must_use]
pub fn render_titlebar(
    theme: &TermothTheme,
    state: &TitlebarState,
    actions: &TitlebarActions,
) -> AnyElement {
    let (body_font, _, _) = ui_body_font(theme);
    let compact_chrome = is_compact_chrome(state.window_width);
    let left_inset_px = resolve_titlebar_left_inset_px(
        cfg!(target_os = "macos"),
        state.is_fullscreen,
        state.window_width,
    );
    let right_pad_px = if compact_chrome { 8.0 } else { 12.0 };

    // Left zone: Ghost sidebar toggle icon button (+ discreet session breadcrumb when sidebar is closed).
    let on_toggle_sidebar = Rc::clone(&actions.on_toggle_sidebar);
    let on_dismiss_sidebar = Rc::clone(&actions.on_dismiss_rename);
    let sidebar_hover_bg = theme.colors.papel.alpha(0.08);
    let sidebar_stroke = if state.sidebar_open {
        theme.colors.papel.alpha(0.88)
    } else {
        theme.colors.papel.alpha(0.56)
    };
    let sidebar_fill = if state.sidebar_open {
        Some(theme.colors.papel.alpha(0.24))
    } else {
        None
    };

    let sidebar_btn = div()
        .id("titlebar-toggle-sidebar")
        .w(px(26.0))
        .h(px(26.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .cursor_pointer()
        .occlude()
        .hover(move |s| s.bg(sidebar_hover_bg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_sidebar(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_toggle_sidebar(window, cx);
        })
        .child(render_sidebar_icon(sidebar_stroke, sidebar_fill));

    let mut left_zone = div()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .overflow_hidden()
        .child(sidebar_btn);

    if !compact_chrome {
        let left_zone_max_w = if state.window_width.is_finite() {
            (state.window_width * 0.5 - 150.0 - left_inset_px - 12.0).max(26.0)
        } else {
            240.0
        };
        left_zone = left_zone.flex_shrink_1().max_w(px(left_zone_max_w));
    } else if !state.sidebar_open {
        left_zone = left_zone.flex_shrink_1();
    } else {
        left_zone = left_zone.flex_shrink_0();
    }

    if !state.sidebar_open && (state.active_workspace.is_some() || state.active_tab.is_some()) {
        let mut crumb = div()
            .flex_shrink_1()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .overflow_hidden()
            .font(body_font.clone())
            .text_size(px(12.0))
            .line_height(px(16.0));

        if let Some(ws) = state.active_workspace.as_ref() {
            crumb = crumb.child(
                div()
                    .flex_shrink_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(theme.colors.apagado)
                    .child(ws.clone()),
            );
        }
        if state.active_workspace.is_some() && state.active_tab.is_some() {
            crumb = crumb.child(
                div()
                    .flex_shrink_0()
                    .text_color(theme.colors.papel.alpha(0.24))
                    .child("·"),
            );
        }
        if let Some(tab) = state.active_tab.as_ref() {
            crumb = crumb.child(
                div()
                    .flex_shrink_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(theme.colors.texto.alpha(0.85))
                    .child(tab.clone()),
            );
        }

        left_zone = left_zone.child(crumb);
    }

    // Center zone: Quiet recessed Command / Search trigger pill opening Command Palette.
    let on_palette = Rc::clone(&actions.on_toggle_palette);
    let on_dismiss_palette = Rc::clone(&actions.on_dismiss_rename);
    let search_well_bg = srgb(0x14, 0x15, 0x17);
    let search_well_hover_bg = srgb(0x18, 0x1a, 0x1d);
    let search_well_hover_border = theme.colors.papel.alpha(0.14);
    let shortcut_hint = if !cfg!(target_os = "macos") && compact_chrome {
        SharedString::from("^⇧K")
    } else {
        format_primary_shortcut("K")
    };

    let mut command_pill = div()
        .id("titlebar-command-trigger")
        .h(px(28.0))
        .px(px(9.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .rounded(px(8.0))
        .bg(search_well_bg)
        .border_1()
        .border_color(chrome_hairline(theme))
        .cursor_pointer()
        .occlude()
        .hover(move |s| {
            s.bg(search_well_hover_bg)
                .border_color(search_well_hover_border)
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_palette(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_palette(window, cx);
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .font(mono_font(FontWeight::NORMAL))
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .text_color(theme.colors.papel.alpha(0.42))
                        .child("\u{f002}"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .font(body_font)
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.apagado)
                        .child("Search or run command…"),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .font(mono_font(FontWeight::MEDIUM))
                .text_size(px(10.5))
                .line_height(px(14.0))
                .text_color(theme.colors.papel.alpha(0.40))
                .child(shortcut_hint),
        );

    if compact_chrome {
        command_pill = command_pill.flex_1().min_w(px(120.0)).max_w(px(240.0));
    } else {
        command_pill = command_pill.w(px(300.0)).flex_shrink_0();
    }

    // Right zone: Minimalist borderless tool dock (reserved cleanly for split & future tools).
    let on_split_right = Rc::clone(&actions.on_split_right);
    let on_split_down = Rc::clone(&actions.on_split_down);
    let tool_hover_bg = theme.colors.papel.alpha(0.08);
    let tool_hover_fg = theme.colors.papel;
    let tool_fg = theme.colors.papel.alpha(0.62);

    let tool_btn = |id: &'static str, glyph: &'static str, handler: UiAction| {
        let on_dismiss = Rc::clone(&actions.on_dismiss_rename);
        div()
            .id(id)
            .w(px(26.0))
            .h(px(26.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .font(mono_font(FontWeight::MEDIUM))
            .text_size(px(13.5))
            .line_height(px(14.0))
            .text_color(tool_fg)
            .cursor_pointer()
            .occlude()
            .hover(move |s| s.bg(tool_hover_bg).text_color(tool_hover_fg))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss(window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                handler(window, cx);
            })
            .child(glyph)
    };

    let right_zone = div()
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(4.0))
        .child(tool_btn("titlebar-split-right", "\u{eb56}", on_split_right))
        .child(tool_btn("titlebar-split-down", "\u{eb57}", on_split_down));

    #[cfg(not(target_os = "macos"))]
    let right_zone = right_zone.child(render_csd_window_controls(theme));

    let on_dismiss_bar = Rc::clone(&actions.on_dismiss_rename);
    let mut bar = div()
        .id("termoth-titlebar")
        .relative()
        .w_full()
        .h(px(COMMAND_HEADER_HEIGHT_PX))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .pl(px(left_inset_px))
        .pr(px(right_pad_px))
        .bg(theme.colors.carvao)
        .border_b_1()
        .border_color(chrome_hairline(theme))
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            on_dismiss_bar(window, cx);
            if event.click_count >= 2 {
                window.zoom_window();
            } else {
                window.start_window_move();
            }
        });

    if compact_chrome {
        bar = bar.child(left_zone).child(command_pill).child(right_zone);
    } else {
        // True horizontal window centering (`cx == window_width / 2`) independent of asymmetric
        // left traffic-light inset vs right dock padding. The overlay wrapper remains non-occluding
        // so empty titlebar area continues to drag the window while the pill itself occludes.
        let centered_pill_layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .flex()
            .items_center()
            .justify_center()
            .child(command_pill);

        bar = bar
            .child(centered_pill_layer)
            .child(left_zone)
            .child(right_zone);
    }

    bar.into_any_element()
}

#[cfg(not(target_os = "macos"))]
fn render_csd_window_controls(theme: &TermothTheme) -> AnyElement {
    let hover_bg = theme.colors.papel.alpha(0.08);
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
            .rounded(px(6.0))
            .text_size(px(12.0))
            .text_color(theme.colors.apagado)
            .cursor_pointer()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(symbol)
    };

    div()
        .ml(px(6.0))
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
