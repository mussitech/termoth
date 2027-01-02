//! Forgetting closed sessions and resuming one on another account: the buttons of a row, and
//! what is said while and after it happens.

use std::rc::Rc;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    ease_out_quint, px,
};
use termoth_protocol::MthopResumeRequest;
use termoth_ui::TermothTheme;

use super::widgets::{button, pressed};
use super::{
    AgentPeerItem, AgentViewActions, AgentViewModel, PeerLink, offers_account_resume, peer_action,
};
use crate::chrome::peer_actions::{ForgetReport, ForgetSummary};
use crate::chrome::steady_press::steady_press;
use crate::chrome::{
    UiAction, UiCallback, caption_font, mono_metric_font, overlay_hairline, text_tooltip,
    ui_label_font,
};

/// `Forget…` of a closed session, or nothing.
pub(super) fn render_forget(
    theme: &TermothTheme,
    peer: &AgentPeerItem,
    model: &AgentViewModel,
    actions: &AgentViewActions,
) -> Option<Stateful<Div>> {
    (model.can_forget && peer.forgettable && peer.link != PeerLink::Unknown).then(|| {
        let in_flight = model
            .forgetting
            .as_ref()
            .is_some_and(|plan| plan.includes(peer.key));
        let label = if in_flight {
            "Forgetting…"
        } else {
            "Forget…"
        };
        // Not the session being opened.
        let enabled = model.forgetting.is_none() && model.resuming != Some(peer.key);
        let button = forget_button(
            theme,
            SharedString::from(format!("agent-view-forget-{}", peer.key)),
            label.into(),
            enabled.then(|| vec![peer.key]),
            &actions.on_ask_forget,
            actions,
        );
        let guarded_by_row = peer_action(peer, model.resuming.is_some()).is_some();
        button.children((enabled && !guarded_by_row).then(steady_press))
    })
}

/// The third line of such a row. `Resume` itself stays one click on the row.
pub(super) fn render_account_resume(
    theme: &TermothTheme,
    peer: &AgentPeerItem,
    model: &AgentViewModel,
    actions: &AgentViewActions,
) -> Option<Div> {
    if !model.offer_account_resume || !offers_account_resume(peer) {
        return None;
    }
    // The arrow names the key that does it from the selected row.
    let label = if model.peer_cursor == Some(peer.key) {
        "Resume on another account… →"
    } else {
        "Resume on another account…"
    };
    let choose = model.resuming.is_none().then(|| {
        let on_choose = Rc::clone(&actions.on_choose_account);
        let request = MthopResumeRequest {
            key: peer.key,
            last_used_at_ms: peer.last_used_at_ms,
        };
        Rc::new(move |window: &mut Window, cx: &mut App| on_choose(request, window, cx)) as UiAction
    });
    Some(div().w_full().flex().flex_row().child(account_link(
        theme,
        SharedString::from(format!("agent-view-account-{}", peer.key)),
        label.into(),
        choose,
        actions,
    )))
}

/// An underlined line of text inside a row. Disabled, and dimmed, without an `action`.
fn account_link(
    theme: &TermothTheme,
    id: SharedString,
    label: SharedString,
    action: Option<UiAction>,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let (cap_font, _, _) = caption_font(theme);
    let link = div()
        .id(id)
        .flex_shrink_0()
        .border_b_1()
        .border_color(overlay_hairline(theme))
        .font(cap_font)
        .text_size(px(12.0))
        .line_height(px(16.0))
        .child(label);
    match action {
        Some(action) => {
            let hover_fg = theme.colors.papel;
            pressed(link, actions, move |window, cx| action(window, cx))
                .text_color(theme.colors.texto)
                .hover(move |s| s.text_color(hover_fg))
        }
        // The press must not reach the row under it, which may resume this very session.
        None => link
            .text_color(theme.colors.apagado)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
    }
}

/// Disabled, and dimmed, without `keys`.
pub(super) fn forget_button(
    theme: &TermothTheme,
    id: SharedString,
    label: SharedString,
    keys: Option<Vec<u64>>,
    on_ask: &UiCallback<Vec<u64>>,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let action = keys.map(|keys| {
        let on_ask = Rc::clone(on_ask);
        Rc::new(move |window: &mut Window, cx: &mut App| on_ask(keys.clone(), window, cx))
            as UiAction
    });
    row_button(theme, id, label, action, actions)
}

/// A button of the list. Disabled, and dimmed, without an `action`.
fn row_button(
    theme: &TermothTheme,
    id: SharedString,
    label: SharedString,
    action: Option<UiAction>,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let button = button(theme, id).px(px(9.0)).child(label);
    match action {
        Some(action) => pressed(button, actions, move |window, cx| action(window, cx)),
        // The press must not reach the row under it, which may resume this very session.
        None => button
            .text_color(theme.colors.apagado)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
    }
}

/// A forget that needs nothing from the person, said in place of the line under the title so
/// that no row moves: while it runs, and once all of it was done.
pub(super) fn render_peer_confirmation(
    theme: &TermothTheme,
    model: &AgentViewModel,
) -> Option<AnyElement> {
    let (said, tooltip, done) = if let Some(plan) = &model.forgetting {
        let (sentence, name) = plan.progress();
        let said = match name {
            Some(name) => format!("Forgetting {name}…"),
            None => sentence.clone(),
        };
        let tooltip = std::iter::once(sentence)
            .chain(name.map(str::to_owned))
            .collect();
        (said, tooltip, false)
    } else {
        let report = model
            .peer_report
            .as_ref()
            .filter(|report| report.leaves_by_itself())?;
        let ForgetSummary { line, tooltip } = report.summary();
        (line, tooltip, true)
    };
    let tooltip: Vec<SharedString> = tooltip.into_iter().map(SharedString::from).collect();
    let (cap_font, _, _) = caption_font(theme);
    let (metric_font, _, _) = mono_metric_font(theme);
    let mut confirmation = div()
        .id("agent-view-peer-confirmation")
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .font(cap_font)
        .line_height(px(20.0))
        .text_color(theme.colors.apagado)
        // The mono face has the glyph.
        .children(done.then(|| div().flex_shrink_0().font(metric_font).child("✓")))
        .child(div().min_w(px(0.0)).truncate().child(said));
    if !model.dialog_open {
        confirmation = confirmation.tooltip(text_tooltip(theme, tooltip));
    }
    if !done || theme.source.reduced_motion {
        return Some(confirmation.into_any_element());
    }
    let fading = model.peer_report_fading;
    let id = if fading {
        "agent-view-peer-confirmation-out"
    } else {
        "agent-view-peer-confirmation-in"
    };
    Some(
        confirmation
            .with_animation(
                id,
                Animation::new(theme.motion.surface).with_easing(ease_out_quint()),
                move |el, t| el.opacity(if fading { 1.0 - t } else { t }),
            )
            .into_any_element(),
    )
}

/// A forget that did not all go through, under the title until dismissed: inline error text,
/// never a box that reads as a field. Three lines at most, whole in the tooltip.
pub(super) fn render_peer_report(
    theme: &TermothTheme,
    model: &AgentViewModel,
    report: &ForgetReport,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let (label_font, _, _) = ui_label_font(theme);
    let ForgetSummary { line, tooltip } = report.summary();
    let tooltip: Vec<SharedString> = tooltip.into_iter().map(SharedString::from).collect();
    let hover_fg = theme.colors.papel;
    let dismiss = Rc::clone(&actions.on_dismiss_peer_report);
    let dismiss = div()
        .id("agent-view-peer-report-dismiss")
        .flex_shrink_0()
        .w(px(20.0))
        .h(px(20.0))
        // Centred on the first line.
        .mt(px(-2.0))
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.colors.apagado)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover_fg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            dismiss(window, cx);
        })
        .child("×");
    let mut notice = div()
        .id("agent-view-peer-report")
        .w_full()
        .flex_shrink_0()
        // In line with the names and the right column of the rows.
        .pl(px(37.0))
        .pr(px(15.0))
        .py(px(2.0))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(6.0))
        .font(label_font)
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(theme.colors.erro)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .line_clamp(3)
                .text_ellipsis()
                .child(SharedString::from(line)),
        )
        .child(dismiss);
    // Holds the names and reasons the line has no room for.
    if !model.dialog_open {
        notice = notice.tooltip(text_tooltip(theme, tooltip));
    }
    notice
}
