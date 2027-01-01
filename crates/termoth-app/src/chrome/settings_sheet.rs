use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Pixels, SharedString, Size, StatefulInteractiveElement, Styled,
    div, ease_out_quint, px,
};
use termoth_ui::{TermothTheme, mono_font, ui_font};

use crate::chrome::footer::DaemonConnectionState;
use crate::chrome::hook_inspector::HOOK_INSPECTOR_KEY;
use crate::chrome::{
    UiAction, UiCallback, caption_font, chrome_hairline, format_primary_alt_shortcut,
    format_primary_shortcut, format_secondary_shift_shortcut, format_split_down_shortcut,
    keycap_badge, mono_metric_font, overlay_hairline, srgb, ui_body_font, ui_label_font,
};
use crate::control_plane_state::{SettingsSection, SurfaceMode};

/// Canonical OSS command snippet displayed and copied inside `Settings -> Hooks`.
pub const TERMOTH_HOOK_SETUP_COMMAND: &str =
    "termoth-hook --agent claude --event PermissionRequest";

/// Pre-sanitized persisted hook event row displayed inside `Settings -> Hooks`.
///
/// Free-text fields are omitted from [`fmt::Debug`] (printing byte lengths only) so structured
/// logs never leak hook payloads or agent tags.
#[derive(Clone, PartialEq, Eq)]
pub struct SettingsHookEventItem {
    pub hook_event_id: u64,
    pub agent_kind: SharedString,
    pub hook_name: SharedString,
    pub detail: SharedString,
    pub outcome: Option<SharedString>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub created_at_ms: u64,
}

impl fmt::Debug for SettingsHookEventItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsHookEventItem")
            .field("hook_event_id", &self.hook_event_id)
            .field("agent_kind_len", &self.agent_kind.len())
            .field("hook_name_len", &self.hook_name.len())
            .field("detail_len", &self.detail.len())
            .field("outcome_len", &self.outcome.as_deref().map(str::len))
            .field("exit_code", &self.exit_code)
            .field("duration_ms", &self.duration_ms)
            .field("created_at_ms", &self.created_at_ms)
            .finish()
    }
}

/// Snapshot model passed into [`render_settings_sheet`].
#[derive(Debug, Clone)]
pub struct SettingsSheetModel {
    pub open_generation: u64,
    pub animate_enter: bool,
    pub active_section: SettingsSection,
    pub daemon_state: DaemonConnectionState,
    pub daemon_embedded: bool,
    pub font_size: f32,
    pub reduced_motion: bool,
    pub surface_mode: SurfaceMode,
    pub pending_asks_count: usize,
    pub hook_cmd_copied: bool,
    pub hook_events: Vec<SettingsHookEventItem>,
}

/// Interactive callbacks wired from the Settings & Tools sheet back into `WorkspaceView`.
pub struct SettingsSheetActions {
    pub on_dismiss: UiAction,
    pub on_select_section: UiCallback<SettingsSection>,
    pub on_toggle_reduced_motion: UiAction,
    pub on_open_asks_hub: UiAction,
    pub on_toggle_surface_mode: UiAction,
    pub on_open_monitor: UiAction,
    pub on_copy_hook_command: UiAction,
    pub on_refresh_hooks: UiAction,
    pub on_open_inspector: UiAction,
}

impl fmt::Debug for SettingsSheetActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsSheetActions")
            .finish_non_exhaustive()
    }
}

/// Formats a Unix millisecond timestamp as `HH:MM:SS UTC` paired with an optional compact duration
/// readout (`tabular-nums`) without panicking on any `u64` value.
#[must_use]
pub fn format_hook_timing(created_at_ms: u64, duration_ms: Option<u64>) -> SharedString {
    let total_secs = created_at_ms / 1_000;
    let secs_in_day = total_secs % 86_400;
    let hours = secs_in_day / 3_600;
    let mins = (secs_in_day % 3_600) / 60;
    let secs = secs_in_day % 60;
    let clock = format!("{hours:02}:{mins:02}:{secs:02} UTC");
    match duration_ms {
        Some(ms) if ms >= 1_000 => {
            let whole = ms / 1_000;
            let tenths = (ms % 1_000) / 100;
            SharedString::from(format!("{clock} · {whole}.{tenths}s"))
        }
        Some(ms) => SharedString::from(format!("{clock} · {ms}ms")),
        None => SharedString::from(clock),
    }
}

fn daemon_status_display(
    theme: &TermothTheme,
    state: &DaemonConnectionState,
    embedded: bool,
) -> (Hsla, &'static str) {
    match state {
        DaemonConnectionState::Connected if embedded => (theme.colors.luz, "Embedded"),
        DaemonConnectionState::Connected => (theme.colors.luz, "Connected"),
        DaemonConnectionState::Connecting => (theme.colors.cursor, "Connecting"),
        DaemonConnectionState::Reconnecting => (theme.colors.cursor, "Reconnecting"),
        DaemonConnectionState::Disconnected => (theme.colors.erro, "Disconnected"),
    }
}

fn hook_outcome_chip(
    theme: &TermothTheme,
    outcome: Option<&SharedString>,
    exit_code: Option<i32>,
) -> Option<(SharedString, Hsla, Hsla)> {
    if let Some(out) = outcome.filter(|s| !s.trim().is_empty()) {
        let lower = out.to_ascii_lowercase();
        let accent = if lower.contains("approv") || lower.contains("allow") || lower == "ok" {
            theme.colors.luz
        } else if lower.contains("den") || lower.contains("err") || lower.contains("fail") {
            theme.colors.erro
        } else if lower.contains("timed_out") || lower.contains("supersed") {
            theme.colors.cursor
        } else {
            theme.colors.apagado
        };
        return Some((out.clone(), accent.alpha(0.14), accent));
    }
    if let Some(code) = exit_code {
        let accent = if code == 0 {
            theme.colors.luz
        } else {
            theme.colors.erro
        };
        return Some((
            SharedString::from(format!("exit {code}")),
            accent.alpha(0.14),
            accent,
        ));
    }
    None
}

/// Renders the strictly **100% opaque** (`grafite` `#26282a` + `1px` `overlay_hairline` +
/// top-rim specular + ambient `overlay_shadows()`, ZERO backdrop blur) **Settings & Tools** sheet.
#[must_use]
pub fn render_settings_sheet(
    theme: &TermothTheme,
    model: &SettingsSheetModel,
    viewport_size: Size<Pixels>,
    actions: &SettingsSheetActions,
) -> AnyElement {
    let (label_font, _, _) = ui_label_font(theme);
    let (cap_font, _, _) = caption_font(theme);

    let on_dismiss_btn = Rc::clone(&actions.on_dismiss);
    let ghost_hover_bg = theme.colors.papel.alpha(0.10);
    let ghost_hover_fg = theme.colors.papel;
    let tab_hover_bg = theme.colors.papel.alpha(0.06);
    let tab_hover_fg = theme.colors.texto;

    let tab_btn = |section: SettingsSection, id: &'static str, title: &'static str| {
        let active = model.active_section == section;
        let on_select = Rc::clone(&actions.on_select_section);
        let mut el = div()
            .id(id)
            .h(px(22.0))
            .px(px(10.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .font(cap_font.clone())
            .text_size(px(11.5))
            .line_height(px(14.0))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_select(section, window, cx);
            })
            .child(title);

        if active {
            el = el.bg(theme.colors.grafite).text_color(theme.colors.papel);
        } else {
            el = el
                .text_color(theme.colors.apagado)
                .hover(move |s| s.bg(tab_hover_bg).text_color(tab_hover_fg));
        }
        el
    };

    let tabs = div()
        .h(px(26.0))
        .p(px(2.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .rounded(px(6.0))
        .bg(srgb(0x14, 0x15, 0x17))
        .border_1()
        .border_color(chrome_hairline(theme))
        .child(tab_btn(
            SettingsSection::General,
            "settings-tab-general",
            "General",
        ))
        .child(tab_btn(
            SettingsSection::Hooks,
            "settings-tab-hooks",
            "Hooks",
        ))
        .child(tab_btn(
            SettingsSection::Shortcuts,
            "settings-tab-shortcuts",
            "Shortcuts",
        ));

    let header = div()
        .w_full()
        .px(theme.geometry.spacing_md)
        .py(px(10.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .border_b_1()
        .border_color(chrome_hairline(theme))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .font(label_font.clone())
                        .text_size(px(14.0))
                        .line_height(px(20.0))
                        .text_color(theme.colors.papel)
                        .child("Settings & Tools"),
                )
                .child(tabs),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(keycap_badge(theme, format_primary_shortcut(",")))
                .child(
                    div()
                        .id("settings-sheet-close")
                        .w(px(22.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .text_color(theme.colors.apagado)
                        .text_size(px(13.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(ghost_hover_bg).text_color(ghost_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_dismiss_btn(window, cx);
                        })
                        .child("×"),
                ),
        );

    let body: AnyElement = match model.active_section {
        SettingsSection::General => render_general_tab(theme, model, actions),
        SettingsSection::Hooks => render_hooks_tab(theme, model, actions),
        SettingsSection::Shortcuts => render_shortcuts_tab(theme),
    };

    let vw = f32::from(viewport_size.width);
    let vh = f32::from(viewport_size.height);
    let card_w = if vw.is_finite() {
        (vw - 32.0).clamp(280.0, 600.0)
    } else {
        600.0
    };
    let max_modal_h = if vh.is_finite() {
        (vh - 88.0).clamp(220.0, 520.0)
    } else {
        520.0
    };

    let modal_card = div()
        .id("termoth-settings-sheet-card")
        .w(px(card_w))
        .max_w_full()
        .max_h(px(max_modal_h))
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(theme.geometry.radius_overlay)
        .shadow(theme.overlay_shadows())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(header)
        .child(body);

    let modal_card: AnyElement = if theme.source.reduced_motion || !model.animate_enter {
        modal_card.into_any_element()
    } else {
        modal_card
            .with_animation(
                SharedString::from(format!("settings-sheet-enter-{}", model.open_generation)),
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                |el, raw_t| {
                    let t = if raw_t.is_finite() {
                        raw_t.clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    el.mt(px(4.0 * (1.0 - t))).opacity(t)
                },
            )
            .into_any_element()
    };

    let on_dismiss_left = Rc::clone(&actions.on_dismiss);
    let on_dismiss_right = Rc::clone(&actions.on_dismiss);
    div()
        .id("termoth-settings-sheet-scrim")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .occlude()
        .pt(px(52.0))
        .pb(px(36.0))
        .px(px(16.0))
        .flex()
        .flex_col()
        .items_center()
        .bg(theme.colors.noite.alpha(0.55))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_left(window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss_right(window, cx);
        })
        .child(modal_card)
        .into_any_element()
}

fn render_general_tab(
    theme: &TermothTheme,
    model: &SettingsSheetModel,
    actions: &SettingsSheetActions,
) -> AnyElement {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let label_tabular_font = ui_font(
        TermothTheme::resolve_font_weight(theme.source.typography.ui_label.weight),
        true,
    );
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let (daemon_dot, daemon_text) =
        daemon_status_display(theme, &model.daemon_state, model.daemon_embedded);
    let daemon_ready = matches!(model.daemon_state, DaemonConnectionState::Connected);

    let font_size_display = if model.font_size.is_finite() {
        format!("{:.0}px", model.font_size)
    } else {
        "14px".to_owned()
    };

    let status_row = |name: &'static str,
                      dot: Option<Hsla>,
                      value: SharedString,
                      value_color: Hsla,
                      border_b: bool| {
        let mut right = div().flex().flex_row().items_center().gap(px(6.0));
        if let Some(dot_color) = dot {
            right = right.child(
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .flex_shrink_0()
                    .rounded(theme.geometry.radius_pill)
                    .bg(dot_color),
            );
        }
        right = right.child(
            div()
                .font(metric_font.clone())
                .text_size(metric_size)
                .line_height(metric_lh)
                .text_color(value_color)
                .child(value),
        );

        let mut row = div()
            .w_full()
            .px(px(12.0))
            .py(px(9.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .font(body_font.clone())
                    .text_size(body_size)
                    .line_height(body_lh)
                    .text_color(theme.colors.apagado)
                    .child(name),
            )
            .child(right);
        if border_b {
            row = row.border_b_1().border_color(chrome_hairline(theme));
        }
        row
    };

    let (shell_dot, shell_label, shell_fg) = if daemon_ready {
        (
            theme.colors.luz,
            SharedString::from("Active · OSC 133 + OSC 7"),
            theme.colors.texto,
        )
    } else {
        (
            theme.colors.apagado,
            SharedString::from("Waiting for daemon"),
            theme.colors.apagado,
        )
    };
    let (agent_env_dot, agent_env_label, agent_env_fg) = if daemon_ready {
        (
            theme.colors.luz,
            SharedString::from("Active · nested session vars stripped"),
            theme.colors.texto,
        )
    } else {
        (
            theme.colors.apagado,
            SharedString::from("Waiting for daemon"),
            theme.colors.apagado,
        )
    };

    let env_card = div()
        .w_full()
        .rounded(px(8.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(chrome_hairline(theme))
        .flex()
        .flex_col()
        .child(status_row(
            "Daemon Connection",
            Some(daemon_dot),
            SharedString::from(daemon_text),
            theme.colors.texto,
            true,
        ))
        .child(status_row(
            "Shell Integration",
            Some(shell_dot),
            shell_label,
            shell_fg,
            true,
        ))
        .child(status_row(
            "Clean Agent Env",
            Some(agent_env_dot),
            agent_env_label,
            agent_env_fg,
            true,
        ))
        .child(status_row(
            "Typography",
            None,
            SharedString::from(format!("Figtree · JetBrains Mono {font_size_display}")),
            theme.colors.texto,
            false,
        ));

    let on_toggle_motion = Rc::clone(&actions.on_toggle_reduced_motion);
    let motion_hover = if model.reduced_motion {
        theme.colors.dobra
    } else {
        theme.colors.papel.alpha(0.10)
    };
    let motion_card = div()
        .w_full()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(8.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(chrome_hairline(theme))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .font(label_font)
                        .text_size(label_size)
                        .line_height(label_lh)
                        .text_color(theme.colors.papel)
                        .child("Reduced Motion"),
                )
                .child(
                    div()
                        .font(body_font)
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.apagado)
                        .child("Disables smooth transitions and spring drawer motion"),
                ),
        )
        .child(
            div()
                .id("settings-toggle-reduced-motion")
                .w(px(62.0))
                .h(px(26.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .bg(if model.reduced_motion {
                    theme.colors.dobra.alpha(0.80)
                } else {
                    theme.colors.noite
                })
                .border_1()
                .border_color(if model.reduced_motion {
                    theme.colors.asa.alpha(0.65)
                } else {
                    overlay_hairline(theme)
                })
                .font(metric_font)
                .text_size(px(11.5))
                .text_color(if model.reduced_motion {
                    theme.colors.papel
                } else {
                    theme.colors.texto
                })
                .cursor_pointer()
                .hover(move |s| s.bg(motion_hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_toggle_motion(window, cx);
                })
                .child(if model.reduced_motion { "On" } else { "Off" }),
        );

    let quick_hover_bg = theme.colors.papel.alpha(0.08);
    let quick_hover_fg = theme.colors.papel;
    let quick_btn = |id: &'static str, title: SharedString, hint: SharedString, cb: UiAction| {
        div()
            .id(id)
            .flex_1()
            .min_w(px(0.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(theme.colors.carvao)
            .border_1()
            .border_color(chrome_hairline(theme))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .cursor_pointer()
            .hover(move |s| s.bg(quick_hover_bg).text_color(quick_hover_fg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                cb(window, cx);
            })
            .child(
                div()
                    .truncate()
                    .font(label_tabular_font.clone())
                    .text_size(px(12.5))
                    .line_height(px(16.0))
                    .text_color(theme.colors.papel)
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(keycap_badge(theme, hint)),
            )
    };

    let asks_title = if model.pending_asks_count > 0 {
        SharedString::from(format!("Pending Asks ({})", model.pending_asks_count))
    } else {
        SharedString::from("Open Pending Asks")
    };
    let surface_title = match model.surface_mode {
        SurfaceMode::Terminal => SharedString::from("Switch to Agent View"),
        SurfaceMode::AgentView => SharedString::from("Switch to Terminal"),
    };

    let quick_actions = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .px(px(2.0))
                .font(cap_font)
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child("QUICK ACTIONS"),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_stretch()
                .gap(px(8.0))
                .child(quick_btn(
                    "settings-quick-asks",
                    asks_title,
                    format_primary_shortcut("J"),
                    Rc::clone(&actions.on_open_asks_hub),
                ))
                .child(quick_btn(
                    "settings-quick-surface",
                    surface_title,
                    format_secondary_shift_shortcut("V"),
                    Rc::clone(&actions.on_toggle_surface_mode),
                ))
                .child(quick_btn(
                    "settings-quick-monitor",
                    SharedString::from("System Telemetry"),
                    format_secondary_shift_shortcut("M"),
                    Rc::clone(&actions.on_open_monitor),
                )),
        );

    div()
        .id("settings-general-body")
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(theme.geometry.spacing_md)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_md)
        .child(env_card)
        .child(motion_card)
        .child(quick_actions)
        .into_any_element()
}

fn render_hooks_tab(
    theme: &TermothTheme,
    model: &SettingsSheetModel,
    actions: &SettingsSheetActions,
) -> AnyElement {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, _, _) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let cap_tabular_font = ui_font(
        TermothTheme::resolve_font_weight(theme.source.typography.caption.weight),
        true,
    );
    let (metric_font, _, _) = mono_metric_font(theme);

    let on_copy = Rc::clone(&actions.on_copy_hook_command);
    let on_refresh = Rc::clone(&actions.on_refresh_hooks);
    let on_open_inspector = Rc::clone(&actions.on_open_inspector);
    let btn_hover_bg = theme.colors.papel.alpha(0.10);
    let btn_hover_fg = theme.colors.papel;

    let setup_card = div()
        .w_full()
        .flex_shrink_0()
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(chrome_hairline(theme))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .font(label_font.clone())
                        .text_size(label_size)
                        .line_height(label_lh)
                        .text_color(theme.colors.papel)
                        .child("External Agent Hook Bridge"),
                )
                .child(
                    div()
                        .font(body_font.clone())
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.apagado)
                        .child(
                            "Route agent permission prompts and lifecycle notices over owner-only local IPC.",
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(28.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(6.0))
                        .bg(theme.colors.noite)
                        .border_1()
                        .border_color(chrome_hairline(theme))
                        .truncate()
                        .font(metric_font.clone())
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(theme.colors.texto)
                        .child(TERMOTH_HOOK_SETUP_COMMAND),
                )
                .child(
                    div()
                        .id("settings-copy-hook-cmd")
                        .w(px(108.0))
                        .h(px(28.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.0))
                        .bg(if model.hook_cmd_copied {
                            theme.colors.dobra.alpha(0.80)
                        } else {
                            theme.colors.grafite
                        })
                        .border_1()
                        .border_color(if model.hook_cmd_copied {
                            theme.colors.asa.alpha(0.60)
                        } else {
                            overlay_hairline(theme)
                        })
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(if model.hook_cmd_copied {
                            theme.colors.papel
                        } else {
                            theme.colors.texto
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(btn_hover_bg).text_color(btn_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_copy(window, cx);
                        })
                        .child(if model.hook_cmd_copied {
                            "Copied"
                        } else {
                            "Copy command"
                        }),
                ),
        );

    let stream_header = div()
        .w_full()
        .flex_shrink_0()
        .px(px(2.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .font(cap_tabular_font)
                .text_size(cap_size)
                .line_height(cap_lh)
                .text_color(theme.colors.apagado)
                .child(SharedString::from(format!(
                    "LIVE REDACTED HOOK STREAM ({})",
                    model.hook_events.len()
                ))),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("settings-open-hook-inspector")
                        .h(px(22.0))
                        .px(px(8.0))
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .rounded(px(5.0))
                        .bg(theme.colors.carvao)
                        .border_1()
                        .border_color(overlay_hairline(theme))
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .text_color(theme.colors.texto)
                        .cursor_pointer()
                        .hover(move |s| s.bg(btn_hover_bg).text_color(btn_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_open_inspector(window, cx);
                        })
                        .child("Open Hook Inspector")
                        .child(keycap_badge(
                            theme,
                            format_secondary_shift_shortcut(HOOK_INSPECTOR_KEY),
                        )),
                )
                .child(
                    div()
                        .id("settings-refresh-hooks")
                        .h(px(22.0))
                        .px(px(8.0))
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .rounded(px(5.0))
                        .bg(theme.colors.carvao)
                        .border_1()
                        .border_color(overlay_hairline(theme))
                        .font(cap_font.clone())
                        .text_size(cap_size)
                        .text_color(theme.colors.texto)
                        .cursor_pointer()
                        .hover(move |s| s.bg(btn_hover_bg).text_color(btn_hover_fg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_refresh(window, cx);
                        })
                        .child(
                            div()
                                .font(mono_font(FontWeight::NORMAL))
                                .text_size(px(10.0))
                                .child("\u{f021}"),
                        )
                        .child("Refresh"),
                ),
        );

    let mut events_list = div()
        .id("settings-hooks-stream-list")
        .w_full()
        .flex_1()
        .min_h(px(96.0))
        .max_h(px(260.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(4.0));

    if model.hook_events.is_empty() {
        events_list = events_list.child(
            div()
                .w_full()
                .py(px(28.0))
                .px(theme.geometry.spacing_md)
                .rounded(px(8.0))
                .bg(theme.colors.carvao)
                .border_1()
                .border_color(chrome_hairline(theme))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .font(label_font.clone())
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(theme.colors.texto)
                        .child("No hook events recorded yet"),
                )
                .child(
                    div()
                        .font(body_font)
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.apagado)
                        .text_center()
                        .child(
                            "External agent hooks invoked with termoth-hook stream here over owner-only local IPC.",
                        ),
                ),
        );
    } else {
        for ev in &model.hook_events {
            let mut top_left = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(theme.geometry.radius_compact)
                        .bg(theme.colors.noite)
                        .border_1()
                        .border_color(chrome_hairline(theme))
                        .font(metric_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(theme.colors.texto)
                        .child(ev.agent_kind.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .font(label_font.clone())
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.colors.papel)
                        .child(ev.hook_name.clone()),
                );

            if let Some((chip_text, chip_bg, chip_fg)) =
                hook_outcome_chip(theme, ev.outcome.as_ref(), ev.exit_code)
            {
                top_left = top_left.child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(theme.geometry.radius_compact)
                        .bg(chip_bg)
                        .font(metric_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .text_color(chip_fg)
                        .child(chip_text),
                );
            }

            let mut row = div()
                .id(SharedString::from(format!(
                    "settings-hook-ev-{}",
                    ev.hook_event_id
                )))
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .flex_shrink_0()
                .rounded(px(7.0))
                .bg(theme.colors.carvao)
                .border_1()
                .border_color(chrome_hairline(theme))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(top_left)
                        .child(
                            div()
                                .flex_shrink_0()
                                .font(metric_font.clone())
                                .text_size(px(11.0))
                                .line_height(px(14.0))
                                .text_color(theme.colors.apagado)
                                .child(format_hook_timing(ev.created_at_ms, ev.duration_ms)),
                        ),
                );

            if !ev.detail.is_empty() {
                row = row.child(
                    div()
                        .w_full()
                        .truncate()
                        .font(metric_font.clone())
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(theme.colors.apagado)
                        .child(ev.detail.clone()),
                );
            }

            events_list = events_list.child(row);
        }
    }

    div()
        .id("settings-hooks-body")
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(theme.geometry.spacing_md)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_sm)
        .child(setup_card)
        .child(stream_header)
        .child(events_list)
        .into_any_element()
}

fn render_shortcuts_tab(theme: &TermothTheme) -> AnyElement {
    let (body_font, body_size, body_lh) = ui_body_font(theme);

    let entries: [(&'static str, SharedString); 17] = [
        ("Quick Terminal", format_primary_shortcut("N")),
        ("New Tab", format_primary_shortcut("T")),
        ("New Workspace", format_secondary_shift_shortcut("N")),
        ("Split Right", format_primary_shortcut("D")),
        ("Split Down", format_split_down_shortcut()),
        ("Toggle Pane Zoom", format_secondary_shift_shortcut("Z")),
        ("Close Active Pane", format_primary_shortcut("W")),
        ("Command Palette", format_primary_shortcut("K")),
        ("Pending Asks Hub", format_primary_shortcut("J")),
        (
            "Hook Inspector",
            format_secondary_shift_shortcut(HOOK_INSPECTOR_KEY),
        ),
        ("Toggle Agent View", format_secondary_shift_shortcut("V")),
        ("Settings & Tools", format_primary_shortcut(",")),
        ("Toggle Sidebar", format_primary_shortcut("B")),
        (
            "System Telemetry Monitor",
            format_secondary_shift_shortcut("M"),
        ),
        ("Find in Terminal", format_primary_shortcut("F")),
        ("Restart Shell", format_secondary_shift_shortcut("R")),
        ("Switch Tab 1..9", format_primary_shortcut("1..9")),
    ];

    let nav_entries: [(&'static str, SharedString); 4] = [
        ("Focus Pane Left", format_primary_alt_shortcut("←")),
        ("Focus Pane Right", format_primary_alt_shortcut("→")),
        ("Focus Pane Up", format_primary_alt_shortcut("↑")),
        ("Focus Pane Down", format_primary_alt_shortcut("↓")),
    ];

    let mut table = div()
        .w_full()
        .rounded(px(8.0))
        .bg(theme.colors.carvao)
        .border_1()
        .border_color(chrome_hairline(theme))
        .flex()
        .flex_col();

    let total = entries.len() + nav_entries.len();
    let all_rows = entries.into_iter().chain(nav_entries);
    for (idx, (label, shortcut)) in all_rows.enumerate() {
        let mut row = div()
            .w_full()
            .px(px(12.0))
            .py(px(7.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .font(body_font.clone())
                    .text_size(body_size)
                    .line_height(body_lh)
                    .text_color(theme.colors.texto)
                    .child(label),
            )
            .child(keycap_badge(theme, shortcut));
        if idx + 1 < total {
            row = row.border_b_1().border_color(chrome_hairline(theme));
        }
        table = table.child(row);
    }

    div()
        .id("settings-shortcuts-body")
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(theme.geometry.spacing_md)
        .child(table)
        .into_any_element()
}
