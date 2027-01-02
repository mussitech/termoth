//! The rows of Settings' `General` for how Termoth gets the person's attention.

use gpui::{
    Div, InteractiveElement, ParentElement, ScrollHandle, SharedString, StatefulInteractiveElement,
    Styled, div,
};
use termoth_ui::TermothTheme;

use crate::chrome::UiCallback;
use crate::chrome::segmented::segmented_choices;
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
    let track = segmented_choices(
        theme,
        model.focus == Some(AttentionControl::Notify),
        "settings-notify",
        [(false, "Off"), (true, "On")].map(|(on, label)| {
            (
                label.into(),
                on == model.notify,
                AttentionCommand::Notify(on),
            )
        }),
        on_command,
    );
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
    let choices = MotionChoice::options(model.system_motion)
        .iter()
        .map(|&option| {
            let label = match option {
                MotionChoice::System => "System",
                MotionChoice::On => "On",
                MotionChoice::Off => "Off",
            };
            let command = AttentionCommand::Motion(option);
            (label.into(), option == shown, command)
        });
    let track = segmented_choices(
        theme,
        model.focus == Some(AttentionControl::Motion),
        "settings-motion",
        choices,
        on_command,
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
