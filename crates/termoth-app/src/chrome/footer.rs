use std::rc::Rc;

use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px, relative,
};
use termoth_monitor::{format_bytes_compact, format_cpu_compact};
use termoth_protocol::PaneStatus;
use termoth_redact::Redactor;
use termoth_ui::TermothTheme;

use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, SanitizedGitSummary, UiAction, chrome_hairline, footer_font,
    format_display_path, format_pane_status_label, is_compact_chrome, mono_metric_font,
    pane_status_to_cursor_state, status_dot, telemetry_bar_color, telemetry_text_color,
    text_tooltip, text_tooltip_above,
};
use crate::monitor_bridge::{TelemetrySeverity, classify_pressure};

/// Between two notices that a wide window shows together.
const NOTICE_SEPARATOR: &str = " \u{b7} ";

/// Errors sort first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NoticeKind {
    /// Something was lost or failed.
    Error,
    Information,
}

/// Where a notice comes from, which its `\u{d7}` clears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeSlot {
    Resume,
    Update,
    Restart,
    Daemon,
    Offline,
    Layout,
    ResumeSlow,
    Kept,
    Clipboard,
}

/// One thing the footer says until its `\u{d7}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub slot: NoticeSlot,
    pub kind: NoticeKind,
    pub text: SharedString,
}

/// Dismisses the notices that were on screen.
pub type DismissAction = Rc<dyn Fn(&[Notice], &mut Window, &mut App)>;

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
    /// Columns and rows of the terminal on screen, if one is.
    pub size: Option<(u16, u16)>,
    pub pane_status: Option<PaneStatus>,
    /// Why the pane waits for the person, in the words its sidebar row uses.
    pub waiting_label: Option<&'static str>,
    pub telemetry: Option<FooterTelemetry>,
    pub monitor_open: bool,
    /// Set when the daemon's version differs from the app's, without the restart action.
    pub daemon_notice: Option<SharedString>,
    /// Whether acting on `daemon_notice` offers a restart.
    pub daemon_restart_offered: bool,
    /// A resumed session has a tab that was opened behind what the person is doing.
    pub resumed_behind: bool,
    /// A confirmation is open: no tooltip from behind shows.
    pub dialog_open: bool,
    /// In the order they are said, errors first.
    pub notices: Vec<Notice>,
}

/// Responsive viewport state passed into [`render_footer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FooterState {
    pub is_fullscreen: bool,
    pub window_width: f32,
}

/// Interactive actions exposed by the status footer.
pub struct FooterActions {
    pub on_reconnect: UiAction,
    pub on_toggle_monitor: UiAction,
    pub on_restart_daemon: UiAction,
    pub on_dismiss_error: DismissAction,
    pub on_go_to_resumed: UiAction,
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

/// Renders the `26px` Termoth status footer (`#1c1d1f`, subtle `1px` top hairline, universal
/// `tabular-nums` live metrics, consistent `·` separators, daemon status, home-folded redacted
/// CWD hidden cleanly on compact viewports, sanitized git branch + dirty counts, live CPU/RAM
/// telemetry pill toggling the opaque monitor modal, pane dimensions, and attention state).
#[must_use]
pub fn render_footer(
    theme: &TermothTheme,
    model: &FooterModel,
    state: FooterState,
    actions: &FooterActions,
) -> AnyElement {
    let (ft_font, ft_size, ft_lh) = footer_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);
    let compact_chrome = is_compact_chrome(state.window_width);

    let sep = || {
        div()
            .flex_shrink_0()
            .text_color(theme.colors.papel.alpha(0.20))
            .child("·")
    };

    let (daemon_dot_color, daemon_label, can_reconnect) = match model.daemon_state {
        DaemonConnectionState::Connected => (theme.colors.luz, "Connected", false),
        DaemonConnectionState::Connecting => (theme.colors.cursor, "Connecting", false),
        DaemonConnectionState::Reconnecting => (theme.colors.cursor, "Reconnecting", false),
        DaemonConnectionState::Disconnected => (theme.colors.erro, "Disconnected", true),
    };

    let on_reconnect = Rc::clone(&actions.on_reconnect);
    // A narrow window gives a notice the room of the terminal size, and of the connection's word
    // while connected: what happened must be readable. Any other word says that keys are dropped.
    let noticed = compact_chrome && !model.notices.is_empty();
    // No room for all of the daemon notice, the resumed tab and an error: its words give way.
    let crowded = noticed && model.daemon_restart_offered && model.resumed_behind;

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
        .children(
            (!noticed || model.daemon_state != DaemonConnectionState::Connected).then(|| {
                div()
                    .text_color(if can_reconnect {
                        theme.colors.papel
                    } else {
                        theme.colors.texto
                    })
                    .child(daemon_label)
            }),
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
        .gap(px(6.0))
        .overflow_hidden()
        .child(daemon_chip);

    if let Some(notice) = model.daemon_notice.as_ref() {
        let full = if model.daemon_restart_offered {
            SharedString::from(format!("{notice} Restart…"))
        } else {
            notice.clone()
        };
        let segment = |id: &'static str, text: SharedString| {
            let mut segment = div().id(id).text_color(theme.colors.cursor).child(text);
            if !model.dialog_open {
                segment = segment.tooltip(text_tooltip(theme, vec![full.clone()]));
            }
            if model.daemon_restart_offered {
                let on_restart = Rc::clone(&actions.on_restart_daemon);
                let hover_fg = theme.colors.papel;
                segment = segment
                    .cursor_pointer()
                    .hover(move |s| s.text_color(hover_fg))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_restart(window, cx);
                    });
            }
            segment
        };
        left = left.child(sep());
        if !crowded {
            let said = segment("footer-daemon-version", notice.clone());
            left = left.child(said.min_w(px(0.0)).truncate());
        }
        if model.daemon_restart_offered {
            // The action is its own segment, so that a narrow window never cuts it.
            let restart = segment("footer-daemon-restart", "Restart…".into());
            left = left.child(restart.flex_shrink_0().whitespace_nowrap());
        }
    }

    if model.resumed_behind {
        let on_go = Rc::clone(&actions.on_go_to_resumed);
        let hover_fg = theme.colors.papel;
        left = left.child(sep()).child(
            div()
                .id("footer-resumed-session")
                // The only way to the tab from here: never cut.
                .flex_shrink_0()
                .whitespace_nowrap()
                .cursor_pointer()
                .text_color(theme.colors.cursor)
                .hover(move |s| s.text_color(hover_fg))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_go(window, cx);
                })
                .child(if compact_chrome {
                    "Go to resumed tab"
                } else {
                    "Session resumed in a new tab · Go to it"
                }),
        );
    }

    if let Some(first) = model.notices.first() {
        // A narrow window shows one whole notice and counts the rest, so that the `\u{d7}` never
        // clears what was not shown. The tooltip holds them all.
        let on_screen = if compact_chrome {
            1
        } else {
            model.notices.len()
        };
        let (shown, waiting) = model.notices.split_at(on_screen);
        let said: Vec<&str> = shown.iter().map(|notice| notice.text.as_ref()).collect();
        let said = SharedString::from(said.join(NOTICE_SEPARATOR));
        let shown = shown.to_vec();
        let on_dismiss = Rc::clone(&actions.on_dismiss_error);
        let hover_fg = theme.colors.papel;
        let mut segment = div()
            .id("footer-daemon-error")
            // Room for the dismiss control and some text at the narrowest window.
            .min_w(px(96.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .text_color(match first.kind {
                NoticeKind::Error => theme.colors.erro,
                NoticeKind::Information => theme.colors.papel,
            })
            .child(div().min_w(px(0.0)).truncate().child(said))
            .children((!waiting.is_empty()).then(|| {
                div()
                    .flex_shrink_0()
                    .child(SharedString::from(format!("+{}", waiting.len())))
            }))
            .child(
                // Only this dismisses: a click on a cut error must not lose it.
                div()
                    .id("footer-daemon-error-dismiss")
                    .flex_shrink_0()
                    .px(px(4.0))
                    .cursor_pointer()
                    .hover(move |s| s.text_color(hover_fg))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_dismiss(&shown, window, cx);
                    })
                    .child("×"),
            );
        if !model.dialog_open {
            let height = theme.geometry.footer_height;
            let all = model.notices.iter().map(|notice| notice.text.clone());
            segment = segment.tooltip(text_tooltip_above(theme, all.collect(), height));
        }
        left = left.child(sep()).child(segment);
    } else if !compact_chrome && !model.cwd_display.is_empty() {
        left = left.child(sep()).child(
            div()
                .max_w(px(260.0))
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis_start()
                .text_color(theme.colors.apagado)
                .child(model.cwd_display.clone()),
        );
    }

    // A narrow window has no room for git next to an error.
    let git = model
        .git
        .as_ref()
        .filter(|_| !compact_chrome || model.notices.is_empty());
    if let Some(git) = git {
        left = left.child(sep());
        let mut git_seg = div()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .overflow_hidden()
            .font(metric_font.clone())
            .text_size(metric_size)
            .line_height(metric_lh)
            .child(
                div()
                    .max_w(if compact_chrome { px(96.0) } else { px(150.0) })
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(theme.colors.texto)
                    .child(git.head_label.clone()),
            );

        if !compact_chrome && (git.staged > 0 || git.unstaged > 0 || git.untracked > 0) {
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
                    .flex_shrink_0()
                    .px(px(5.0))
                    .rounded(theme.geometry.radius_compact)
                    .bg(theme.colors.erro.alpha(0.18))
                    .text_color(theme.colors.erro)
                    .child("worktree unmounted"),
            );
        }

        left = left.child(git_seg);
    }

    // Discreet live CPU/RAM telemetry pill using canonical `mono_metric` (`12px` JetBrains Mono, `tabular-nums`).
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

    let on_toggle_monitor = Rc::clone(&actions.on_toggle_monitor);
    let pill_hover_bg = theme.colors.grafite;
    let mut telemetry_pill = div()
        .id("footer-telemetry-pill")
        .h(px(18.0))
        .px(px(7.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .rounded(px(5.0))
        .border_1()
        .cursor_pointer()
        .font(metric_font.clone())
        .text_size(metric_size)
        .line_height(metric_lh)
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
                .w(px(28.0))
                .h(px(4.0))
                .flex_shrink_0()
                .rounded(theme.geometry.radius_pill)
                .bg(theme.colors.papel.alpha(0.14))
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
            .border_color(theme.colors.papel.alpha(0.18));
    } else {
        telemetry_pill = telemetry_pill
            .bg(theme.colors.noite.alpha(0.6))
            .border_color(theme.colors.papel.alpha(0.09))
            .hover(move |s| s.bg(pill_hover_bg));
    }

    let v_sep = || {
        div()
            .w(px(1.0))
            .h(px(12.0))
            .flex_shrink_0()
            .bg(theme.colors.papel.alpha(0.12))
    };

    let mut right = div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(telemetry_pill);

    if let Some((cols, rows)) = model.size.filter(|_| !noticed) {
        right = right.child(v_sep()).child(
            div()
                .font(metric_font)
                .text_size(metric_size)
                .line_height(metric_lh)
                .text_color(theme.colors.apagado)
                .child(SharedString::from(format!("{cols}×{rows}"))),
        );
    }

    if let Some(status) = model.pane_status {
        let cursor_state = pane_status_to_cursor_state(status);
        right = right.child(v_sep()).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(status_dot(theme, cursor_state))
                .child(
                    div().text_color(theme.colors.texto).child(
                        model
                            .waiting_label
                            .map_or_else(|| format_pane_status_label(status), SharedString::from),
                    ),
                ),
        );
    }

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
        .px(if compact_chrome {
            px(10.0)
        } else {
            theme.geometry.spacing_md
        })
        .gap(if compact_chrome {
            theme.geometry.spacing_sm
        } else {
            theme.geometry.spacing_md
        })
        .bg(theme.colors.carvao)
        .border_t_1()
        .border_color(chrome_hairline(theme))
        .font(ft_font)
        .text_size(ft_size)
        .line_height(ft_lh)
        .child(left)
        .child(right)
        .into_any_element()
}
