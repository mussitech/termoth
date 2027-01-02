//! What each row of Settings shows now.

use std::fmt::Display;
use std::path::Path;

use gpui::{App, SharedString};
use termoth_protocol::ApprovalLevel;
use termoth_ui::MONO_FONT_FAMILY;

use super::WorkspaceView;
use super::new_terminals::shown_path;
use super::terminal_font::found_fonts;
use crate::ask_before_closing::AskBeforeClosing;
use crate::chrome::footer::DaemonConnectionState;
use crate::chrome::peer_actions::ForgetAge;
use crate::chrome::settings::registry::Setting;
use crate::chrome::settings::{
    AttentionCommand, RowState, SettingId, SettingOption, SettingsCommand,
};
use crate::chrome::{
    collapse_home_prefix, current_home_dir, format_text_size_shortcut, is_disallowed_ui_char,
};
use crate::daemon_settings::{APPROVAL_WAITS, DaemonSettingsCommand, HISTORY_SIZES};
use crate::new_terminals::{NewTerminalCommand, ShellChoice, StartFolder};
use crate::reduced_motion::MotionChoice;
use crate::state_persist::{Choice, default_ui_state_path};
use crate::system::Permission;
use crate::terminal_font::{FontCommand, MAX_TERMINAL_TEXT_SIZE, MIN_TERMINAL_TEXT_SIZE};

const UNSAVED: &str = "Could not save. Holds in this window; trying again.";
const NOWHERE: &str = "No folder to save to. Lasts until you quit.";
const OLD_DAEMON: &str = "Needs a restart of the daemon, which closes every terminal.";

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

fn wait_label(secs: u16) -> SharedString {
    match secs {
        30 => "30 s".into(),
        _ => format!("{} min", secs / 60).into(),
    }
}

fn only(value: impl Into<SharedString>) -> RowState {
    RowState {
        options: vec![SettingOption::shown(value.into())],
        ..RowState::default()
    }
}

/// The options of a switch or a segmented choice, and which one is in effect.
fn one_of<T: Copy + PartialEq>(
    values: &[T],
    now: T,
    label: impl Fn(T) -> SharedString,
    command: impl Fn(T) -> SettingsCommand,
) -> RowState {
    RowState {
        options: values
            .iter()
            .map(|&value| SettingOption::new(label(value), command(value)))
            .collect(),
        selected: values.iter().position(|&value| value == now),
        ..RowState::default()
    }
}

fn on_off(on: bool, command: impl Fn(bool) -> SettingsCommand) -> RowState {
    one_of(
        &[false, true],
        on,
        |on| if on { "On" } else { "Off" }.into(),
        command,
    )
}

/// A value the daemon applies that was not saved is not in force: say which one is.
fn not_saved<T: Copy + Display>(chosen: Option<T>, now: T, unit: &str) -> Option<SharedString> {
    chosen.map(|chosen| {
        format!("Could not save {chosen} {unit}. Still {now} {unit}; trying again.").into()
    })
}

/// The folder Termoth keeps its files in.
fn state_folder() -> SharedString {
    default_ui_state_path()
        .ok()
        .as_deref()
        .and_then(Path::parent)
        .map_or_else(
            || "Not found".into(),
            |dir| {
                let shown: String =
                    collapse_home_prefix(&dir.to_string_lossy(), current_home_dir().as_deref())
                        .chars()
                        .filter(|&ch| !is_disallowed_ui_char(ch))
                        .collect();
                shown.into()
            },
        )
}

/// A state that depends on the daemon being there.
fn status(daemon: &DaemonConnectionState, value: &'static str) -> RowState {
    RowState {
        healthy: Some(matches!(daemon, DaemonConnectionState::Connected)),
        ..only(value)
    }
}

impl WorkspaceView {
    fn unsaved(&self, choice: Choice) -> Option<SharedString> {
        match &self.ui_state_saver {
            Some(saver) => saver.choice_unsaved(choice).then(|| UNSAVED.into()),
            None => Some(NOWHERE.into()),
        }
    }

    /// The row of `setting`. `Reset` is offered while what it shows is not the default.
    pub(super) fn setting_state(&self, setting: &Setting, cx: &App) -> RowState {
        let shared = self.shared.read(cx);
        let mut state = match setting.id {
            SettingId::StartFolder => self.start_folder_state(),
            SettingId::Shell => self.shell_state(),
            SettingId::UpdateChecks => RowState {
                problem: self
                    .app
                    .model
                    .read(cx)
                    .update_switch()
                    .problem()
                    .map(SharedString::from),
                ..on_off(self.update_checks_enabled(cx), SettingsCommand::Updates)
            },
            SettingId::DaemonConnection => status(
                &shared.daemon_state,
                match shared.daemon_state {
                    DaemonConnectionState::Connected if shared.daemon_embedded => "Embedded",
                    DaemonConnectionState::Connected => "Connected",
                    DaemonConnectionState::Connecting => "Connecting",
                    DaemonConnectionState::Reconnecting => "Reconnecting",
                    DaemonConnectionState::Disconnected => "Disconnected",
                },
            ),
            SettingId::ShellIntegration | SettingId::AgentEnv => status(
                &shared.daemon_state,
                if matches!(shared.daemon_state, DaemonConnectionState::Connected) {
                    "Active"
                } else {
                    "Waiting for daemon"
                },
            ),
            SettingId::Font => self.font_state(cx),
            SettingId::TextSize => self.text_size_state(),
            SettingId::ReducedMotion => self.motion_state(),
            SettingId::History => {
                let model = self.app.model.read(cx);
                let mib = model.daemon_settings().history();
                RowState {
                    note: Some(
                        format!(
                            "About {} lines per new terminal, up to {mib} MB.",
                            history_lines(mib)
                        )
                        .into(),
                    ),
                    ..self.daemon_state_of(
                        one_of(
                            &HISTORY_SIZES,
                            mib,
                            |size| format!("{size} MB").into(),
                            |size| SettingsCommand::Daemon(DaemonSettingsCommand::History(size)),
                        ),
                        not_saved(model.daemon_unsaved().history(), mib, "MB"),
                        cx,
                    )
                }
            }
            SettingId::AskBeforeClosing => RowState {
                problem: self.unsaved(Choice::AskBeforeClosing),
                ..one_of(
                    &AskBeforeClosing::ALL,
                    self.ask_before_closing(),
                    |choice| choice.label().into(),
                    SettingsCommand::AskBeforeClosing,
                )
            },
            SettingId::ApprovalLevel => self.approval_level_state(cx),
            SettingId::PasteWarning => RowState {
                problem: self.unsaved(Choice::PasteWarning),
                ..on_off(self.paste_warning(), SettingsCommand::PasteWarning)
            },
            SettingId::CopyOnSelect => RowState {
                problem: self.unsaved(Choice::CopyOnSelect),
                ..on_off(self.copy_on_select(), SettingsCommand::CopyOnSelect)
            },
            SettingId::ClipboardWrite => RowState {
                problem: self.unsaved(Choice::ClipboardWrite),
                ..on_off(self.clipboard_write(), SettingsCommand::ClipboardWrite)
            },
            SettingId::ApprovalWait => {
                let model = self.app.model.read(cx);
                let now = model.daemon_settings().approval_wait();
                RowState {
                    ..self.daemon_state_of(
                        one_of(&APPROVAL_WAITS, now, wait_label, |secs| {
                            SettingsCommand::Daemon(DaemonSettingsCommand::ApprovalWait(secs))
                        }),
                        model.daemon_unsaved().approval_wait().map(|chosen| {
                            format!(
                                "Could not save {}. Still {}; trying again.",
                                wait_label(chosen),
                                wait_label(now)
                            )
                            .into()
                        }),
                        cx,
                    )
                }
            }
            SettingId::ForgetAge => RowState {
                problem: self.unsaved(Choice::ForgetAge),
                ..one_of(
                    &ForgetAge::ALL,
                    self.win.forget_age.age,
                    |age| age.label().into(),
                    SettingsCommand::ForgetAge,
                )
            },
            SettingId::Notify => self.notify_state(cx),
            SettingId::DataLayout => only(state_folder()),
            SettingId::DataHistory => only("Same folder"),
            SettingId::DataCommands => only("Never stored"),
            SettingId::DataNetwork => only("Update check only"),
        };
        let shown = state
            .selected
            .and_then(|at| state.options.get(at))
            .and_then(|option| option.command.as_ref());
        state.reset = match (&setting.default, setting.id) {
            // The value of a stepper is not a button, and its default is its own command.
            (Some(default), SettingId::TextSize) => {
                (!self.text_size_is_default()).then(|| default.clone())
            }
            // Where the system is not asked, following it is not offered.
            (_, SettingId::ReducedMotion) if self.win.reduced_motion.system.is_none() => {
                let off = SettingsCommand::Attention(AttentionCommand::Motion(MotionChoice::Off));
                (shown != Some(&off)).then_some(off)
            }
            // A saved font that is not installed shows as the default, and is still saved.
            (Some(default), SettingId::Font) if self.win.terminal_font.missing.is_some() => {
                Some(default.clone())
            }
            (Some(default), _) => (shown != Some(default)).then(|| default.clone()),
            (None, _) => None,
        };
        state
    }

    fn start_folder_state(&self) -> RowState {
        RowState {
            problem: self.unsaved(Choice::StartFolder),
            ..one_of(
                &StartFolder::ALL,
                self.win.new_terminals.saved.choice.folder(),
                |folder| folder.label().into(),
                |folder| SettingsCommand::NewTerminal(NewTerminalCommand::Folder(folder)),
            )
        }
    }

    fn shell_state(&self) -> RowState {
        let rows = &self.win.new_terminals;
        let shells = rows.shells.as_deref();
        // Nothing is called missing before it was looked for.
        let (chosen, missing) = shells.map_or((None, None), |shells| {
            rows.saved.choice.resolve_shell(shells)
        });
        let system: SharedString = match &rows.system_shell {
            Some(name) => format!("System default ({name})").into(),
            None => "System default".into(),
        };
        let command = |shell| SettingsCommand::NewTerminal(NewTerminalCommand::Shell(shell));
        let mut options = vec![SettingOption::new(system, command(ShellChoice::System))];
        options.extend(
            shells
                .unwrap_or_default()
                .iter()
                .map(|shell| SettingOption {
                    detail: Some(shown_path(&shell.path)),
                    ..SettingOption::new(
                        shell.name.clone(),
                        command(ShellChoice::Path(shell.path.clone())),
                    )
                }),
        );
        let selected = match (&chosen, &missing) {
            (_, Some(_)) => None,
            (None, None) => Some(0),
            (Some(path), None) => shells
                .unwrap_or_default()
                .iter()
                .position(|shell| &shell.path == path)
                .map(|at| at + 1),
        };
        RowState {
            list_scroll: Some(rows.scroll.clone()),
            warning: missing.map(|path| {
                format!(
                    "{} is not installed. Using System default.",
                    shown_path(&path)
                )
                .into()
            }),
            problem: self.unsaved(Choice::TerminalShell),
            options,
            selected,
            ..RowState::default()
        }
    }

    fn font_state(&self, cx: &App) -> RowState {
        let font = &self.win.terminal_font;
        let installed = found_fonts(cx);
        let default = [SharedString::new_static(MONO_FONT_FAMILY)];
        let families: &[SharedString] = installed.as_deref().unwrap_or(&default);
        let chosen = font.highlight.as_ref().unwrap_or(&font.family);
        RowState {
            options: families
                .iter()
                .map(|family| SettingOption {
                    detail: (family.as_ref() == MONO_FONT_FAMILY).then(|| "Default".into()),
                    own_font: true,
                    ..SettingOption::new(
                        family.clone(),
                        SettingsCommand::Font(FontCommand::Pick(family.clone())),
                    )
                })
                .collect(),
            selected: families.iter().position(|family| family == chosen),
            loading: installed
                .is_none()
                .then(|| "Looking for monospaced fonts…".into()),
            warning: font.missing.as_ref().map(|missing| {
                format!("{missing} is not installed. Using {MONO_FONT_FAMILY}.").into()
            }),
            problem: self.unsaved(Choice::FontFamily),
            list_scroll: Some(font.scroll.clone()),
            ..RowState::default()
        }
    }

    fn text_size_is_default(&self) -> bool {
        self.win.terminal_font.saved.choice.size()
            == crate::terminal_font::DEFAULT_TERMINAL_TEXT_SIZE
    }

    fn text_size_state(&self) -> RowState {
        let size = self.win.terminal_font.saved.choice.size();
        let step = |label: &'static str, command: FontCommand, enabled: bool| SettingOption {
            command: enabled.then_some(SettingsCommand::Font(command)),
            ..SettingOption::shown(label)
        };
        RowState {
            note: Some(
                format!(
                    "In pixels. {} and {} change it anywhere.",
                    format_text_size_shortcut("+"),
                    format_text_size_shortcut("−")
                )
                .into(),
            ),
            options: vec![
                step("−", FontCommand::Smaller, size > MIN_TERMINAL_TEXT_SIZE),
                SettingOption::shown(format!("{size}px")),
                step("+", FontCommand::Bigger, size < MAX_TERMINAL_TEXT_SIZE),
            ],
            selected: Some(1),
            problem: self.unsaved(Choice::FontSize),
            ..RowState::default()
        }
    }

    fn motion_state(&self) -> RowState {
        let system = self.win.reduced_motion.system;
        let shown = MotionChoice::shown(self.win.reduced_motion.saved.choice, system);
        let note = match (shown, system) {
            (MotionChoice::System, Some(true)) => {
                Some("Turns off animations. The system setting is on.")
            }
            (MotionChoice::System, _) => Some("Turns off animations. The system setting is off."),
            _ => None,
        };
        RowState {
            note: note.map(SharedString::from),
            problem: self.unsaved(Choice::ReducedMotion),
            ..one_of(
                MotionChoice::options(system),
                shown,
                |choice| {
                    match choice {
                        MotionChoice::System => "Follow the system",
                        MotionChoice::On => "On",
                        MotionChoice::Off => "Off",
                    }
                    .into()
                },
                |choice| SettingsCommand::Attention(AttentionCommand::Motion(choice)),
            )
        }
    }

    fn notify_state(&self, cx: &App) -> RowState {
        let notifications = &self.shared.read(cx).notifications;
        let refused = match notifications.permission.filter(|_| notifications.on) {
            Some(Permission::Refused) => {
                Some("Refused by macOS. Allow Termoth in System Settings, Notifications.")
            }
            Some(Permission::Unavailable) => {
                Some("Not available in this copy of Termoth, which is not an app bundle.")
            }
            Some(Permission::Allowed) | None => None,
        };
        let problem = if notifications.unsaved {
            Some("Could not save the choice. It holds in this window only.")
        } else if notifications.unreadable {
            Some("Could not read the saved choice. Termoth keeps trying.")
        } else {
            refused
        };
        RowState {
            problem: problem.map(SharedString::from),
            ..on_off(notifications.on, |on| {
                SettingsCommand::Attention(AttentionCommand::Notify(on))
            })
        }
    }

    /// The chosen level, and whether the daemon is on it. Either way one line says so, so that
    /// nothing moves.
    fn approval_level_state(&self, cx: &App) -> RowState {
        let shared = self.shared.read(cx);
        let model = self.app.model.read(cx);
        let chosen = model.approval_level();
        let in_force = shared.daemon.approval_level_in_force();
        let connected = matches!(shared.daemon_state, DaemonConnectionState::Connected);
        let differs: Option<SharedString> = match in_force {
            _ if !connected => {
                Some("Not in force: no daemon is connected. It is sent on connecting.".into())
            }
            Some(level) if level == chosen => None,
            Some(level) => {
                Some(format!("Not in force yet: the daemon is at {}.", level.label()).into())
            }
            None if shared.daemon.daemon_has_no_levels() => Some(
                "Not in force: this daemon is older and has no levels until it is restarted, \
                 which closes every terminal."
                    .into(),
            ),
            None => Some("The daemon has not said which level it is at yet.".into()),
        };
        let problem = if shared.daemon.saves_settings() {
            model.daemon_unsaved().approval_level().map(|unsaved| {
                format!(
                    "Could not save {}. Still {}; trying again.",
                    unsaved.label(),
                    chosen.label()
                )
                .into()
            })
        } else {
            Some(format!("No folder to save to. Stays at {}.", chosen.label()).into())
        };
        let options = ApprovalLevel::ALL
            .into_iter()
            .map(|level| SettingOption {
                detail: Some(level.summary().into()),
                ..SettingOption::new(level.label(), SettingsCommand::ApprovalLevel(level))
            })
            .collect();
        RowState {
            options,
            selected: ApprovalLevel::ALL.iter().position(|&level| level == chosen),
            highlighted: self.win.settings.option_cursor,
            info: differs
                .is_none()
                .then(|| "In force. Requests already waiting stay waiting.".into()),
            warning: differs,
            problem,
            ..RowState::default()
        }
    }

    /// Adds what a setting the daemon applies has to say.
    fn daemon_state_of(
        &self,
        state: RowState,
        unsaved: Option<SharedString>,
        cx: &App,
    ) -> RowState {
        let shared = self.shared.read(cx);
        let nowhere = (!shared.daemon.saves_settings()).then(|| NOWHERE.into());
        RowState {
            problem: unsaved.or(nowhere),
            warning: (shared.daemon.daemon_takes_settings() == Some(false))
                .then(|| OLD_DAEMON.into()),
            ..state
        }
    }
}
