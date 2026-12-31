use std::sync::Arc;

use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use termoth_git::RepoSnapshot;
use termoth_protocol::PaneStatus;
use termoth_ui::TermothTheme;

use crate::chrome::{
    footer_font, format_pane_status_label, format_primary_shortcut, keycap_badge, mono_metric_font,
    pane_status_to_cursor_state, status_dot,
};
use crate::git_bridge::{format_head_ref, is_broken_worktree};

/// Daemon link state rendered on the left side of the status footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonConnectionState {
    Connecting,
    Connected,
    Reconnecting,
    Disconnected,
}

/// Snapshot of values rendered inside the `26px` status footer.
#[derive(Debug, Clone)]
pub struct FooterModel {
    pub daemon_state: DaemonConnectionState,
    pub cwd_display: SharedString,
    pub git: Option<RepoSnapshot>,
    pub cols: u16,
    pub rows: u16,
    pub pane_status: Option<PaneStatus>,
}

/// Interactive actions exposed by the status footer.
pub struct FooterActions {
    pub on_reconnect: Arc<dyn Fn(&mut Window, &mut App)>,
    pub on_toggle_palette: Arc<dyn Fn(&mut Window, &mut App)>,
}

impl std::fmt::Debug for FooterActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FooterActions").finish_non_exhaustive()
    }
}

/// Renders the `26px` Termoth status footer (`#1c1d1f`, `1px` top border, `tabular-nums` live
/// metrics, daemon status, redacted CWD, git branch + dirty counts, pane dimensions, attention
/// state, and `⌘K` / `Ctrl+K` shortcut hint).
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
        DaemonConnectionState::Reconnecting => (theme.colors.cursor, "Reconnecting", true),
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
                .max_w(px(280.0))
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis_start()
                .text_color(theme.colors.apagado)
                .child(model.cwd_display.clone()),
        );

    if let Some(snapshot) = model.git.as_ref() {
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
                    .text_color(theme.colors.texto)
                    .child(format_head_ref(&snapshot.head_ref)),
            );

        if snapshot.staged > 0 || snapshot.unstaged > 0 || snapshot.untracked > 0 {
            git_seg = git_seg
                .child(
                    div()
                        .text_color(theme.colors.luz)
                        .child(SharedString::from(format!("+{}", snapshot.staged))),
                )
                .child(
                    div()
                        .text_color(theme.colors.cursor)
                        .child(SharedString::from(format!("~{}", snapshot.unstaged))),
                )
                .child(
                    div()
                        .text_color(theme.colors.apagado)
                        .child(SharedString::from(format!("?{}", snapshot.untracked))),
                );
        }

        if is_broken_worktree(snapshot) {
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

    let on_palette = Arc::clone(&actions.on_toggle_palette);
    let mut right = div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(theme.geometry.spacing_sm)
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
