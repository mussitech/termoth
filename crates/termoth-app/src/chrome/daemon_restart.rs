use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, InteractiveElement, IntoElement, MouseButton,
    ParentElement, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, TextOverflow,
    div, ease_out_quint, prelude::FluentBuilder as _, px,
};
use termoth_ui::TermothTheme;

use crate::chrome::asks_hub::badge_chip;
use crate::chrome::scroll_hint::{ScrollHint, scroll_hint, watch_scroll_hint};
use crate::chrome::segmented::{segment, segmented_track};
use crate::chrome::{
    UiAction, UiCallback, caption_font, chrome_hairline, overlay_hairline, text_tooltip,
    ui_body_font, ui_label_font,
};
use crate::workspace_view::ASKS_HUB_REORDER_ACTION_GUARD;

/// Which pointer presses a confirmation acts on, so that the click that opened it cannot also
/// answer it. Judged by the press, see [`crate::chrome::click_sequence`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PressGuard {
    opened_at: Instant,
    accepted: Rc<Cell<bool>>,
}

impl PressGuard {
    #[must_use]
    pub fn new(opened_at: Instant) -> Self {
        Self {
            opened_at,
            accepted: Rc::default(),
        }
    }

    /// Records a press. A second or later click of a sequence, or a press just after the dialog
    /// opened, is not accepted.
    pub fn press(&self, click_count: usize, now: Instant) -> bool {
        let accepted = click_count <= 1
            && now.saturating_duration_since(self.opened_at) >= ASKS_HUB_REORDER_ACTION_GUARD;
        self.accepted.set(accepted);
        accepted
    }

    /// Whether the press of this release was accepted; each press answers once.
    fn take(&self) -> bool {
        self.accepted.replace(false)
    }
}

/// Confirmation state. Keyboard focus starts on Cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonRestartDialog {
    pub restart_focused: bool,
    pub presses: PressGuard,
}

impl DaemonRestartDialog {
    #[must_use]
    pub fn open(now: Instant) -> Self {
        Self {
            restart_focused: false,
            presses: PressGuard::new(now),
        }
    }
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
    dialog: &DaemonRestartDialog,
    scroll: &ScrollHandle,
    actions: &DaemonRestartActions,
) -> AnyElement {
    let text = ConfirmationText {
        id: "daemon-restart",
        title: "Restart the daemon?".into(),
        body: "Every open terminal and tab closes, in all windows, and whatever runs in them \
               ends. Pending approvals are cancelled. Workspaces are kept."
            .into(),
        names: Vec::new(),
        after: None,
        confirm: "Restart daemon".into(),
        confirm_enabled: true,
        destructive: true,
        roomy: false,
    };
    render_confirmation(
        theme,
        text,
        dialog.restart_focused,
        &dialog.presses,
        scroll,
        actions,
        None,
    )
}

/// What a destructive confirmation says. `id` keeps its elements apart from other dialogs.
pub struct ConfirmationText {
    pub id: &'static str,
    pub title: SharedString,
    pub body: SharedString,
    /// What the action is about, one line each, apart from the app's own sentences.
    pub names: Vec<ListedName>,
    pub after: Option<SharedString>,
    pub confirm: SharedString,
    /// `false` when there is nothing to act on.
    pub confirm_enabled: bool,
    /// The action ends or deletes something: it is drawn in red.
    pub destructive: bool,
    /// Each listed name is an entry of several lines: entries are set further apart.
    pub roomy: bool,
}

/// A segmented choice that changes what a confirmation is about.
pub struct ConfirmationChoice {
    pub label: SharedString,
    pub options: Vec<SharedString>,
    pub selected: usize,
    pub focused: bool,
    pub on_select: UiCallback<usize>,
    /// What the option that lists the most says. The card then takes its height from it, within
    /// bounds, and not from the selected one. `None` for a card of one fixed height.
    pub longest: Option<ConfirmationText>,
}

impl fmt::Debug for ConfirmationChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmationChoice")
            .field("selected", &self.selected)
            .field("focused", &self.focused)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ConfirmationText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmationText")
            .field("id", &self.id)
            .field("title_len", &self.title.len())
            .field("body_len", &self.body.len())
            .field("names_len", &self.names.len())
            .field("after_len", &self.after.as_deref().map(str::len))
            .field("confirm_len", &self.confirm.len())
            .field("confirm_enabled", &self.confirm_enabled)
            .field("destructive", &self.destructive)
            .field("roomy", &self.roomy)
            .finish()
    }
}

/// A name and what is said about it.
#[derive(Clone)]
pub struct ListedName {
    pub name: SharedString,
    /// The app's word and a second name, each apart so that neither name can pass for it.
    pub asked: Option<(SharedString, SharedString)>,
    /// Text from outside the app, on its own line under the names.
    pub quote: Option<ListedQuote>,
    pub note: Option<SharedString>,
}

/// Text from outside the app that a listed name is told apart by.
#[derive(Clone)]
pub struct ListedQuote {
    /// Of what is quoted, so that a tooltip never stays over other text.
    pub key: SharedString,
    /// What is shown, already marked as a quotation.
    pub text: SharedString,
    /// All of it, for its tooltip.
    pub whole: SharedString,
}

impl fmt::Debug for ListedQuote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListedQuote")
            .field("whole_len", &self.whole.len())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ListedName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListedName")
            .field("name_len", &self.name.len())
            .field("note_len", &self.note.as_deref().map(str::len))
            .finish()
    }
}

/// A name from outside the app, in its own box so that it cannot read as the app's text.
pub(crate) fn name_chip(theme: &TermothTheme, name: SharedString) -> gpui::Div {
    badge_chip(
        theme,
        name,
        theme.colors.noite,
        chrome_hairline(theme),
        theme.colors.papel,
    )
    .flex_shrink(1.0)
    .min_w(px(0.0))
}

/// Height of a confirmation with a choice, which therefore does not move as the choice changes,
/// and the least and most of one sized by its longest option. A smaller window gives it less.
const CHOICE_CARD_HEIGHT_PX: f32 = 380.0;
const SIZED_CARD_MAX_HEIGHT_PX: f32 = 640.0;

/// The part of a confirmation between the title or choice and the buttons. With an `id`, its
/// quotes have their tooltips; without one, it is only there to be measured.
fn confirmation_body(
    theme: &TermothTheme,
    id: Option<&'static str>,
    body: SharedString,
    names: Vec<ListedName>,
    after: Option<SharedString>,
    roomy: bool,
) -> gpui::Div {
    let (body_font, body_size, body_lh) = ui_body_font(theme);
    div()
        .flex()
        .flex_col()
        .gap(theme.geometry.spacing_xs)
        .font(body_font)
        .text_size(body_size)
        .line_height(body_lh)
        .text_color(theme.colors.texto)
        .child(body)
        .children(names.into_iter().enumerate().map(|(index, listed)| {
            let mut names = div()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(theme.geometry.spacing_xs)
                .child(name_chip(theme, listed.name));
            if let Some((word, asked)) = listed.asked {
                names = names
                    .child(div().flex_shrink_0().child(word))
                    .child(name_chip(theme, asked));
            }
            let row = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(theme.geometry.spacing_sm)
                .child(names)
                .children(listed.note.map(|note| {
                    div()
                        .flex_shrink_0()
                        .text_color(theme.colors.apagado)
                        .child(note)
                }));
            div()
                .flex()
                .flex_col()
                .gap(theme.geometry.spacing_xs)
                .when(roomy && index > 0, |el| el.mt(theme.geometry.spacing_sm))
                .child(row)
                .children(listed.quote.map(|quote| {
                    let shown = div().w_full().text_color(theme.colors.apagado).child(
                        div()
                            .w_full()
                            .text_overflow(TextOverflow::Truncate("…”".into()))
                            .line_clamp(2)
                            .child(quote.text),
                    );
                    match id {
                        Some(id) => shown
                            .id(SharedString::from(format!("{id}-quote-{}", quote.key)))
                            .tooltip(text_tooltip(theme, vec![quote.whole]))
                            .into_any_element(),
                        None => shown.into_any_element(),
                    }
                }))
        }))
        .children(after)
}

/// The app's confirmation of a destructive action: a scrim, Cancel and the action in red. The
/// title, the choice and the buttons stay on screen; what is between them scrolls with `scroll`.
#[must_use]
pub fn render_confirmation(
    theme: &TermothTheme,
    text: ConfirmationText,
    confirm_focused: bool,
    presses: &PressGuard,
    scroll: &ScrollHandle,
    actions: &DaemonRestartActions,
    choice: Option<ConfirmationChoice>,
) -> AnyElement {
    let id = text.id;
    let choice_focused = choice.as_ref().is_some_and(|choice| choice.focused);
    let (cap_font, cap_size, cap_lh) = caption_font(theme);
    let shown_hint = scroll_hint(scroll);
    let hint = shown_hint.map(|hint| {
        let (label, color) = match hint {
            ScrollHint::Below => ("More below, scroll to read · PgDn", theme.colors.cursor),
            ScrollHint::Above => ("More above · PgUp", theme.colors.apagado),
        };
        div()
            .flex_shrink_0()
            .font(cap_font)
            .text_size(cap_size)
            .line_height(cap_lh)
            .text_color(color)
            .child(label)
    });
    let (label_font, label_size, label_lh) = ui_label_font(theme);

    let button = |id: SharedString, label: SharedString, focused: bool, action: &UiAction| {
        let action = Rc::clone(action);
        let (down, up) = (presses.clone(), presses.clone());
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
            .on_mouse_down(MouseButton::Left, move |event, _, _| {
                down.press(event.click_count, Instant::now());
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                if up.take() {
                    action(window, cx);
                }
            })
            .child(label)
    };

    let mut choice = choice;
    let longest = choice.as_mut().and_then(|choice| choice.longest.take());
    let choice = choice.map(|choice| {
        let track = choice.options.into_iter().enumerate().fold(
            segmented_track(theme, choice.focused),
            |track, (index, option)| {
                let on_select = Rc::clone(&choice.on_select);
                let presses = presses.clone();
                let id = SharedString::from(format!("{id}-choice-{index}"));
                track.child(
                    segment(theme, id, option, index == choice.selected).on_mouse_down(
                        MouseButton::Left,
                        move |event, window, cx| {
                            cx.stop_propagation();
                            if presses.press(event.click_count, Instant::now()) {
                                on_select(index, window, cx);
                            }
                        },
                    ),
                )
            },
        );
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_start()
            .gap(theme.geometry.spacing_xs)
            .child(
                div()
                    .font(caption_font(theme).0)
                    .text_size(cap_size)
                    .line_height(cap_lh)
                    .text_color(theme.colors.apagado)
                    .child(choice.label),
            )
            .child(track)
    });
    let has_choice = choice.is_some();
    let sized = longest.is_some();
    let area = div()
        .id(SharedString::from(format!("{id}-text")))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .child(confirmation_body(
            theme,
            Some(id),
            text.body,
            text.names,
            text.after,
            text.roomy,
        ));
    // A sized card is as tall as the longest option's text, measured unseen, with the selected
    // one laid over it.
    let area =
        match longest {
            Some(longest) => {
                div()
                    .relative()
                    .flex_auto()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(div().min_h(px(0.0)).overflow_hidden().invisible().child(
                        confirmation_body(
                            theme,
                            None,
                            longest.body,
                            longest.names,
                            longest.after,
                            longest.roomy,
                        ),
                    ))
                    .child(area.absolute().top(px(0.0)).left(px(0.0)).size_full())
                    .into_any_element()
            }
            None => area
                .when(has_choice, |el| el.flex_1())
                .min_h(px(0.0))
                .into_any_element(),
        };

    let mut card = div()
        .w(px(380.0))
        .max_w_full()
        .max_h_full()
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
                .flex_shrink_0()
                .font(label_font.clone())
                .text_size(label_size)
                .line_height(label_lh)
                .text_color(theme.colors.papel)
                .child(text.title),
        )
        .children(choice)
        .child(area)
        .child(watch_scroll_hint(scroll, shown_hint))
        .children(hint)
        .child(
            div()
                .mt(theme.geometry.spacing_xs)
                .flex_shrink_0()
                .flex()
                .flex_row()
                .justify_end()
                .gap(theme.geometry.spacing_sm)
                .child(
                    button(
                        format!("{id}-cancel").into(),
                        "Cancel".into(),
                        !confirm_focused && !choice_focused,
                        &actions.on_cancel,
                    )
                    .text_color(theme.colors.papel),
                )
                .child(if text.confirm_enabled {
                    button(
                        format!("{id}-confirm").into(),
                        text.confirm,
                        confirm_focused,
                        &actions.on_confirm,
                    )
                    .text_color(if text.destructive {
                        theme.colors.erro
                    } else {
                        theme.colors.luz
                    })
                    .into_any_element()
                } else {
                    div()
                        .px(theme.geometry.spacing_md)
                        .py(px(6.0))
                        .rounded(theme.geometry.radius_control)
                        .bg(theme.colors.noite)
                        .border_1()
                        .border_color(chrome_hairline(theme))
                        .font(label_font.clone())
                        .text_size(label_size)
                        .line_height(label_lh)
                        .text_color(theme.colors.apagado)
                        .child(text.confirm)
                        .into_any_element()
                }),
        );
    if sized {
        card = card.min_h(px(CHOICE_CARD_HEIGHT_PX));
    } else if has_choice {
        card = card.h(px(CHOICE_CARD_HEIGHT_PX));
    }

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

    // Bounds a sized card by both its most and the window.
    let card = if sized {
        div()
            .w(px(380.0))
            .max_w_full()
            .h_full()
            .max_h(px(SIZED_CARD_MAX_HEIGHT_PX))
            .flex()
            .flex_col()
            .justify_center()
            .child(card)
            .into_any_element()
    } else {
        card
    };

    let on_cancel = Rc::clone(&actions.on_cancel);
    let presses = presses.clone();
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
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            if presses.press(event.click_count, Instant::now()) {
                on_cancel(window, cx);
            }
        })
        .child(card)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_click_that_opened_a_confirmation_cannot_answer_it() {
        let opened = Instant::now();
        let later = opened + ASKS_HUB_REORDER_ACTION_GUARD;
        let presses = PressGuard::new(opened);
        assert!(!presses.press(1, opened) && !presses.take());
        assert!(!presses.press(2, later) && !presses.take());
        assert!(presses.press(1, later) && presses.take());
        assert!(!presses.take());
    }
}
