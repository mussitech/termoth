use std::rc::Rc;

use gpui::{
    AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, WindowControlArea, div,
    prelude::FluentBuilder as _, px,
};
use termoth_protocol::PendingAskPriority;
use termoth_ui::{TermothTheme, icon, icon_svg, mono_font, ui_font};

use crate::chrome::update_pill::render_update_pill;
use crate::chrome::{
    UiAction, UiCallback, chrome_hairline, format_palette_shortcut, is_compact_chrome,
    mono_metric_font, overlay_hairline, srgb, ui_body_font, window_drag,
};
use crate::control_plane_state::SurfaceMode;
use crate::updates::Notice;

/// Left inset reserved on macOS windowed mode for native traffic light buttons (`74px` span + `16px` gap).
pub const MACOS_TRAFFIC_LIGHT_INSET_PX: f32 = 90.0;

/// Standard horizontal left inset used on macOS fullscreen and non-macOS windows.
pub const TITLEBAR_STANDARD_LEFT_INSET_PX: f32 = 12.0;

/// Tighter horizontal left inset used on compact (`<= 760px`) non-macOS or fullscreen windows.
pub const TITLEBAR_COMPACT_LEFT_INSET_PX: f32 = 8.0;

/// Calm single-row Window Command Header height (`40px`).
pub const COMMAND_HEADER_HEIGHT_PX: f32 = 40.0;

/// Minimum window width at which the Surface Mode Switcher displays labels alongside icons
/// (when the sidebar is open so no hidden-sidebar breadcrumb competes for left-zone space).
pub const MODE_SWITCHER_LABELED_MIN_WIDTH_PX: f32 = 940.0;

/// Fixed width of the true window-centered `⌘⇧P` pill on non-compact (`> 760px`) viewports.
pub const CENTERED_COMMAND_PILL_WIDTH_PX: f32 = 300.0;

/// Minimum non-macOS window width at which Split Down stays visible alongside CSD window controls
/// without encroaching on the centered `300px` `⌘⇧P` pill.
pub const NON_MACOS_SPLIT_DOWN_MIN_WIDTH_PX: f32 = 860.0;

/// Responsive presentation density for the left-zone Surface Mode Switcher (`Terminal` | `Agents`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeSwitcherDensity {
    /// Compact glyph + label (`Terminal` | `Agents`, `~136px` total width).
    Labeled,
    /// Crisp icon-only `24×20px` segments (`56px` total width).
    IconOnly,
}

/// Pure geometric budget computed for the `40px` Window Command Header to guarantee zero overlap
/// between left controls, the centered `300px` `⌘⇧P` pill, and the right tool dock across widths.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitlebarLayoutBudget {
    pub compact: bool,
    pub left_inset_px: f32,
    pub right_pad_px: f32,
    pub mode_switcher: ModeSwitcherDensity,
    pub show_split_down: bool,
    pub left_controls_min_w: f32,
    pub right_controls_max_w: f32,
    pub centered_pill_available_left: Option<f32>,
    pub centered_pill_available_right: Option<f32>,
    pub compact_command_pill_available: Option<f32>,
}

/// Room a compact header keeps for the update pill, which is the arrow alone there.
const UPDATE_SLOT_PX: f32 = 26.0;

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

/// Resolves whether the Surface Mode Switcher renders glyph+label segments or compact icon-only
/// segments so it never collides with the centered `300px` `⌘⇧P` pill or hidden-sidebar breadcrumb.
#[must_use]
pub fn resolve_mode_switcher_density(window_width: f32, sidebar_open: bool) -> ModeSwitcherDensity {
    if window_width.is_finite()
        && window_width >= MODE_SWITCHER_LABELED_MIN_WIDTH_PX
        && sidebar_open
    {
        ModeSwitcherDensity::Labeled
    } else {
        ModeSwitcherDensity::IconOnly
    }
}

/// Returns `true` when the Split Down button fits cleanly in the right tool dock without crowding
/// the `⌘⇧P` pill on compact (`<= 760px`) or narrow non-macOS CSD windows.
#[must_use]
pub fn should_show_split_down(is_macos: bool, window_width: f32) -> bool {
    if is_compact_chrome(window_width) {
        return false;
    }
    if is_macos || !window_width.is_finite() {
        true
    } else {
        window_width >= NON_MACOS_SPLIT_DOWN_MIN_WIDTH_PX
    }
}

/// Computes the exact horizontal collision budget for the `40px` header across platforms and widths.
#[must_use]
pub fn compute_titlebar_layout(
    is_macos: bool,
    is_fullscreen: bool,
    window_width: f32,
    sidebar_open: bool,
    pending_asks_count: usize,
) -> TitlebarLayoutBudget {
    let compact = is_compact_chrome(window_width);
    let left_inset_px = resolve_titlebar_left_inset_px(is_macos, is_fullscreen, window_width);
    let right_pad_px = if compact { 8.0 } else { 12.0 };
    let mode_switcher = resolve_mode_switcher_density(window_width, sidebar_open);
    let show_split_down = should_show_split_down(is_macos, window_width);

    // Sidebar toggle (`26px`) + `8px` gap + mode switcher (`<= 152px` labeled | `56px` icon-only).
    let switcher_w = match mode_switcher {
        ModeSwitcherDensity::Labeled => 152.0,
        ModeSwitcherDensity::IconOnly => 56.0,
    };
    let left_controls_min_w = 26.0 + 8.0 + switcher_w;

    // Right dock (`gap = 4px`): Asks (`26px` empty or up to `48px` for 3-digit pill) +
    // Split Right (`26px`) + optional Split Down (`26px`) + Settings (`26px`) + non-macOS CSD (`98px`).
    let asks_w = if pending_asks_count == 0 {
        26.0
    } else if pending_asks_count < 10 {
        36.0
    } else if pending_asks_count < 100 {
        42.0
    } else {
        48.0
    };
    let split_down_w = if show_split_down { 4.0 + 26.0 } else { 0.0 };
    let csd_w = if is_macos { 0.0 } else { 4.0 + 94.0 };
    let right_controls_max_w = asks_w + 4.0 + 26.0 + split_down_w + 4.0 + 26.0 + csd_w;

    if compact {
        let remaining = if window_width.is_finite() {
            (window_width
                - left_inset_px
                - left_controls_min_w
                - 16.0
                - right_controls_max_w
                - (UPDATE_SLOT_PX + 4.0)
                - right_pad_px)
                .max(0.0)
        } else {
            120.0
        };
        TitlebarLayoutBudget {
            compact,
            left_inset_px,
            right_pad_px,
            mode_switcher,
            show_split_down,
            left_controls_min_w,
            right_controls_max_w,
            centered_pill_available_left: None,
            centered_pill_available_right: None,
            compact_command_pill_available: Some(remaining),
        }
    } else {
        let half_pill = CENTERED_COMMAND_PILL_WIDTH_PX * 0.5;
        let (avail_left, avail_right) = if window_width.is_finite() {
            let half_w = window_width * 0.5;
            (
                (half_w - half_pill - left_inset_px - 12.0).max(0.0),
                (half_w - half_pill - right_pad_px - 12.0).max(0.0),
            )
        } else {
            (240.0, 240.0)
        };
        TitlebarLayoutBudget {
            compact,
            left_inset_px,
            right_pad_px,
            mode_switcher,
            show_split_down,
            left_controls_min_w,
            right_controls_max_w,
            centered_pill_available_left: Some(avail_left),
            centered_pill_available_right: Some(avail_right),
            compact_command_pill_available: None,
        }
    }
}

/// Responsive viewport, surface mode, and control-plane context passed into [`render_titlebar`].
///
/// Workspace and tab title strings are omitted from [`std::fmt::Debug`] (printing presence flags
/// only) so structured logs never leak user paths or session titles.
#[derive(Clone, PartialEq)]
pub struct TitlebarState {
    pub sidebar_open: bool,
    /// Some pane waits for the person; marked on the toggle while the sidebar is hidden.
    pub waiting: bool,
    pub is_fullscreen: bool,
    pub window_width: f32,
    pub active_workspace: Option<SharedString>,
    pub active_tab: Option<SharedString>,
    pub surface_mode: SurfaceMode,
    pub pending_asks_count: usize,
    pub highest_ask_priority: Option<PendingAskPriority>,
    pub asks_hub_open: bool,
    pub settings_shown: bool,
    /// A newer Termoth to tell about.
    pub update: Option<Notice>,
}

impl std::fmt::Debug for TitlebarState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TitlebarState")
            .field("sidebar_open", &self.sidebar_open)
            .field("waiting", &self.waiting)
            .field("is_fullscreen", &self.is_fullscreen)
            .field("window_width", &self.window_width)
            .field("has_active_workspace", &self.active_workspace.is_some())
            .field("has_active_tab", &self.active_tab.is_some())
            .field("surface_mode", &self.surface_mode)
            .field("pending_asks_count", &self.pending_asks_count)
            .field("highest_ask_priority", &self.highest_ask_priority)
            .field("asks_hub_open", &self.asks_hub_open)
            .field("settings_shown", &self.settings_shown)
            .field("update", &self.update)
            .finish()
    }
}

/// Callbacks wired from the `40px` Window Command Header back into `WorkspaceView`.
pub struct TitlebarActions {
    pub on_dismiss_rename: UiAction,
    pub on_toggle_sidebar: UiAction,
    pub on_set_surface_mode: UiCallback<SurfaceMode>,
    pub on_toggle_asks_hub: UiAction,
    pub on_split_right: UiAction,
    pub on_split_down: UiAction,
    pub on_toggle_settings: UiAction,
    pub on_toggle_palette: UiAction,
    pub on_update: UiAction,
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

/// Renders the calm, minimalist `40px` Window Command Header (sidebar toggle + Surface Mode
/// Switcher + discreet hidden-sidebar breadcrumb, centered recessed Command/Search trigger pill,
/// minimalist right tool dock with Pending Asks pill, split controls, and Settings,
/// full empty-surface window drag, and native macOS fullscreen gutter collapse).
///
/// Session tabs live exclusively in the collapsible Sidebar so the top header stays uncluttered
/// and reserved for navigation, commands, control-plane attention, settings, and tools.
#[must_use]
pub fn render_titlebar(
    theme: &TermothTheme,
    state: &TitlebarState,
    actions: &TitlebarActions,
) -> AnyElement {
    let (body_font, _, _) = ui_body_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let switcher_label_font = ui_font(FontWeight::MEDIUM, false);

    let layout = compute_titlebar_layout(
        cfg!(target_os = "macos"),
        state.is_fullscreen,
        state.window_width,
        state.sidebar_open,
        state.pending_asks_count,
    );
    let compact_chrome = layout.compact;
    let left_inset_px = layout.left_inset_px;
    let right_pad_px = layout.right_pad_px;

    // Left zone: Ghost sidebar toggle + recessed Surface Mode Switcher (+ hidden-sidebar breadcrumb).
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
        .relative()
        .child(render_sidebar_icon(sidebar_stroke, sidebar_fill))
        .when(state.waiting && !state.sidebar_open, |btn| {
            btn.child(
                div()
                    .absolute()
                    .top(px(3.0))
                    .right(px(3.0))
                    .size(px(6.0))
                    .rounded(theme.geometry.radius_pill)
                    .bg(theme.colors.cursor),
            )
        });

    // Recessed Surface Mode Switcher (`Terminal` | `Agents`).
    let well_bg = srgb(0x14, 0x15, 0x17);
    let seg_hover_bg = theme.colors.papel.alpha(0.06);
    let seg_hover_fg = theme.colors.texto;
    let density = layout.mode_switcher;

    let mode_segment = |id: &'static str,
                        target: SurfaceMode,
                        glyph: &'static str,
                        glyph_size: f32,
                        label: &'static str| {
        // Settings covers the surface, so neither is the one on screen.
        let active = state.surface_mode == target && !state.settings_shown;
        let on_dismiss = Rc::clone(&actions.on_dismiss_rename);
        let on_set_mode = Rc::clone(&actions.on_set_surface_mode);

        let mut seg = div()
            .id(id)
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss(window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_set_mode(target, window, cx);
            });

        seg = match density {
            ModeSwitcherDensity::Labeled => seg
                .px(px(6.0))
                .gap(px(4.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .font(mono_font(FontWeight::SEMIBOLD))
                        .text_size(px(glyph_size))
                        .line_height(px(12.0))
                        .child(glyph),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font(switcher_label_font.clone())
                        .text_size(px(11.5))
                        .line_height(px(14.0))
                        .child(label),
                ),
            ModeSwitcherDensity::IconOnly => seg.w(px(24.0)).child(
                div()
                    .flex_shrink_0()
                    .font(mono_font(FontWeight::SEMIBOLD))
                    .text_size(px(glyph_size))
                    .line_height(px(12.0))
                    .child(glyph),
            ),
        };

        if active {
            let (bg, fg) = (theme.colors.grafite, theme.colors.papel);
            // GPUI lays text out with the hover flag last heard, and hears it only while there
            // is a hover style: without one a segment comes back lit.
            seg.bg(bg)
                .text_color(fg)
                .hover(move |s| s.bg(bg).text_color(fg))
        } else {
            seg.text_color(theme.colors.apagado)
                .hover(move |s| s.bg(seg_hover_bg).text_color(seg_hover_fg))
        }
    };

    let mode_switcher = div()
        .id("titlebar-surface-switcher")
        .h(px(26.0))
        .p(px(2.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .rounded(px(6.0))
        .bg(well_bg)
        .border_1()
        .border_color(chrome_hairline(theme))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(mode_segment(
            "titlebar-mode-terminal",
            SurfaceMode::Terminal,
            ">_",
            9.5,
            "Terminal",
        ))
        .child(mode_segment(
            "titlebar-mode-agents",
            SurfaceMode::AgentView,
            "\u{eb99}",
            12.0,
            "Agents",
        ));

    let mut left_zone = div()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .overflow_hidden()
        .child(sidebar_btn)
        .child(mode_switcher);

    if let Some(left_zone_max_w) = layout.centered_pill_available_left {
        left_zone = left_zone
            .flex_shrink_1()
            .max_w(px(left_zone_max_w.max(layout.left_controls_min_w)));
    } else if !state.sidebar_open {
        // Past the pill's `240px` maximum the room is free, so the breadcrumb takes it.
        let breadcrumb_budget = layout.compact_command_pill_available.map_or(0.0, |avail| {
            (avail - 180.0).clamp(0.0, 140.0).max(avail - 240.0)
        });
        left_zone = left_zone
            .flex_shrink_1()
            .max_w(px(layout.left_controls_min_w + breadcrumb_budget));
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
                // Never flex-shrunk, so a long title cannot cut a short name: the name is
                // truncated only when it alone is wider than the breadcrumb.
                div()
                    .flex_shrink_0()
                    .max_w_full()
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
    let search_well_bg = well_bg;
    let search_well_hover_bg = srgb(0x18, 0x1a, 0x1d);
    let search_well_hover_border = theme.colors.papel.alpha(0.14);
    let shortcut_hint = if !cfg!(target_os = "macos") && compact_chrome {
        SharedString::from("^⇧P")
    } else {
        format_palette_shortcut()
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
            window_drag::press_control(window, cx);
        })
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            if !window_drag::took_click(event, cx) {
                on_palette(window, cx);
            }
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
        command_pill = command_pill
            .w(px(CENTERED_COMMAND_PILL_WIDTH_PX))
            .flex_shrink_0();
    }

    // Right zone: Pending Asks trigger (`⌘J`) + Split Right/Down + Settings (`⌘,`).
    let on_toggle_asks = Rc::clone(&actions.on_toggle_asks_hub);
    let on_dismiss_asks = Rc::clone(&actions.on_dismiss_rename);
    let on_split_right = Rc::clone(&actions.on_split_right);
    let on_split_down = Rc::clone(&actions.on_split_down);
    let on_toggle_settings = Rc::clone(&actions.on_toggle_settings);

    let tool_hover_bg = theme.colors.papel.alpha(0.08);
    let tool_hover_fg = theme.colors.papel;
    let tool_fg = theme.colors.papel.alpha(0.62);

    // `None` is a dimmed button that does nothing.
    let papel = theme.colors.papel;
    let tool_btn =
        |id: &'static str, glyph: &'static str, active: bool, handler: Option<UiAction>| {
            let on_dismiss = Rc::clone(&actions.on_dismiss_rename);
            let mut btn = div()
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
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    on_dismiss(window, cx);
                })
                .group(id);
            // An svg takes no colour from its parent: it is told its own.
            btn = if glyph == icon::GENERAL {
                let glyph = icon_svg(
                    glyph,
                    15.0,
                    if active { theme.colors.papel } else { tool_fg },
                );
                btn.child(glyph.group_hover(id, move |s| {
                    s.text_color(if active { papel } else { tool_hover_fg })
                }))
            } else {
                btn.child(glyph)
            };
            let Some(handler) = handler else {
                return btn.text_color(theme.colors.papel.alpha(0.24));
            };
            btn = btn.cursor_pointer().on_click(move |_, window, cx| {
                cx.stop_propagation();
                handler(window, cx);
            });

            if active {
                // A hover style that changes nothing, as on the surface switcher.
                let (bg, fg) = (theme.colors.grafite, theme.colors.papel);
                btn = btn
                    .bg(bg)
                    .border_1()
                    .border_color(overlay_hairline(theme))
                    .text_color(fg)
                    .hover(move |s| s.bg(bg).text_color(fg));
            } else {
                btn = btn
                    .text_color(tool_fg)
                    .hover(move |s| s.bg(tool_hover_bg).text_color(tool_hover_fg));
            }
            btn
        };

    let asks_trigger = if state.pending_asks_count == 0 {
        tool_btn(
            "titlebar-pending-asks",
            "\u{f0f3}",
            state.asks_hub_open,
            Some(on_toggle_asks),
        )
    } else {
        let (pill_bg, pill_hover_bg, pill_border, dot_color, count_color) =
            match state.highest_ask_priority {
                Some(PendingAskPriority::P0Critical) => (
                    theme
                        .colors
                        .erro
                        .alpha(if state.asks_hub_open { 0.24 } else { 0.14 }),
                    theme.colors.erro.alpha(0.22),
                    theme
                        .colors
                        .erro
                        .alpha(if state.asks_hub_open { 0.65 } else { 0.40 }),
                    theme.colors.erro,
                    theme.colors.papel,
                ),
                Some(PendingAskPriority::P1Approval | PendingAskPriority::P2Reply) => (
                    theme
                        .colors
                        .cursor
                        .alpha(if state.asks_hub_open { 0.24 } else { 0.14 }),
                    theme.colors.cursor.alpha(0.22),
                    theme
                        .colors
                        .cursor
                        .alpha(if state.asks_hub_open { 0.62 } else { 0.38 }),
                    theme.colors.cursor,
                    theme.colors.papel,
                ),
                Some(PendingAskPriority::P3Decision) | None => (
                    theme.colors.grafite,
                    srgb(0x2f, 0x32, 0x35),
                    if state.asks_hub_open {
                        theme.colors.papel.alpha(0.24)
                    } else {
                        overlay_hairline(theme)
                    },
                    theme.colors.apagado,
                    if state.asks_hub_open {
                        theme.colors.papel
                    } else {
                        theme.colors.texto
                    },
                ),
            };

        div()
            .id("titlebar-pending-asks")
            .h(px(26.0))
            .px(px(7.0))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(5.0))
            .rounded(px(6.0))
            .bg(pill_bg)
            .border_1()
            .border_color(pill_border)
            .cursor_pointer()
            .occlude()
            .hover(move |s| s.bg(pill_hover_bg))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                on_dismiss_asks(window, cx);
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_toggle_asks(window, cx);
            })
            .child(
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .flex_shrink_0()
                    .rounded(theme.geometry.radius_pill)
                    .bg(dot_color),
            )
            .child(
                div()
                    .font(metric_font)
                    .text_size(px(11.5))
                    .line_height(px(14.0))
                    .text_color(count_color)
                    .child(SharedString::from(state.pending_asks_count.to_string())),
            )
    };

    let update_pill = state.update.and_then(|notice| {
        // What is free between the centred search pill and the dock; a compact header has its
        // slot, which holds the arrow alone.
        let room = layout
            .centered_pill_available_right
            .map_or(UPDATE_SLOT_PX, |available| {
                available - layout.right_controls_max_w - 4.0
            });
        render_update_pill(
            theme,
            notice,
            room,
            &actions.on_dismiss_rename,
            &actions.on_update,
        )
    });
    // A compact header has a flexible search pill that would give way, so the slot is always
    // there. Elsewhere the dock is anchored at the right and the pill grows into free room.
    let update_slot = if compact_chrome {
        Some(
            div()
                .w(px(UPDATE_SLOT_PX))
                .flex_shrink_0()
                .children(update_pill)
                .into_any_element(),
        )
    } else {
        update_pill
    };

    let mut right_zone = div()
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(4.0))
        // Left of the bell, so that nothing there moves when it comes.
        .children(update_slot)
        .child(asks_trigger)
        .child(tool_btn(
            "titlebar-split-right",
            "\u{eb56}",
            false,
            (!state.settings_shown).then_some(on_split_right),
        ));

    if layout.show_split_down {
        right_zone = right_zone.child(tool_btn(
            "titlebar-split-down",
            "\u{eb57}",
            false,
            (!state.settings_shown).then_some(on_split_down),
        ));
    }

    right_zone = right_zone.child(tool_btn(
        "titlebar-settings",
        icon::GENERAL,
        state.settings_shown,
        Some(on_toggle_settings),
    ));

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
                window_drag::double_click(window);
            } else {
                window_drag::press_bar(window, cx);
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
                .on_click(|_, _, cx| crate::workspace_view::request_quit(cx)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titlebar_state_debug_redacts_workspace_and_tab_labels() {
        let ws_canary = "canary-workspace-secret-7a1f";
        let tab_canary = "canary-tab-title-9b3e";
        let state = TitlebarState {
            sidebar_open: false,
            waiting: false,
            is_fullscreen: false,
            window_width: 1280.0,
            active_workspace: Some(SharedString::from(ws_canary)),
            active_tab: Some(SharedString::from(tab_canary)),
            surface_mode: SurfaceMode::Terminal,
            pending_asks_count: 2,
            highest_ask_priority: Some(PendingAskPriority::P1Approval),
            asks_hub_open: false,
            settings_shown: false,
            update: None,
        };

        let dbg = format!("{state:?}");
        assert!(
            !dbg.contains(ws_canary),
            "TitlebarState Debug leaked workspace: {dbg}"
        );
        assert!(
            !dbg.contains(tab_canary),
            "TitlebarState Debug leaked tab: {dbg}"
        );
        assert!(dbg.contains("has_active_workspace: true"));
        assert!(dbg.contains("has_active_tab: true"));
    }
}
