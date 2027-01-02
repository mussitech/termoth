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
    pub name: SharedString,
    /// What is said about the session, after its name.
    pub detail: SharedString,
    /// The detail says why, or warns: it gives way last instead of first.
    pub detail_matters: bool,
    pub badge: SessionBadgeKind,
    pub button: ResumeButton,
    /// Two or more can be resumed and this is the first of them.
    pub resume_all: bool,
}

/// Logical pixels one character of the header's `12px` label takes, rounded up.
const CHAR_WIDTH: f32 = 6.6;
/// Padding, tool glyph and its gap.
const ALWAYS_SHOWN_WIDTH: f32 = 16.0 + 18.0 + 6.0;
pub(crate) const GRIP_WIDTH: f32 = 16.0;
/// One split or zoom button and the gap before it.
const CONTROL_WIDTH: f32 = 25.0;
/// The close button and the gap before the buttons.
pub(crate) const CLOSE_WIDTH: f32 = 28.0;
/// The `×` that stops the offer, and its gap.
const DISMISS_WIDTH: f32 = 29.0;
/// Under this a name says nothing. The detail gives way before it.
const MIN_NAME_WIDTH: f32 = 48.0;

/// What a header of a split pane shows besides its close button, which always stays. As the
/// pane narrows they give way in order: split down, split right, zoom, the grip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaneControls {
    pub grip: bool,
    pub zoom: bool,
    pub split_right: bool,
    pub split_down: bool,
}

impl PaneControls {
    /// For the width `spare` once the text and the close button have their room.
    #[must_use]
    pub fn fit(spare: f32) -> Self {
        let grip = spare >= GRIP_WIDTH;
        let buttons = |count: f32| spare >= GRIP_WIDTH + count * CONTROL_WIDTH;
        Self {
            grip,
            zoom: buttons(1.0),
            split_right: buttons(2.0),
            split_down: buttons(3.0),
        }
    }

    /// What they take of the header.
    #[must_use]
    pub fn width(self) -> f32 {
        let buttons = [self.zoom, self.split_right, self.split_down];
        let count = buttons.into_iter().filter(|shown| *shown).count() as f32;
        count * CONTROL_WIDTH + if self.grip { GRIP_WIDTH } else { 0.0 }
    }
}

/// What a [`ResumeHeader`] shows in the width it has. The tooltip always has the whole line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResumeFit {
    pub controls: PaneControls,
    detail: bool,
    resume_all: bool,
    dismiss: bool,
    /// The least width of the name.
    name_min: f32,
}

fn text_width(text: &str) -> f32 {
    text.chars().count() as f32 * CHAR_WIDTH
}

fn button_width(label: &str) -> f32 {
    text_width(label) + 16.0 + 6.0
}

impl ResumeHeader {
    fn resume_label(&self) -> Option<&'static str> {
        match self.button {
            ResumeButton::None => None,
            ResumeButton::Resume | ResumeButton::Offline => Some("Resume"),
            ResumeButton::Resuming => Some("Resuming…"),
            ResumeButton::GoThere => Some("Go to it"),
        }
    }

    /// What fits in a header `width` wide. What gives way, in order: the split controls, a detail
    /// that only words the offer, `Resume all` (also in the palette), the end of the name, and,
    /// in a split too narrow even for that, the `×` of the offer and then the name.
    /// `lone` is a terminal without split controls.
    #[must_use]
    pub fn fit(&self, width: f32, lone: bool) -> ResumeFit {
        let base = width
            - ALWAYS_SHOWN_WIDTH
            - DISMISS_WIDTH
            - if lone { 0.0 } else { CLOSE_WIDTH }
            - self.resume_label().map_or(0.0, button_width);
        let grip = !lone && base - GRIP_WIDTH >= MIN_NAME_WIDTH;
        let room = base - if grip { GRIP_WIDTH } else { 0.0 };
        let name = text_width(&self.name);
        let detail = text_width(&self.detail) + 6.0;
        let all = if self.resume_all {
            button_width(RESUME_ALL)
        } else {
            0.0
        };
        let whole = name + detail + all;
        let show_detail = self.detail_matters || room >= whole;
        let controls = if grip {
            PaneControls::fit(room - whole + GRIP_WIDTH)
        } else {
            PaneControls::default()
        };
        // The close button of a split stays, so the offer's own gives way to it.
        let dismiss = lone || base >= 0.0;
        let name_room = room + if dismiss { 0.0 } else { DISMISS_WIDTH };
        ResumeFit {
            controls,
            detail: show_detail,
            resume_all: self.resume_all
                && room >= name + all + if show_detail { detail } else { 0.0 },
            dismiss,
            name_min: name.min(MIN_NAME_WIDTH).min(name_room.max(0.0)),
        }
    }
}

const RESUME_ALL: &str = "Resume all";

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
    fit: ResumeFit,
    actions: &ResumeActions,
    is_focused: bool,
) -> AnyElement {
    let (label_font, _, _) = ui_label_font(theme);
    let id = pane_id.0;
    let whole = SharedString::from(format!("{} {}", header.name, header.detail));
    let mut row = div()
        .flex_1()
        .min_w(px(0.0))
        .h(px(20.0))
        .overflow_hidden()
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
                .flex()
                .flex_row()
                .gap(px(4.0))
                .text_color(if is_focused {
                    theme.colors.papel
                } else {
                    theme.colors.apagado
                })
                .tooltip(text_tooltip(theme, vec![whole]))
                .child(
                    // Down to its least width, the name gives way before a detail beside it.
                    div()
                        .min_w(px(fit.name_min))
                        .flex_shrink(100.0)
                        .truncate()
                        .child(header.name.clone()),
                )
                .children(
                    fit.detail
                        .then(|| div().min_w(px(0.0)).truncate().child(header.detail.clone())),
                ),
        );
    if let Some(label) = header.resume_label() {
        let action = matches!(header.button, ResumeButton::Resume | ResumeButton::GoThere)
            .then_some(&actions.on_resume);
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
    if fit.resume_all {
        row = row.child(button(
            theme,
            format!("resume-all-{id}"),
            RESUME_ALL,
            "Open every remembered session, one after another",
            pane_id,
            Some(&actions.on_resume_all),
        ));
    }
    row.children(fit.dismiss.then(|| {
        button(
            theme,
            format!("resume-dismiss-{id}"),
            "×",
            "Stop offering this session",
            pane_id,
            Some(&actions.on_dismiss),
        )
    }))
    .into_any_element()
}
