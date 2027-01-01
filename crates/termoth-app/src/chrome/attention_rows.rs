//! The rows of Settings' `General` for how Termoth gets the person's attention.

use std::rc::Rc;

use gpui::{
    Div, InteractiveElement, MouseButton, ParentElement, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, div,
};
use termoth_ui::TermothTheme;

use crate::chrome::UiCallback;
use crate::chrome::segmented::{segment, segmented_track};
use crate::chrome::settings_sheet::{settings_row, settings_row_with_problem};
use crate::reduced_motion::MotionChoice;
use crate::system::Permission;

/// The control of these rows that the keyboard is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionControl {
    Notify,
    Motion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionCommand {
    Notify(bool),
    Motion(MotionChoice),
}

#[derive(Debug, Clone)]
pub struct AttentionModel {
    pub notify: bool,
    /// The choice holds in this window but could not be saved.
    pub unsaved: bool,
    /// The saved choice is there and could not be read.
    pub unreadable: bool,
    /// `None` until the system was asked.
    pub permission: Option<Permission>,
    pub focus: Option<AttentionControl>,
    /// Measures where the row is, to bring it into view.
    pub notify_row: ScrollHandle,
    pub motion: Option<MotionChoice>,
    /// The system's Reduced Motion, where it is read.
    pub system_motion: Option<bool>,
    pub motion_row: ScrollHandle,
}

fn choice(
    theme: &TermothTheme,
    id: &'static str,
    label: &'static str,
    active: bool,
    command: AttentionCommand,
    on_command: &UiCallback<AttentionCommand>,
) -> impl gpui::IntoElement {
    let on_command = Rc::clone(on_command);
    segment(theme, SharedString::from(id), label, active)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_command(command, window, cx);
        })
}

pub(crate) fn notify_row(
    theme: &TermothTheme,
    model: &AttentionModel,
    on_command: &UiCallback<AttentionCommand>,
) -> Div {
    let refused = match model.permission.filter(|_| model.notify) {
        Some(Permission::Refused) => Some(
            "macOS refuses notifications from Termoth. Allow them in System Settings, \
             Notifications.",
        ),
        Some(Permission::Unavailable) => {
            Some("Not available in this copy of Termoth, which is not an app bundle.")
        }
        Some(Permission::Allowed) | None => None,
    };
    let problem = if model.unsaved {
        Some("Could not save the choice. It holds in this window only.")
    } else if model.unreadable {
        Some("Could not read the saved choice. Termoth keeps trying.")
    } else {
        refused
    };
    let track = segmented_track(theme, model.focus == Some(AttentionControl::Notify))
        .child(choice(
            theme,
            "settings-notify-off",
            "Off",
            !model.notify,
            AttentionCommand::Notify(false),
            on_command,
        ))
        .child(choice(
            theme,
            "settings-notify-on",
            "On",
            model.notify,
            AttentionCommand::Notify(true),
            on_command,
        ));
    let row = settings_row_with_problem(
        theme,
        "Notify when an agent needs you",
        Some((
            "While Termoth is not in front. Names the agent and the workspace only.".into(),
            theme.colors.apagado,
        )),
        problem.map(SharedString::from),
    )
    .child(track);
    div().w_full().child(
        div()
            .id("settings-notify-row")
            .track_scroll(&model.notify_row)
            .w_full()
            .child(row),
    )
}

pub(crate) fn motion_row(
    theme: &TermothTheme,
    model: &AttentionModel,
    on_command: &UiCallback<AttentionCommand>,
) -> Div {
    let shown = MotionChoice::shown(model.motion, model.system_motion);
    let note = match (shown, model.system_motion) {
        (MotionChoice::System, Some(true)) => "Follows the system, where it is on.",
        (MotionChoice::System, _) => "Follows the system, where it is off.",
        (_, Some(_)) => "Chosen here, whatever the system says.",
        (_, None) => "Disables smooth transitions and spring drawer motion.",
    };
    let track = MotionChoice::options(model.system_motion).iter().fold(
        segmented_track(theme, model.focus == Some(AttentionControl::Motion)),
        |track, &option| {
            let (id, label) = match option {
                MotionChoice::System => ("settings-motion-system", "System"),
                MotionChoice::On => ("settings-motion-on", "On"),
                MotionChoice::Off => ("settings-motion-off", "Off"),
            };
            track.child(choice(
                theme,
                id,
                label,
                option == shown,
                AttentionCommand::Motion(option),
                on_command,
            ))
        },
    );
    let row = settings_row(
        theme,
        "Reduced Motion",
        Some((note.into(), theme.colors.apagado)),
    )
    .child(track);
    div().w_full().child(
        div()
            .id("settings-motion-row")
            .track_scroll(&model.motion_row)
            .w_full()
            .child(row),
    )
}
