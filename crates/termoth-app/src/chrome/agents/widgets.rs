//! What the pages of Agents are built from: the title, the captions over the cards and the
//! buttons.

use std::rc::Rc;

use gpui::{
    App, Div, FontWeight, InteractiveElement, MouseButton, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use termoth_ui::{TermothTheme, icon, icon_svg, ui_font};

use super::AgentViewActions;
use crate::chrome::{
    UiAction, chrome_hairline, format_secondary_shift_shortcut, overlay_hairline, text_tooltip,
};

/// Wires a press on `el`: the composer lets go of the keys, then `run`.
pub(super) fn pressed(
    el: Stateful<Div>,
    actions: &AgentViewActions,
    run: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let on_blur = Rc::clone(&actions.on_blur_composer);
    el.cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            on_blur(window, cx);
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            run(window, cx);
        })
}

/// A small raised button, `28px` high.
pub(super) fn button(theme: &TermothTheme, id: impl Into<SharedString>) -> Stateful<Div> {
    let hover_bg = theme.colors.papel.alpha(0.10);
    let hover_fg = theme.colors.papel;
    div()
        .id(id.into())
        .h(px(28.0))
        .px(px(11.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .rounded(px(8.0))
        .bg(theme.colors.grafite)
        .border_1()
        .border_color(overlay_hairline(theme))
        .font(ui_font(FontWeight::MEDIUM, false))
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(theme.colors.texto)
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
}

/// A button that runs an action which takes nothing.
pub(super) fn action_button(
    theme: &TermothTheme,
    id: &'static str,
    label: impl Into<SharedString>,
    action: &UiAction,
    actions: &AgentViewActions,
) -> Stateful<Div> {
    let action = Rc::clone(action);
    pressed(button(theme, id), actions, move |window, cx| {
        action(window, cx)
    })
    .child(label.into())
}

/// The line over a card: its name, and what can be done with all of it on the right.
pub(super) fn caption(theme: &TermothTheme) -> Div {
    div()
        .w_full()
        .min_h(px(28.0))
        .flex_shrink_0()
        .px(px(2.0))
        // The card below belongs to it.
        .mb(px(-6.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .font(ui_font(FontWeight::MEDIUM, false))
        .text_size(px(13.0))
        .line_height(px(18.0))
        .text_color(theme.colors.apagado)
}

/// A name in a caption, cut when the buttons need the room.
pub(super) fn caption_text(text: impl Into<SharedString>) -> Div {
    div().min_w(px(0.0)).truncate().child(text.into())
}

/// A card that says there is nothing, or why.
pub(super) fn note(theme: &TermothTheme, title: impl Into<SharedString>) -> Div {
    crate::chrome::settings::row::card(theme)
        .px(px(18.0))
        .py(px(22.0))
        .items_start()
        .gap(px(10.0))
        .child(
            div()
                .font(ui_font(FontWeight::SEMIBOLD, false))
                .text_size(px(13.5))
                .line_height(px(18.0))
                .text_color(theme.colors.papel)
                .child(title.into()),
        )
}

/// The quieter words of a [`note`].
pub(super) fn note_text(theme: &TermothTheme, text: impl Into<SharedString>) -> Div {
    div()
        .w_full()
        .font(ui_font(FontWeight::NORMAL, false))
        .text_size(px(12.0))
        .line_height(px(17.0))
        .text_color(theme.colors.apagado)
        .child(text.into())
}

/// The title of a page, the line under it and what acts on the whole page.
pub(super) fn head(
    theme: &TermothTheme,
    title: &'static str,
    lead: impl gpui::IntoElement,
    acts: Vec<gpui::AnyElement>,
    compact: bool,
) -> Div {
    let (title_size, title_line) = if compact { (21.0, 26.0) } else { (26.0, 32.0) };
    let (lead_size, lead_line) = if compact { (12.5, 17.0) } else { (14.0, 20.0) };
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .font(ui_font(FontWeight::SEMIBOLD, false))
                        .text_size(px(title_size))
                        .line_height(px(title_line))
                        .text_color(theme.colors.papel)
                        .child(title),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .children(acts),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                // One line: a longer sentence must not move the page.
                .h(px(lead_line))
                .truncate()
                .font(ui_font(FontWeight::NORMAL, false))
                .text_size(px(lead_size))
                .line_height(px(lead_line))
                .text_color(theme.colors.apagado)
                .child(lead),
        )
}

/// Refresh and the account quota. A narrow page keeps the icons alone, and the words of a quota
/// that runs low.
pub(super) fn page_acts(
    theme: &TermothTheme,
    quota_low: usize,
    dialog_open: bool,
    narrow: bool,
    actions: &AgentViewActions,
) -> Vec<gpui::AnyElement> {
    use gpui::IntoElement as _;

    let act = |id: &'static str,
               path: &'static str,
               label: SharedString,
               action: &UiAction,
               low: bool| {
        let action = Rc::clone(action);
        let mut el = pressed(button(theme, id), actions, move |window, cx| {
            action(window, cx)
        })
        .child(icon_svg(path, 14.0, theme.colors.texto));
        if narrow && !low {
            el = el.px(px(0.0)).w(px(28.0));
        } else {
            el = el.child(label);
        }
        if low {
            el = el.border_color(theme.colors.cursor.alpha(0.42));
        } else {
            el = el.border_color(chrome_hairline(theme));
        }
        el
    };
    let refresh = act(
        "agent-view-refresh",
        icon::REFRESH,
        "Refresh".into(),
        &actions.on_refresh,
        false,
    );
    let label = match quota_low {
        0 => SharedString::from("Quota"),
        _ if narrow => SharedString::from("Quota · low"),
        low => SharedString::from(format!("Quota · {low} low")),
    };
    let mut quota = act(
        "agent-view-open-quota",
        icon::GAUGE,
        label,
        &actions.on_open_quota,
        quota_low > 0,
    );
    if !dialog_open {
        let shortcut = format_secondary_shift_shortcut("L");
        quota = quota.tooltip(text_tooltip(
            theme,
            vec![SharedString::from(format!("Account quota ({shortcut})"))],
        ));
    }
    vec![refresh.into_any_element(), quota.into_any_element()]
}
