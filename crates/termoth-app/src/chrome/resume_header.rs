//! The pane header's state while a terminal has an agent session to bring back.

use std::rc::Rc;

use gpui::{
    AnyElement, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, px,
};
use termoth_protocol::PaneId;
use termoth_ui::{SessionBadgeKind, TermothTheme};

use crate::chrome::{UiCallback, text_tooltip, ui_label_font};

/// The button of a [`ResumeHeader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeButton {
    /// Nothing can be resumed: the line says why.
    None,
    Resume,
    Resuming,
    /// Open in another terminal.
    GoThere,
    /// The daemon is not connected.
    Offline,
}

/// What the header of one terminal says about the session it was running.
#[derive(Debug, Clone)]
pub struct ResumeHeader {
    pub text: SharedString,
    pub badge: SessionBadgeKind,
    pub button: ResumeButton,
    /// Two or more can be resumed and this is the first of them.
    pub resume_all: bool,
}

/// Callbacks of the buttons in a [`ResumeHeader`].
pub struct ResumeActions {
    pub on_resume: UiCallback<PaneId>,
    pub on_resume_all: UiCallback<PaneId>,
    pub on_dismiss: UiCallback<PaneId>,
}

impl std::fmt::Debug for ResumeActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResumeActions").finish_non_exhaustive()
    }
}

fn button(
    theme: &TermothTheme,
    id: String,
    label: &'static str,
    hint: &'static str,
    pane_id: PaneId,
    action: Option<&UiCallback<PaneId>>,
) -> Stateful<gpui::Div> {
    let mut button = div()
        .id(SharedString::from(id))
        .h(px(20.0))
        .flex_shrink_0()
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(5.0))
        .tooltip(text_tooltip(theme, vec![SharedString::from(hint)]))
        .child(label);
    // Pressing a button must neither start a header drag nor move the focus.
    button = button.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    let Some(action) = action else {
        return button.text_color(theme.colors.apagado);
    };
    let action = Rc::clone(action);
    let hover_bg = theme.colors.papel.alpha(0.18);
    button
        .bg(theme.colors.papel.alpha(0.10))
        .text_color(theme.colors.papel)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            action(pane_id, window, cx);
        })
}

/// The text and buttons that take the title's place in the header.
#[must_use]
pub fn render_resume_items(
    theme: &TermothTheme,
    pane_id: PaneId,
    header: &ResumeHeader,
    actions: &ResumeActions,
    is_focused: bool,
) -> AnyElement {
    let (label_font, _, _) = ui_label_font(theme);
    let id = pane_id.0;
    let mut row = div()
        .flex_1()
        .min_w(px(0.0))
        .h(px(20.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .font(label_font)
        .text_size(px(12.0))
        .line_height(px(16.0))
        .child(
            div()
                .id(SharedString::from(format!("resume-text-{id}")))
                .min_w(px(0.0))
                .truncate()
                .text_color(if is_focused {
                    theme.colors.papel
                } else {
                    theme.colors.apagado
                })
                .tooltip(text_tooltip(theme, vec![header.text.clone()]))
                .child(header.text.clone()),
        );
    let resume = match header.button {
        ResumeButton::None => None,
        ResumeButton::Resume => Some(("Resume", Some(&actions.on_resume))),
        ResumeButton::Resuming => Some(("Resuming…", None)),
        ResumeButton::GoThere => Some(("Go to it", Some(&actions.on_resume))),
        ResumeButton::Offline => Some(("Resume", None)),
    };
    if let Some((label, action)) = resume {
        let hint = if header.button == ResumeButton::GoThere {
            "Show the terminal where this session is open"
        } else {
            "Open this session here (also in the command palette)"
        };
        row = row.child(button(
            theme,
            format!("resume-{id}"),
            label,
            hint,
            pane_id,
            action,
        ));
    }
    if header.resume_all {
        row = row.child(button(
            theme,
            format!("resume-all-{id}"),
            "Resume all",
            "Open every remembered session, one after another",
            pane_id,
            Some(&actions.on_resume_all),
        ));
    }
    row.child(button(
        theme,
        format!("resume-dismiss-{id}"),
        "×",
        "Stop offering this session",
        pane_id,
        Some(&actions.on_dismiss),
    ))
    .into_any_element()
}
