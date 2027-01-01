use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Div, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Pixels, ScrollHandle, SharedString, Size, Stateful,
    StatefulInteractiveElement, Styled, div, ease_out_quint, px,
};
use termoth_ui::{TermothTheme, mono_font, ui_font};

use crate::chrome::about::render_about_tab;
use crate::chrome::daemon_rows::{DaemonRowsModel, daemon_rows};
use crate::chrome::footer::DaemonConnectionState;
use crate::chrome::hook_inspector::HOOK_INSPECTOR_KEY;
use crate::chrome::new_terminal_rows::{NewTerminalsModel, new_terminal_rows};
use crate::chrome::peer_actions::ForgetAge;
use crate::chrome::scroll_hint::scroll_fade;
use crate::chrome::segmented::{segment, segmented_track};
use crate::chrome::terminal_font_rows::{FontCommand, TerminalFontModel, terminal_font_rows};
use crate::chrome::{
    UiAction, UiCallback, caption_font, chrome_hairline, copy_command_button,
    format_primary_alt_shortcut, format_primary_shortcut, format_secondary_shift_shortcut,
    format_split_down_shortcut, format_text_size_shortcut, keycap_badge, mono_metric_font,
    overlay_hairline, text_tooltip, ui_body_font, ui_label_font,
};
use crate::control_plane_state::{SettingsSection, SurfaceMode};
use crate::daemon_settings::DaemonSettingsCommand;
use crate::new_terminals::NewTerminalCommand;
use crate::runtime::DaemonBuild;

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
    pub daemon_build: DaemonBuild,
    pub details_copied: bool,
    pub terminal_font: TerminalFontModel,
    pub new_terminals: NewTerminalsModel,
    pub daemon_rows: DaemonRowsModel,
    pub reduced_motion: bool,
    pub surface_mode: SurfaceMode,
    pub pending_asks_count: usize,
    pub hook_cmd_copied: bool,
    /// The saved age the list starts forgetting closed sessions at.
    pub forget_age: ForgetAge,
    /// The "Check for updates" switch.
    pub check_updates: bool,
    /// What About says about newer versions.
    pub update_line: SharedString,
    /// A newer version is known.
    pub update_found: bool,
    pub update_checking: bool,
    /// Why the switch is not what is saved.
    pub update_problem: Option<&'static str>,
    pub hook_events: Vec<SettingsHookEventItem>,
    /// Scroll position of the open tab.
    pub scroll: ScrollHandle,
}

/// Interactive callbacks wired from the Settings & Tools sheet back into `WorkspaceView`.
pub struct SettingsSheetActions {
    pub on_dismiss: UiAction,
    pub on_select_section: UiCallback<SettingsSection>,
    pub on_toggle_reduced_motion: UiAction,
    pub on_font_command: UiCallback<FontCommand>,
    pub on_new_terminal_command: UiCallback<NewTerminalCommand>,
    pub on_daemon_settings_command: UiCallback<DaemonSettingsCommand>,
    pub on_select_forget_age: UiCallback<ForgetAge>,
    pub on_open_asks_hub: UiAction,
    pub on_toggle_surface_mode: UiAction,
    pub on_open_monitor: UiAction,
    pub on_copy_hook_command: UiAction,
    pub on_refresh_hooks: UiAction,
    pub on_open_inspector: UiAction,
    pub on_copy_details: UiAction,
    pub on_open_link: UiCallback<&'static str>,
    pub on_toggle_update_checks: UiAction,
    pub on_check_updates: UiAction,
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

    let on_dismiss_btn = Rc::clone(&actions.on_dismiss);
    let ghost_hover_bg = theme.colors.papel.alpha(0.10);
    let ghost_hover_fg = theme.colors.papel;

    let tab_btn = |section: SettingsSection, id: &'static str, title: &'static str| {
        let on_select = Rc::clone(&actions.on_select_section);
        segment(theme, id, title, model.active_section == section)
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_select(section, window, cx);
            })
    };

    let tabs = segmented_track(theme, false)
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
        ))
        .child(tab_btn(
            SettingsSection::About,
            "settings-tab-about",
            "About",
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
        SettingsSection::Shortcuts => render_shortcuts_tab(theme, &model.scroll),
        SettingsSection::About => render_about_tab(theme, model, actions),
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

    // Painted over the body after it is laid out, so a tab switch shows it in the same frame.
    let body = div()
        .relative()
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .child(body)
        .child(scroll_fade(
            &model.scroll,
            theme.colors.grafite,
            // Inside the card's border.
            theme.geometry.radius_overlay - px(1.0),
        ));

    let modal_card = div()
        .id("termoth-settings-sheet-card")
        .w(px(card_w))
        .max_w_full()
        // One height for every tab, so nothing moves on a tab switch.
        .h(px(max_modal_h))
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

/// One titled group of rows on a card, divided by hairlines.
pub(crate) fn settings_section(theme: &TermothTheme, title: &'static str, rows: Vec<Div>) -> Div {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let card = rows.into_iter().enumerate().fold(
        div()
            .w_full()
            .rounded(px(8.0))
            .bg(theme.colors.carvao)
            .border_1()
            .border_color(chrome_hairline(theme))
            .flex()
            .flex_col(),
        |card, (index, row)| {
            card.child(if index == 0 {
                row
            } else {
                row.border_t_1().border_color(chrome_hairline(theme))
            })
        },
    );
    div()
        .w_full()
        .flex_shrink_0()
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
                .child(title),
        )
        .child(card)
}

/// A row: the title, and under it an optional note. The caller adds the value or control on the
/// right.
pub(crate) fn settings_row(
    theme: &TermothTheme,
    title: impl Into<SharedString>,
    note: Option<(SharedString, Hsla)>,
) -> Div {
    settings_row_with_problem(theme, title, note, None)
}

/// A `problem` is drawn over the note, which keeps its room so that nothing below moves.
fn settings_row_with_problem(
    theme: &TermothTheme,
    title: impl Into<SharedString>,
    note: Option<(SharedString, Hsla)>,
    problem: Option<SharedString>,
) -> Div {
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, _, _) = ui_body_font(theme);
    let mut text = div()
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
                .child(title.into()),
        );
    if let Some((note, color)) = note {
        let line = div()
            .font(body_font)
            .text_size(px(12.0))
            .line_height(px(16.0))
            .text_color(color)
            .child(note);
        text = text.child(match problem {
            None => line,
            Some(problem) => line.relative().text_color(color.alpha(0.0)).child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .text_color(theme.colors.erro)
                    .child(problem),
            ),
        });
    }
    div()
        .w_full()
        .px(px(12.0))
        .py(px(9.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(text)
}

/// A read-only value on the right of a row, with an optional status dot.
pub(crate) fn settings_value(theme: &TermothTheme, dot: Option<Hsla>, value: SharedString) -> Div {
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    let mut right = div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0));
    if let Some(color) = dot {
        right = right.child(
            div()
                .w(px(6.0))
                .h(px(6.0))
                .flex_shrink_0()
                .rounded(theme.geometry.radius_pill)
                .bg(color),
        );
    }
    right.child(
        div()
            .font(metric_font)
            .text_size(metric_size)
            .line_height(metric_lh)
            .text_color(theme.colors.texto)
            .child(value),
    )
}

/// A small button on the right of a row; `on` draws a toggle that is on. Every state is styled
/// here: an element takes one hover style only, so a caller must not add its own.
pub(crate) fn row_button(
    theme: &TermothTheme,
    id: &'static str,
    label: &'static str,
    on: bool,
) -> Stateful<Div> {
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (bg, border, fg, hover_bg) = if on {
        (
            theme.colors.dobra.alpha(0.80),
            theme.colors.asa.alpha(0.65),
            theme.colors.papel,
            theme.colors.dobra,
        )
    } else {
        (
            theme.colors.grafite,
            overlay_hairline(theme),
            theme.colors.texto,
            theme.colors.papel.alpha(0.10),
        )
    };
    let hover_fg = theme.colors.papel;
    div()
        .id(id)
        .w(px(62.0))
        .h(px(26.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .font(cap_font)
        .text_size(cap_size)
        .line_height(cap_lh)
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .child(label)
}

fn render_general_tab(
    theme: &TermothTheme,
    model: &SettingsSheetModel,
    actions: &SettingsSheetActions,
) -> AnyElement {
    let label_tabular_font = ui_font(
        TermothTheme::resolve_font_weight(theme.source.typography.ui_label.weight),
        true,
    );
    let (daemon_dot, daemon_text) =
        daemon_status_display(theme, &model.daemon_state, model.daemon_embedded);
    let daemon_ready = matches!(model.daemon_state, DaemonConnectionState::Connected);

    let (env_dot, env_label) = if daemon_ready {
        (theme.colors.luz, SharedString::from("Active"))
    } else {
        (
            theme.colors.apagado,
            SharedString::from("Waiting for daemon"),
        )
    };
    let env_value = |id: &'static str, detail: &'static str| {
        settings_value(theme, Some(env_dot), env_label.clone())
            .id(id)
            .tooltip(text_tooltip(theme, vec![SharedString::from(detail)]))
    };

    let status = settings_section(
        theme,
        "STATUS",
        vec![
            settings_row(theme, "Daemon Connection", None).child(settings_value(
                theme,
                Some(daemon_dot),
                daemon_text.into(),
            )),
            settings_row(theme, "Shell Integration", None).child(env_value(
                "settings-shell-integration",
                "Follows prompts, commands and the current folder (OSC\u{a0}133 and OSC\u{a0}7)",
            )),
            settings_row(theme, "Clean Agent Env", None).child(env_value(
                "settings-agent-env",
                "New shells do not inherit another agent session's variables",
            )),
            settings_row(theme, "Typography", None).child(settings_value(
                theme,
                None,
                format!(
                    "Figtree · {} {}px",
                    model.terminal_font.family, model.terminal_font.size
                )
                .into(),
            )),
        ],
    );

    let on_toggle_motion = Rc::clone(&actions.on_toggle_reduced_motion);
    let motion_toggle = row_button(
        theme,
        "settings-toggle-reduced-motion",
        if model.reduced_motion { "On" } else { "Off" },
        model.reduced_motion,
    )
    .on_mouse_down(MouseButton::Left, |_, _, cx| {
        cx.stop_propagation();
    })
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        on_toggle_motion(window, cx);
    });

    let on_toggle_updates = Rc::clone(&actions.on_toggle_update_checks);
    let updates_toggle = row_button(
        theme,
        "settings-toggle-updates",
        if model.check_updates { "On" } else { "Off" },
        model.check_updates,
    )
    .on_mouse_down(MouseButton::Left, |_, _, cx| {
        cx.stop_propagation();
    })
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        on_toggle_updates(window, cx);
    });

    let age_track = ForgetAge::ALL.into_iter().enumerate().fold(
        segmented_track(theme, false),
        |track, (index, age)| {
            let on_select = Rc::clone(&actions.on_select_forget_age);
            let id = SharedString::from(format!("settings-forget-age-{index}"));
            track.child(
                segment(theme, id, age.label(), age == model.forget_age)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_select(age, window, cx);
                    }),
            )
        },
    );
    let settings = settings_section(
        theme,
        "SETTINGS",
        vec![
            settings_row(
                theme,
                "Reduced Motion",
                Some((
                    "Disables smooth transitions and spring drawer motion".into(),
                    theme.colors.apagado,
                )),
            )
            .child(motion_toggle),
            settings_row_with_problem(
                theme,
                "Check for updates",
                Some((
                    "Asks GitHub for the latest release after launch and every 6 hours. \
                     Nothing is downloaded."
                        .into(),
                    theme.colors.apagado,
                )),
                model.update_problem.map(SharedString::from),
            )
            .child(updates_toggle),
            settings_row(
                theme,
                "Forget Closed Sessions",
                Some((
                    "Default age in the Forget confirmation. Nothing is forgotten by itself."
                        .into(),
                    theme.colors.apagado,
                )),
            )
            .child(age_track),
        ],
    );

    let (cap_font, cap_size, cap_lh) = caption_font(theme);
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
        .flex_shrink_0()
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
        .track_scroll(&model.scroll)
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(theme.geometry.spacing_md)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_md)
        .child(settings_section(
            theme,
            "TERMINAL",
            terminal_font_rows(theme, &model.terminal_font, &actions.on_font_command)
                .into_iter()
                .chain(new_terminal_rows(
                    theme,
                    &model.new_terminals,
                    &actions.on_new_terminal_command,
                ))
                .collect(),
        ))
        .child(settings_section(
            theme,
            "SESSIONS",
            daemon_rows(
                theme,
                &model.daemon_rows,
                &actions.on_daemon_settings_command,
            ),
        ))
        .child(settings)
        .child(status)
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
                    copy_command_button(theme, "settings-copy-hook-cmd", model.hook_cmd_copied)
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_copy(window, cx);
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
        .track_scroll(&model.scroll)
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

fn render_shortcuts_tab(theme: &TermothTheme, scroll: &ScrollHandle) -> AnyElement {
    let entries: [(&'static str, SharedString); 21] = [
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
            "Go to Next Waiting Tab",
            format_secondary_shift_shortcut("U"),
        ),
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
        ("Bigger Terminal Text", format_text_size_shortcut("+")),
        ("Smaller Terminal Text", format_text_size_shortcut("-")),
        ("Default Terminal Text Size", format_text_size_shortcut("0")),
    ];

    let nav_entries: [(&'static str, SharedString); 4] = [
        ("Focus Pane Left", format_primary_alt_shortcut("←")),
        ("Focus Pane Right", format_primary_alt_shortcut("→")),
        ("Focus Pane Up", format_primary_alt_shortcut("↑")),
        ("Focus Pane Down", format_primary_alt_shortcut("↓")),
    ];

    let scroll_entries: [(&'static str, SharedString); 2] = [
        ("Scroll One Page", "⇧PgUp  ⇧PgDn".into()),
        (
            "Scroll to Top or Bottom",
            if cfg!(target_os = "macos") {
                "⇧Home  ⇧End  ⌘↑  ⌘↓".into()
            } else {
                "⇧Home  ⇧End".into()
            },
        ),
    ];

    let rows = |entries: &[(&'static str, SharedString)]| {
        entries
            .iter()
            .map(|(label, shortcut)| {
                settings_row(theme, *label, None).child(keycap_badge(theme, shortcut.clone()))
            })
            .collect::<Vec<_>>()
    };

    div()
        .id("settings-shortcuts-body")
        .track_scroll(scroll)
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(theme.geometry.spacing_md)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_md)
        .child(settings_section(theme, "WORKSPACE", rows(&entries)))
        .child(settings_section(theme, "PANE FOCUS", rows(&nav_entries)))
        .child(settings_section(theme, "HISTORY", rows(&scroll_entries)))
        .into_any_element()
}
