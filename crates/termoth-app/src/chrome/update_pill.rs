//! The pill in the top bar that says there is a newer Termoth, and the confirmation to restart
//! into one.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, ease_out_quint, px,
};
use termoth_ui::{TermothTheme, mono_font};

use crate::chrome::daemon_restart::ConfirmationText;
use crate::chrome::titlebar::COMMAND_HEADER_HEIGHT_PX;
use crate::chrome::{UiAction, text_tooltip_below, ui_label_font};
use crate::updates::Notice;

const ICON_ONLY_WIDTH_PX: f32 = 26.0;

fn label(notice: Notice) -> SharedString {
    match notice {
        Notice::Restart => "Restart to update".into(),
        Notice::Update(release) => format!("Update {}", release.version()).into(),
    }
}

/// The labelled pill has a set width, so that it can be checked against the room there is.
fn labelled_width_px(notice: Notice) -> f32 {
    match notice {
        Notice::Restart => 138.0,
        // Seven pixels for each character beyond `0.0.0`.
        Notice::Update(release) => {
            let extra = release.version().len().saturating_sub(5);
            110.0 + 7.0 * f32::from(u8::try_from(extra).unwrap_or(u8::MAX))
        }
    }
}

/// Draws the pill, as a label when `room` holds it and as the arrow alone otherwise. `None` when
/// `room` does not hold the arrow.
///
/// It grows from nothing, so that what has to give way slides instead of jumping.
#[must_use]
pub fn render_update_pill(
    theme: &TermothTheme,
    notice: Notice,
    room: f32,
    on_dismiss: &UiAction,
    on_click: &UiAction,
) -> Option<AnyElement> {
    if room.is_nan() || room < ICON_ONLY_WIDTH_PX {
        return None;
    }
    let labelled = room >= labelled_width_px(notice);
    let width = if labelled {
        labelled_width_px(notice)
    } else {
        ICON_ONLY_WIDTH_PX
    };
    let (glyph, hint) = match notice {
        Notice::Restart => (
            "\u{f021}",
            SharedString::from("A newer Termoth is installed. Restart to use it."),
        ),
        Notice::Update(release) => (
            "\u{f062}",
            SharedString::from(format!(
                "Termoth {} is available. Opens the release page.",
                release.version()
            )),
        ),
    };
    let on_dismiss = Rc::clone(on_dismiss);
    let on_click = Rc::clone(on_click);
    let hover_bg = theme.colors.asa.alpha(0.24);
    let (label_font, _, _) = ui_label_font(theme);

    let mut pill = div()
        .id("titlebar-update")
        .w(px(width))
        .h(px(26.0))
        .flex_shrink_0()
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .rounded(theme.geometry.radius_pill)
        .bg(theme.colors.asa.alpha(0.13))
        .border_1()
        .border_color(theme.colors.asa.alpha(0.38))
        .cursor_pointer()
        .occlude()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(text_tooltip_below(
            theme,
            vec![hint],
            px(COMMAND_HEADER_HEIGHT_PX),
        ))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_dismiss(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        })
        .child(
            div()
                .flex_shrink_0()
                .font(mono_font(gpui::FontWeight::MEDIUM))
                .text_size(px(11.0))
                .line_height(px(14.0))
                .text_color(theme.colors.luz)
                .child(glyph),
        );
    if labelled {
        pill = pill.child(
            div()
                .flex_shrink_0()
                .font(label_font)
                .text_size(px(11.5))
                .line_height(px(14.0))
                .text_color(theme.colors.papel)
                .child(label(notice)),
        );
    }

    if theme.source.reduced_motion {
        return Some(pill.into_any_element());
    }
    let id = match notice {
        Notice::Restart => "titlebar-update-restart",
        Notice::Update(_) => "titlebar-update-release",
    };
    let animated = pill.with_animation(
        id,
        Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
        move |el, raw_t| {
            let t = if raw_t.is_finite() {
                raw_t.clamp(0.0, 1.0)
            } else {
                1.0
            };
            el.w(px(width * t)).opacity(t)
        },
    );
    Some(animated.into_any_element())
}

/// What restarting into the installed build does, which depends on who holds the terminals.
///
/// `hosts_daemon` is whether this process runs a daemon now, connected to it or not.
#[must_use]
pub fn restart_confirmation(hosts_daemon: bool, connected: bool) -> ConfirmationText {
    let body = if hosts_daemon {
        "Termoth closes and opens again as the installed version. This Termoth runs the daemon \
         itself, so every open terminal closes, whatever runs in them ends and pending approvals \
         are cancelled. Workspaces are kept."
    } else if connected {
        "Termoth closes and opens again as the installed version. Your open terminals stay: they \
         run in the Termoth daemon, which keeps running. The daemon stays on its current version \
         until it is restarted; Termoth offers that when its version number is older than the \
         app's."
    } else {
        "Termoth closes and opens again as the installed version. It is not connected to the \
         daemon, so it cannot tell whether your open terminals will stay."
    };
    ConfirmationText {
        id: "app-restart",
        title: "Restart to update?".into(),
        body: body.into(),
        names: Vec::new(),
        after: None,
        confirm: "Restart Termoth".into(),
        confirm_enabled: true,
        destructive: hosts_daemon,
        roomy: false,
    }
}
