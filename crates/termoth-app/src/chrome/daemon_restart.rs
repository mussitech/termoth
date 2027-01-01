use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, ease_out_quint, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::{UiAction, overlay_hairline, ui_body_font, ui_label_font};

/// Confirmation state. Keyboard focus starts on Cancel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DaemonRestartDialog {
    pub restart_focused: bool,
}

/// Callbacks of the daemon restart confirmation.
pub struct DaemonRestartActions {
    pub on_confirm: UiAction,
    pub on_cancel: UiAction,
}

impl std::fmt::Debug for DaemonRestartActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonRestartActions")
            .finish_non_exhaustive()
    }
}

/// Renders the opaque confirmation shown before the daemon, and every terminal, is closed.
#[must_use]
pub fn render_daemon_restart(
    theme: &TermothTheme,
    dialog: DaemonRestartDialog,
    actions: &DaemonRestartActions,
) -> AnyElement {
    let text = ConfirmationText {
        id: "daemon-restart",
        title: "Restart the daemon?".into(),
        body: "Every open terminal and tab closes, in all windows, and whatever runs in them \
               ends. Pending approvals are cancelled. Workspaces are kept."
            .into(),
        confirm: "Restart daemon".into(),
    };
    render_confirmation(theme, text, dialog.restart_focused, actions)
}

/// What a destructive confirmation says. `id` keeps its elements apart from other dialogs.
#[derive(Debug)]
pub struct ConfirmationText {
    pub id: &'static str,
    pub title: SharedString,
    pub body: SharedString,
    pub confirm: SharedString,
}

/// The app's confirmation of a destructive action: a scrim, Cancel and the action in red.
#[must_use]
pub fn render_confirmation(
    theme: &TermothTheme,
    text: ConfirmationText,
    confirm_focused: bool,
    actions: &DaemonRestartActions,
) -> AnyElement {
    let id = text.id;
    let (label_font, label_size, label_lh) = ui_label_font(theme);
    let (body_font, body_size, body_lh) = ui_body_font(theme);

    let button = |id: SharedString, label: SharedString, focused: bool, action: &UiAction| {
        let action = Rc::clone(action);
        let hover_bg = theme.colors.linha.alpha(0.45);
        div()
            .id(id)
            .px(theme.geometry.spacing_md)
            .py(px(6.0))
            .rounded(theme.geometry.radius_control)
            .bg(theme.colors.noite)
            .border_1()
            .border_color(if focused {
                theme.colors.asa
            } else {
                theme.colors.linha
            })
            .font(label_font.clone())
            .text_size(label_size)
            .line_height(label_lh)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                action(window, cx);
            })
            .child(label)
    };

    let card = div()
        .w(px(380.0))
        .max_w_full()
        .p(theme.geometry.spacing_lg)
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_sm)
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .rounded(theme.geometry.radius_overlay)
        .shadow(theme.overlay_shadows())
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .font(label_font.clone())
                .text_size(label_size)
                .line_height(label_lh)
                .text_color(theme.colors.papel)
                .child(text.title),
        )
        .child(
            div()
                .font(body_font)
                .text_size(body_size)
                .line_height(body_lh)
                .text_color(theme.colors.texto)
                .child(text.body),
        )
        .child(
            div()
                .mt(theme.geometry.spacing_xs)
                .flex()
                .flex_row()
                .justify_end()
                .gap(theme.geometry.spacing_sm)
                .child(
                    button(
                        format!("{id}-cancel").into(),
                        "Cancel".into(),
                        !confirm_focused,
                        &actions.on_cancel,
                    )
                    .text_color(theme.colors.papel),
                )
                .child(
                    button(
                        format!("{id}-confirm").into(),
                        text.confirm,
                        confirm_focused,
                        &actions.on_confirm,
                    )
                    .text_color(theme.colors.erro),
                ),
        );

    let card: AnyElement = if theme.source.reduced_motion {
        card.into_any_element()
    } else {
        card.with_animation(
            SharedString::from(format!("{id}-enter")),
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

    let on_cancel = Rc::clone(&actions.on_cancel);
    div()
        .id(SharedString::from(format!("{id}-scrim")))
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .occlude()
        .p(px(20.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.colors.noite.alpha(0.55))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_cancel(window, cx);
        })
        .child(card)
        .into_any_element()
}
