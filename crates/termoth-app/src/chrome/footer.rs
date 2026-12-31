use std::sync::Arc;

use gpui::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, px, relative,
};
use termoth_monitor::{format_bytes_compact, format_cpu_compact};
use termoth_protocol::PaneStatus;
use termoth_redact::Redactor;
use termoth_ui::{TermothTheme, ui_font};

use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, SanitizedGitSummary, UiAction, footer_font, format_display_path,
    format_pane_status_label, format_primary_shortcut, keycap_badge, mono_metric_font,
    pane_status_to_cursor_state, status_dot, telemetry_bar_color, telemetry_text_color,
};
use crate::monitor_bridge::{TelemetrySeverity, classify_pressure};

/// Daemon link state rendered on the left side of the status footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonConnectionState {
    Connecting,
    Connected,
    Reconnecting,
    Disconnected,
}

/// Live CPU/RAM telemetry summary displayed inside the right-aligned footer pill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FooterTelemetry {
    pub host_cpu_percent: f32,
    pub host_memory_percent: f32,
    pub termoth_rss_bytes: u64,
}

/// Snapshot of sanitized values rendered inside the `26px` status footer.
#[derive(Debug, Clone)]
pub struct FooterModel {
    pub daemon_state: DaemonConnectionState,
    pub cwd_display: SharedString,
    pub git: Option<SanitizedGitSummary>,
    pub cols: u16,
    pub rows: u16,
    pub pane_status: Option<PaneStatus>,
    pub telemetry: Option<FooterTelemetry>,
    pub monitor_open: bool,
}

/// Interactive actions exposed by the status footer.
pub struct FooterActions {
    pub on_reconnect: UiAction,
    pub on_toggle_monitor: UiAction,
    pub on_toggle_palette: UiAction,
}

impl std::fmt::Debug for FooterActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FooterActions").finish_non_exhaustive()
    }
}

/// Formats a footer working-directory string by folding any leading home directory prefix into
/// `~` BEFORE fail-closed redaction and single-line display sanitization.
#[must_use]
pub fn format_footer_cwd(
    redactor: Option<&Redactor>,
    path: &str,
    home: Option<&str>,
) -> SharedString {
    SharedString::from(format_display_path(
        redactor,
        path,
        home,
        DEFAULT_MAX_DISPLAY_CHARS,
    ))
}

/// Renders the `26px` Termoth status footer (`#1c1d1f`, `1px` top border, `tabular-nums` live
/// metrics, daemon status, home-folded redacted CWD, sanitized git branch + dirty counts, live
/// CPU/RAM telemetry pill toggling the opaque monitor modal, pane dimensions, attention state, and
/// `⌘K` / `Ctrl+Shift+K` shortcut hint).
#[must_use]
pub fn render_footer(
    theme: &TermothTheme,
    model: &FooterModel,
    actions: &FooterActions,
) -> AnyElement {
    let (ft_font, ft_size, ft_lh) = footer_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let sep = || {
        div()
            .w(px(1.0))
            .h(px(12.0))
            .flex_shrink_0()
            .bg(theme.colors.linha)
    };

    let (daemon_dot_color, daemon_label, can_reconnect) = match model.daemon_state {
        DaemonConnectionState::Connected => (theme.colors.luz, "Connected", false),
        DaemonConnectionState::Connecting => (theme.colors.cursor, "Connecting", false),
        DaemonConnectionState::Reconnecting => (theme.colors.cursor, "Reconnecting", false),
        DaemonConnectionState::Disconnected => (theme.colors.erro, "Disconnected", true),
    };

    let on_reconnect = Arc::clone(&actions.on_reconnect);
    let mut daemon_chip = div()
        .id("footer-daemon-status")
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .flex_shrink_0()
        .child(
            div()
                .w(px(7.0))
                .h(px(7.0))
                .rounded(theme.geometry.radius_pill)
                .bg(daemon_dot_color),
        )
        .child(
            div()
                .text_color(if can_reconnect {
                    theme.colors.papel
                } else {
                    theme.colors.texto
                })
                .child(daemon_label),
        );

    if can_reconnect {
        daemon_chip = daemon_chip.cursor_pointer().on_click(move |_, window, cx| {
            on_reconnect(window, cx);
        });
    }

    let mut left = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(theme.geometry.spacing_sm)
        .overflow_hidden()
        .child(daemon_chip)
        .child(sep())
        .child(
            div()
                .max_w(px(260.0))
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis_start()
                .text_color(theme.colors.apagado)
                .child(model.cwd_display.clone()),
        );

    if let Some(git) = model.git.as_ref() {
        left = left.child(sep());
        let mut git_seg = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0()
            .font(metric_font.clone())
            .text_size(metric_size)
            .line_height(metric_lh)
            .child(
                div()
                    .max_w(px(150.0))
                    .truncate()
                    .text_color(theme.colors.texto)
                    .child(git.head_label.clone()),
            );

        if git.staged > 0 || git.unstaged > 0 || git.untracked > 0 {
            git_seg = git_seg
                .child(
                    div()
                        .text_color(theme.colors.luz)
                        .child(SharedString::from(format!("+{}", git.staged))),
                )
                .child(
                    div()
                        .text_color(theme.colors.cursor)
                        .child(SharedString::from(format!("~{}", git.unstaged))),
                )
                .child(
                    div()
                        .text_color(theme.colors.apagado)
                        .child(SharedString::from(format!("?{}", git.untracked))),
                );
        }

        if git.broken_worktree {
            git_seg = git_seg.child(
                div()
                    .px(px(5.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.erro.alpha(0.18))
                    .text_color(theme.colors.erro)
                    .child("worktree unmounted"),
            );
        }

        left = left.child(git_seg);
    }

    // Discreet live CPU/RAM telemetry pill using `ui_font(Medium, true)` with `tabular-nums`.
    let (telemetry_label, fill_ratio, severity) = match model.telemetry {
        Some(t) => {
            let sev = classify_pressure(t.host_cpu_percent, t.host_memory_percent);
            let cpu = format_cpu_compact(t.host_cpu_percent);
            let ram = format_bytes_compact(t.termoth_rss_bytes);
            let ratio = if t.host_cpu_percent.is_finite() {
                (t.host_cpu_percent / 100.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (
                SharedString::from(format!("CPU {cpu} · RAM {ram}")),
                ratio,
                sev,
            )
        }
        None => (
            SharedString::from("CPU --% · RAM --"),
            0.0,
            TelemetrySeverity::Normal,
        ),
    };

    let on_toggle_monitor = Arc::clone(&actions.on_toggle_monitor);
    let pill_hover_bg = theme.colors.grafite;
    let mut telemetry_pill = div()
        .id("footer-telemetry-pill")
        .h(px(20.0))
        .px(px(7.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(theme.geometry.radius_compact)
        .border_1()
        .cursor_pointer()
        .font(ui_font(FontWeight::MEDIUM, true))
        .text_size(px(11.5))
        .line_height(px(15.0))
        .text_color(if model.monitor_open {
            theme.colors.papel
        } else {
            telemetry_text_color(theme, severity)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_toggle_monitor(window, cx);
        })
        .child(
            div()
                .w(px(22.0))
                .h(px(4.0))
                .flex_shrink_0()
                .rounded(theme.geometry.radius_pill)
                .bg(theme.colors.noite)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(fill_ratio))
                        .rounded(theme.geometry.radius_pill)
                        .bg(telemetry_bar_color(theme, severity)),
                ),
        )
        .child(telemetry_label);

    if model.monitor_open {
        telemetry_pill = telemetry_pill
            .bg(theme.colors.grafite)
            .border_color(theme.colors.asa);
    } else {
        telemetry_pill = telemetry_pill
            .bg(theme.colors.noite.alpha(0.6))
            .border_color(theme.colors.linha.alpha(0.75))
            .hover(move |s| s.bg(pill_hover_bg));
    }

    let on_palette = Arc::clone(&actions.on_toggle_palette);
    let mut right = div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(theme.geometry.spacing_sm)
        .child(telemetry_pill)
        .child(sep())
        .child(
            div()
                .font(metric_font)
                .text_size(metric_size)
                .line_height(metric_lh)
                .text_color(theme.colors.apagado)
                .child(SharedString::from(format!("{}×{}", model.cols, model.rows))),
        );

    if let Some(status) = model.pane_status {
        let cursor_state = pane_status_to_cursor_state(status);
        right = right.child(sep()).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(status_dot(theme, cursor_state))
                .child(
                    div()
                        .text_color(theme.colors.texto)
                        .child(format_pane_status_label(status)),
                ),
        );
    }

    right = right.child(sep()).child(
        div()
            .id("footer-palette-hint")
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                on_palette(window, cx);
            })
            .child(keycap_badge(theme, format_primary_shortcut("K"))),
    );

    div()
        .id("termoth-footer")
        .w_full()
        .h(theme.geometry.footer_height)
        .min_h(theme.geometry.footer_min_height)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .px(theme.geometry.spacing_md)
        .gap(theme.geometry.spacing_md)
        .bg(theme.colors.carvao)
        .border_t_1()
        .border_color(theme.colors.linha)
        .font(ft_font)
        .text_size(ft_size)
        .line_height(ft_lh)
        .child(left)
        .child(right)
        .into_any_element()
}
