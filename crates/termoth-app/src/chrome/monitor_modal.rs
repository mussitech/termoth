use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, SharedString, Size, StatefulInteractiveElement, Styled, div,
    ease_out_quint, px, relative,
};
use termoth_monitor::{SystemMonitorSnapshot, format_bytes_compact, format_cpu_compact};
use termoth_protocol::PaneId;
use termoth_theme::CursorState;
use termoth_ui::{SessionBadgeKind, TermothTheme};

use crate::chrome::{
    UiAction, UiCallback, caption_font, chrome_hairline, keycap_badge, mono_metric_font,
    overlay_hairline, session_badge_with_status, telemetry_bar_color, telemetry_text_color,
    ui_body_font, ui_label_font,
};
use crate::monitor_bridge::classify_percent_severity;

/// Single sorted pane telemetry entry displayed inside the System & Termoth Monitor modal.
#[derive(Debug, Clone)]
pub struct MonitorModalPaneRow {
    pub pane_id: PaneId,
    pub title: SharedString,
    pub badge: SessionBadgeKind,
    pub cursor_state: CursorState,
    pub foreground_process: Option<SharedString>,
    pub process_count: usize,
    pub cpu_percent: f32,
    pub rss_bytes: u64,
    pub active: bool,
    pub pinned_protected: bool,
}

/// Snapshot model passed into [`render_monitor_modal`].
#[derive(Debug, Clone)]
pub struct MonitorModalModel {
    pub open_generation: u64,
    pub snapshot: Option<SystemMonitorSnapshot>,
    pub panes: Vec<MonitorModalPaneRow>,
}

/// Interactive callbacks wired from the System & Termoth Monitor modal back into `WorkspaceView`.
pub struct MonitorModalActions {
    pub on_dismiss: UiAction,
    pub on_focus_pane: UiCallback<PaneId>,
    pub on_close_pane: UiCallback<PaneId>,
}

impl fmt::Debug for MonitorModalActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MonitorModalActions")
            .finish_non_exhaustive()
    }
}

/// Renders the strictly **100% opaque** (`grafite` `#26282a` + `linha` hairline +
/// `theme.overlay_shadows()`, ZERO backdrop blur) floating **System & Termoth Monitor** modal.
#[must_use]
pub fn render_monitor_modal(
    theme: &TermothTheme,
    model: &MonitorModalModel,
    viewport_size: Size<Pixels>,
    actions: &MonitorModalActions,
) -> AnyElement {
    let (label_font, _, _) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let (metric_font, metric_size, metric_lh) = mono_metric_font(theme);

    let on_dismiss_btn = Rc::clone(&actions.on_dismiss);
    let close_hover_bg = theme.colors.papel.alpha(0.10);
    let close_hover_fg = theme.colors.papel;

    let core_badge = model
        .snapshot
        .as_ref()
        .filter(|s| s.cpu_core_count > 0)
        .map(|s| {
            let suffix = if s.cpu_core_count == 1 {
                "core"
            } else {
                "cores"
            };
            SharedString::from(format!("{} {suffix}", s.cpu_core_count))
        });

    let mut header_left = div().flex().flex_row().items_center().gap(px(8.0)).child(
        div()
            .font(label_font.clone())
            .text_size(px(14.0))
            .line_height(px(20.0))
            .text_color(theme.colors.papel)
            .child("System & Termoth Monitor"),
    );

    if let Some(cores) = core_badge {
        header_left = header_left.child(
            div()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(theme.geometry.radius_compact)
                .bg(theme.colors.noite)
                .border_1()
                .border_color(overlay_hairline(theme))
                .font(metric_font.clone())
                .text_size(px(11.0))
                .line_height(px(14.0))
                .text_color(theme.colors.apagado)
                .child(cores),
        );
    }

    let header = div()
        .w_full()
        .px(theme.geometry.spacing_md)
        .py(px(10.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(chrome_hairline(theme))
        .child(header_left)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(keycap_badge(theme, "Esc"))
                .child(
                    div()
                        .id("monitor-modal-close")
                        .w(px(22.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .text_color(theme.colors.apagado)
                        .text_size(px(13.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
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

    let mut body = div()
        .id("monitor-modal-body")
        .w_full()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(theme.geometry.spacing_md)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_md);

    if let Some(snap) = model.snapshot.as_ref() {
        // 1. Host CPU & RAM bars (strictly finite so `NaN`/inf can never corrupt layout ratios).
        let host_cpu_pct = if snap.host_cpu_percent.is_finite() {
            snap.host_cpu_percent.clamp(0.0, 100.0)
        } else {
            0.0
        };
        let host_cpu_sev = classify_percent_severity(host_cpu_pct);
        let raw_mem_pct = snap.host_memory_percent();
        let host_mem_pct = if raw_mem_pct.is_finite() {
            raw_mem_pct.clamp(0.0, 100.0)
        } else {
            0.0
        };
        let host_mem_sev = classify_percent_severity(host_mem_pct);

        let meter_row = |label: &'static str,
                         readout: SharedString,
                         pct: f32,
                         sev: crate::monitor_bridge::TelemetrySeverity| {
            let ratio = if pct.is_finite() {
                (pct / 100.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .w_full()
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
                                .child(label),
                        )
                        .child(
                            div()
                                .font(metric_font.clone())
                                .text_size(metric_size)
                                .line_height(metric_lh)
                                .text_color(telemetry_text_color(theme, sev))
                                .child(readout),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded(theme.geometry.radius_pill)
                        .bg(theme.colors.noite)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(ratio))
                                .rounded(theme.geometry.radius_pill)
                                .bg(telemetry_bar_color(theme, sev)),
                        ),
                )
        };

        let host_section = div()
            .w_full()
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .rounded(px(8.0))
            .bg(theme.colors.carvao)
            .border_1()
            .border_color(chrome_hairline(theme))
            .child(meter_row(
                "HOST CPU",
                SharedString::from(format_cpu_compact(host_cpu_pct)),
                host_cpu_pct,
                host_cpu_sev,
            ))
            .child(meter_row(
                "HOST MEMORY",
                SharedString::from(format!(
                    "{} / {} ({})",
                    format_bytes_compact(snap.host_memory_used_bytes),
                    format_bytes_compact(snap.host_memory_total_bytes),
                    format_cpu_compact(host_mem_pct),
                )),
                host_mem_pct,
                host_mem_sev,
            ));

        // 2. Termoth Core section (deduplicated when daemon runs in-process).
        let is_embedded = snap.daemon_pid == Some(snap.app_pid);
        let core_rss = snap.termoth_core_rss_bytes();
        let total_rss = snap.total_termoth_rss_bytes();

        let daemon_label = match snap.daemon_pid {
            Some(_) if is_embedded => SharedString::from("termothd (embedded)"),
            Some(pid) => SharedString::from(format!("termothd (pid {pid})")),
            None => SharedString::from("termothd (disconnected)"),
        };

        let daemon_metrics = if is_embedded {
            SharedString::from("included in app")
        } else if snap.daemon_pid.is_some() {
            SharedString::from(format!(
                "{} · {}",
                format_cpu_compact(snap.daemon_cpu_percent),
                format_bytes_compact(snap.daemon_rss_bytes)
            ))
        } else {
            SharedString::from("—")
        };

        let core_row = |name: SharedString, metrics: SharedString, highlight: bool| {
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .font(body_font.clone())
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(if highlight {
                            theme.colors.papel
                        } else {
                            theme.colors.texto
                        })
                        .child(name),
                )
                .child(
                    div()
                        .font(metric_font.clone())
                        .text_size(metric_size)
                        .line_height(metric_lh)
                        .text_color(if highlight {
                            theme.colors.luz
                        } else {
                            theme.colors.apagado
                        })
                        .child(metrics),
                )
        };

        let core_section = div()
            .w_full()
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .rounded(px(8.0))
            .bg(theme.colors.carvao)
            .border_1()
            .border_color(chrome_hairline(theme))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .pb(px(2.0))
                    .child(
                        div()
                            .font(cap_font.clone())
                            .text_size(cap_size)
                            .line_height(cap_lh)
                            .text_color(theme.colors.apagado)
                            .child("TERMOTH CORE"),
                    )
                    .child(
                        div()
                            .font(metric_font.clone())
                            .text_size(px(11.0))
                            .text_color(theme.colors.texto)
                            .child(SharedString::from(format!(
                                "Core {} · Total {}",
                                format_bytes_compact(core_rss),
                                format_bytes_compact(total_rss)
                            ))),
                    ),
            )
            .child(core_row(
                SharedString::from(format!("termoth-app (pid {})", snap.app_pid)),
                SharedString::from(format!(
                    "{} · {}",
                    format_cpu_compact(snap.app_cpu_percent),
                    format_bytes_compact(snap.app_rss_bytes)
                )),
                false,
            ))
            .child(core_row(daemon_label, daemon_metrics, false));

        body = body.child(host_section).child(core_section);
    } else {
        body = body.child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme.colors.carvao)
                .border_1()
                .border_color(chrome_hairline(theme))
                .font(body_font.clone())
                .text_size(body_size)
                .line_height(body_lh)
                .text_color(theme.colors.apagado)
                .child("Collecting live host and pane telemetry…"),
        );
    }

    // 3. Sorted per-pane process breakdown table.
    let mut panes_list = div()
        .id("monitor-modal-panes-list")
        .w_full()
        .max_h(px(232.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(4.0));

    if model.panes.is_empty() {
        panes_list = panes_list.child(
            div()
                .w_full()
                .py(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .font(body_font.clone())
                .text_size(body_size)
                .line_height(body_lh)
                .text_color(theme.colors.apagado)
                .child("No active terminal panes"),
        );
    } else {
        for pane in &model.panes {
            let pane_id = pane.pane_id;
            let on_focus = Rc::clone(&actions.on_focus_pane);
            let on_close = Rc::clone(&actions.on_close_pane);
            let row_hover_bg = theme.colors.noite.alpha(0.7);
            let btn_hover_bg = theme.colors.papel.alpha(0.10);
            let close_hover_bg = theme.colors.erro.alpha(0.22);
            let close_hover_fg = theme.colors.erro;
            let hover_fg = theme.colors.papel;
            let row_bg = if pane.active {
                theme.colors.noite
            } else {
                theme.colors.carvao
            };

            let sub_meta = match (pane.foreground_process.as_ref(), pane.process_count) {
                (Some(proc_name), count) if count > 1 => {
                    SharedString::from(format!("{proc_name} · {count} procs"))
                }
                (Some(proc_name), _) => proc_name.clone(),
                (None, count) if count > 0 => SharedString::from(format!("{count} proc")),
                _ => SharedString::from("idle"),
            };

            let cpu_sev = classify_percent_severity(pane.cpu_percent);

            let row = div()
                .id(SharedString::from(format!("monitor-pane-{}", pane_id.0)))
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .rounded(px(8.0))
                .bg(row_bg)
                .border_1()
                .border_color(if pane.active {
                    theme.colors.papel.alpha(0.16)
                } else {
                    chrome_hairline(theme)
                })
                .hover(move |s| s.bg(row_hover_bg))
                .child(session_badge_with_status(
                    theme,
                    pane.badge,
                    pane.cursor_state,
                    row_bg,
                    18.0,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .truncate()
                                .font(label_font.clone())
                                .text_size(px(12.0))
                                .line_height(px(16.0))
                                .text_color(if pane.active {
                                    theme.colors.papel
                                } else {
                                    theme.colors.texto
                                })
                                .child(pane.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .font(metric_font.clone())
                                .text_size(px(11.0))
                                .line_height(px(14.0))
                                .text_color(theme.colors.apagado)
                                .child(sub_meta),
                        ),
                )
                .child(
                    div()
                        .w(px(46.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .font(metric_font.clone())
                        .text_size(metric_size)
                        .line_height(metric_lh)
                        .text_color(telemetry_text_color(theme, cpu_sev))
                        .child(SharedString::from(format_cpu_compact(pane.cpu_percent))),
                )
                .child(
                    div()
                        .w(px(54.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .font(metric_font.clone())
                        .text_size(metric_size)
                        .line_height(metric_lh)
                        .text_color(theme.colors.texto)
                        .child(SharedString::from(format_bytes_compact(pane.rss_bytes))),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("monitor-focus-{}", pane_id.0)))
                                .w(px(52.0))
                                .h(px(22.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.0))
                                .bg(theme.colors.grafite)
                                .border_1()
                                .border_color(overlay_hairline(theme))
                                .font(cap_font.clone())
                                .text_size(cap_size)
                                .text_color(theme.colors.texto)
                                .cursor_pointer()
                                .hover(move |s| s.bg(btn_hover_bg).text_color(hover_fg))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_focus(pane_id, window, cx);
                                })
                                .child("Focus"),
                        )
                        .child(if pane.pinned_protected {
                            div()
                                .id(SharedString::from(format!("monitor-close-{}", pane_id.0)))
                                .w(px(22.0))
                                .h(px(22.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(theme.geometry.radius_compact)
                                .text_color(theme.colors.apagado.alpha(0.35))
                                .text_size(px(12.0))
                                .child("×")
                        } else {
                            div()
                                .id(SharedString::from(format!("monitor-close-{}", pane_id.0)))
                                .w(px(22.0))
                                .h(px(22.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.0))
                                .text_color(theme.colors.apagado)
                                .text_size(px(12.0))
                                .cursor_pointer()
                                .hover(move |s| s.bg(close_hover_bg).text_color(close_hover_fg))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    on_close(pane_id, window, cx);
                                })
                                .child("×")
                        }),
                );

            panes_list = panes_list.child(row);
        }
    }

    let panes_section = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .w_full()
                .px(px(2.0))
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
                        .child(SharedString::from(format!(
                            "ACTIVE PANES ({})",
                            model.panes.len()
                        ))),
                )
                .child(
                    div()
                        .pr(px(93.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .font(cap_font)
                        .text_size(cap_size)
                        .line_height(cap_lh)
                        .text_color(theme.colors.apagado)
                        .child(div().w(px(46.0)).flex().justify_end().child("CPU"))
                        .child(div().w(px(54.0)).flex().justify_end().child("RAM")),
                ),
        )
        .child(panes_list);

    body = body.child(panes_section);

    let vh = f32::from(viewport_size.height);
    let max_modal_h = if vh.is_finite() {
        (vh - 46.0 - 32.0).clamp(160.0, 540.0)
    } else {
        540.0
    };
    let modal_card = div()
        .id("termoth-monitor-modal-card")
        .w(px(512.0))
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

    let modal_card: AnyElement = if theme.source.reduced_motion {
        modal_card.into_any_element()
    } else {
        modal_card
            .with_animation(
                SharedString::from(format!("monitor-modal-enter-{}", model.open_generation)),
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                |el, raw_t| {
                    let t = if raw_t.is_finite() {
                        raw_t.clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    el.mb(px(-4.0 * (1.0 - t))).opacity(t)
                },
            )
            .into_any_element()
    };

    let on_dismiss_left = Rc::clone(&actions.on_dismiss);
    let on_dismiss_right = Rc::clone(&actions.on_dismiss);
    // Anchor popover cleanly `6px` above the `26px` footer (`bottom = 32px`), right-aligned near
    // the telemetry pill with `16px` horizontal shadow gutter so shadows never clip window edges.
    div()
        .id("termoth-monitor-modal-scrim")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .occlude()
        .pt(px(46.0))
        .pb(px(32.0))
        .px(px(16.0))
        .flex()
        .flex_col()
        .items_end()
        .justify_end()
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
