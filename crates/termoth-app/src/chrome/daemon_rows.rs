//! The rows of Settings' `SESSIONS`: what the daemon applies.

use gpui::{Div, ParentElement, SharedString, Styled, div, px};
use termoth_ui::TermothTheme;

use crate::chrome::UiCallback;
use crate::chrome::segmented::segmented_choices;
use crate::chrome::settings_sheet::settings_row_with_overlay;
use crate::chrome::terminal_font_rows::TerminalControl;
use crate::daemon_settings::{APPROVAL_WAITS, DaemonSettingsCommand, HISTORY_SIZES};

/// The rows whose last choice could not be saved.
#[derive(Debug, Clone, Copy, Default)]
pub struct DaemonUnsaved {
    history: bool,
    approval_wait: bool,
}

impl DaemonUnsaved {
    pub fn set(&mut self, command: DaemonSettingsCommand, unsaved: bool) {
        match command {
            DaemonSettingsCommand::History(_) => self.history = unsaved,
            DaemonSettingsCommand::ApprovalWait(_) => self.approval_wait = unsaved,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DaemonRowsModel {
    pub history_mib: u16,
    pub approval_wait_secs: u16,
    /// `None` while no daemon has said.
    pub daemon_takes: Option<bool>,
    pub unsaved: DaemonUnsaved,
    pub focus: Option<TerminalControl>,
}

const OLD_DAEMON: &str = "Needs a restart of the daemon, which closes every terminal.";
const UNSAVED: &str = "Could not save the choice.";

fn history_lines(mib: u16) -> &'static str {
    // Measured with libghostty-vt at 80 columns.
    match mib {
        8 => "11,000",
        16 => "23,000",
        64 => "96,000",
        128 => "190,000",
        _ => "47,000",
    }
}

/// One segment: what it reads, whether it is the choice, and what it asks for.
type Choice = (SharedString, bool, DaemonSettingsCommand);

const WAIT_NOTE: &str = "For hooks with no --timeout-ms. An agent's own time limit for hooks can end it \
     sooner. Antigravity waits 25 s at most.";

fn wait_label(secs: u16) -> SharedString {
    match secs {
        30 => "30 s".into(),
        _ => format!("{} min", secs / 60).into(),
    }
}

/// A row with its choices on a line of their own, so that the note never moves them.
fn choice_row(
    theme: &TermothTheme,
    model: &DaemonRowsModel,
    (title, id): (&'static str, &'static str),
    note: SharedString,
    (control, unsaved): (TerminalControl, bool),
    choices: impl IntoIterator<Item = Choice>,
    on_command: &UiCallback<DaemonSettingsCommand>,
) -> Div {
    // Both go over the note, which keeps its lines, so that the row never changes height.
    let over = if unsaved {
        Some((UNSAVED.into(), theme.colors.erro))
    } else {
        (model.daemon_takes == Some(false)).then(|| (OLD_DAEMON.into(), theme.colors.cursor))
    };
    let track = segmented_choices(theme, model.focus == Some(control), id, choices, on_command);
    div()
        .w_full()
        .flex()
        .flex_col()
        .child(settings_row_with_overlay(
            theme,
            title,
            Some((note, theme.colors.apagado)),
            over,
        ))
        .child(div().flex().px(px(12.0)).pb(px(10.0)).child(track))
}

pub(crate) fn daemon_rows(
    theme: &TermothTheme,
    model: &DaemonRowsModel,
    on_command: &UiCallback<DaemonSettingsCommand>,
) -> Vec<Div> {
    let mib = model.history_mib;
    let wait = model.approval_wait_secs;
    let history = choice_row(
        theme,
        model,
        ("History of each terminal", "settings-history"),
        format!(
            "About {} lines at 80 columns, up to {mib} MB of memory. For new terminals.",
            history_lines(mib)
        )
        .into(),
        (TerminalControl::History, model.unsaved.history),
        HISTORY_SIZES.map(|size| {
            (
                format!("{size} MB").into(),
                size == mib,
                DaemonSettingsCommand::History(size),
            )
        }),
        on_command,
    );
    let approvals = choice_row(
        theme,
        model,
        ("Approvals wait for an answer", "settings-approval-wait"),
        WAIT_NOTE.into(),
        (TerminalControl::ApprovalWait, model.unsaved.approval_wait),
        APPROVAL_WAITS.map(|secs| {
            (
                wait_label(secs),
                secs == wait,
                DaemonSettingsCommand::ApprovalWait(secs),
            )
        }),
        on_command,
    );
    vec![history, approvals]
}
