//! The shell and folder of new terminals: what is saved, and which shells may be chosen.

use std::sync::mpsc::sync_channel;
use std::time::Duration;

use gpui::SharedString;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use termoth_pty::{default_shell, listed_shells};

const SYSTEM_SHELL: &str = "system";
const MAX_SHELL_CHARS: usize = 1024;
/// How long a look at the machine may hold the window before a new terminal goes on without it.
const LOOK_LIMIT: Duration = Duration::from_millis(200);

/// `find` on a thread of its own, `None` when it has not answered within [`LOOK_LIMIT`]: a stalled
/// network folder then costs that thread, not the window.
pub fn look<T: Send + 'static>(find: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (answer, answered) = sync_channel(1);
    std::thread::Builder::new()
        .name("termoth-new-terminal".to_owned())
        .spawn(move || {
            // Nobody listens any more after the limit.
            let _ = answer.send(find());
        })
        .ok()?;
    answered.recv_timeout(LOOK_LIMIT).ok()
}

/// The chosen shell: saved as `system`, or as the path of a listed one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellChoice {
    System,
    Path(String),
}

impl Serialize for ShellChoice {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::System => SYSTEM_SHELL,
            Self::Path(path) => path,
        })
    }
}

/// Where a new tab or workspace starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartFolder {
    /// The folder of the terminal in focus, else the workspace's.
    #[default]
    Focused,
    Workspace,
    Home,
}

impl StartFolder {
    pub const ALL: [Self; 3] = [Self::Focused, Self::Workspace, Self::Home];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Focused => "Focused terminal",
            Self::Workspace => "Workspace",
            Self::Home => "Home",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewTerminalCommand {
    Shell(ShellChoice),
    Folder(StartFolder),
}

/// A shell that may be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOption {
    pub name: SharedString,
    pub path: String,
    /// The other paths the same shell goes by.
    pub also: Vec<String>,
}

/// The shells on this machine now. Looks at files only, so keep it off the UI thread.
#[must_use]
pub fn shell_options() -> Vec<ShellOption> {
    listed_shells()
        .into_iter()
        .filter_map(|shell| {
            Some(ShellOption {
                name: shell.name.into(),
                path: shell.path.into_os_string().into_string().ok()?,
                also: shell
                    .also
                    .into_iter()
                    .filter_map(|path| path.into_os_string().into_string().ok())
                    .collect(),
            })
        })
        .collect()
}

/// What `System default` runs, as the list names shells.
#[must_use]
pub fn system_shell_name() -> Option<SharedString> {
    let shell = default_shell()?;
    if cfg!(windows) {
        return Some(shell.name.into());
    }
    Some(shell.path.file_name()?.to_str()?.to_owned().into())
}

/// The person's choice as saved with the layout; each part is absent until they make it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NewTerminalChoice {
    #[serde(
        default,
        deserialize_with = "shell_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub terminal_shell: Option<ShellChoice>,
    #[serde(
        default,
        deserialize_with = "folder_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub start_folder: Option<StartFolder>,
}

impl NewTerminalChoice {
    #[must_use]
    pub fn folder(&self) -> StartFolder {
        self.start_folder.unwrap_or_default()
    }

    /// The program to ask for, `None` for the system's, and the chosen one when it is not in
    /// `listed`: only a listed program is ever asked for.
    #[must_use]
    pub fn resolve_shell(&self, listed: &[ShellOption]) -> (Option<String>, Option<SharedString>) {
        match &self.terminal_shell {
            None | Some(ShellChoice::System) => (None, None),
            Some(ShellChoice::Path(path)) => listed
                .iter()
                .find(|shell| shell.path == *path || shell.also.contains(path))
                .map_or_else(
                    || (None, Some(path.clone().into())),
                    |shell| (Some(shell.path.clone()), None),
                ),
        }
    }
}

fn shell_or_none<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ShellChoice>, D::Error> {
    Ok(serde_json::Value::deserialize(deserializer)?
        .as_str()
        .filter(|value| {
            !value.trim().is_empty()
                && value.chars().count() <= MAX_SHELL_CHARS
                && !value.chars().any(char::is_control)
        })
        .map(|value| match value {
            SYSTEM_SHELL => ShellChoice::System,
            path => ShellChoice::Path(path.to_owned()),
        }))
}

fn folder_or_none<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<StartFolder>, D::Error> {
    Ok(StartFolder::deserialize(serde_json::Value::deserialize(deserializer)?).ok())
}

/// The choice of one window. A layout without a value never clears one.
#[derive(Debug, Default)]
pub struct SavedNewTerminals {
    pub choice: NewTerminalChoice,
    keep_over_load: bool,
}

impl SavedNewTerminals {
    #[must_use]
    pub fn new(choice: NewTerminalChoice) -> Self {
        Self {
            choice,
            keep_over_load: false,
        }
    }

    /// `unsaved` makes the next [`Self::load`] keep this window's choice.
    pub fn choose(&mut self, change: impl FnOnce(&mut NewTerminalChoice), unsaved: bool) {
        change(&mut self.choice);
        self.keep_over_load |= unsaved;
    }

    /// Takes the choice of a loaded layout.
    pub fn load(&mut self, stored: &NewTerminalChoice) -> NewTerminalChoice {
        if !std::mem::take(&mut self.keep_over_load) {
            if stored.terminal_shell.is_some() {
                self.choice
                    .terminal_shell
                    .clone_from(&stored.terminal_shell);
            }
            self.choice.start_folder = stored.start_folder.or(self.choice.start_folder);
        }
        self.choice.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_persist::PersistedUiState;

    #[test]
    fn saved_new_terminal_choice_falls_back_when_missing_wrong_or_uninstalled()
    -> serde_json::Result<()> {
        let read = |json: &str| {
            serde_json::from_str::<PersistedUiState>(json).map(|state| state.new_terminals)
        };

        assert_eq!(read("{}")?, NewTerminalChoice::default());
        for wrong in [
            r#"{"terminal_shell":"","start_folder":"elsewhere"}"#,
            r#"{"terminal_shell":7,"start_folder":null}"#,
        ] {
            assert_eq!(read(wrong)?, NewTerminalChoice::default(), "{wrong}");
        }

        let saved = read(r#"{"terminal_shell":"/gone/fish","start_folder":"home"}"#)?;
        assert_eq!(saved.folder(), StartFolder::Home);
        let (program, missing) = saved.resolve_shell(&[]);
        assert_eq!(program, None);
        assert_eq!(missing.as_deref(), Some("/gone/fish"));
        Ok(())
    }
}
