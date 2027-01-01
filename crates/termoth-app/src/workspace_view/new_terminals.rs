//! The shell and folder that terminals opened from now on get.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{Context, ScrollHandle, SharedString};
use termoth_ui::layout::ProjectId;

use super::{WorkspaceView, sanitize_local_cwd};
use crate::chrome::new_terminal_rows::NewTerminalsModel;
use crate::chrome::terminal_font_rows::TerminalControl;
use crate::new_terminals::{
    NewTerminalChoice, NewTerminalCommand, SavedNewTerminals, ShellChoice, ShellOption,
    StartFolder, shell_options, system_shell_name,
};

pub(super) struct NewTerminals {
    pub(super) saved: SavedNewTerminals,
    /// The shells as they were when Settings was opened.
    shells: Rc<[ShellOption]>,
    system_shell: Option<SharedString>,
    scroll: ScrollHandle,
}

impl NewTerminals {
    pub(super) fn new(choice: NewTerminalChoice) -> Self {
        Self {
            saved: SavedNewTerminals::new(choice),
            shells: Rc::from([]),
            system_shell: None,
            scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn model(&self, focus: Option<TerminalControl>) -> NewTerminalsModel {
        let (shell, missing) = self.saved.choice.resolve_shell(&self.shells);
        NewTerminalsModel {
            shells: Rc::clone(&self.shells),
            system_shell: self.system_shell.clone(),
            shell,
            missing,
            folder: self.saved.choice.folder(),
            focus,
            scroll: self.scroll.clone(),
        }
    }

    /// The row the choice is on; `System default` is the first.
    fn selected_index(&self) -> usize {
        let (shell, _) = self.saved.choice.resolve_shell(&self.shells);
        shell
            .and_then(|path| self.shells.iter().position(|listed| listed.path == path))
            .map_or(0, |index| index + 1)
    }
}

impl WorkspaceView {
    pub(super) fn open_new_terminal_rows(&mut self) {
        let rows = &mut self.new_terminals;
        rows.shells = shell_options().into();
        rows.system_shell = system_shell_name();
        rows.scroll = ScrollHandle::new();
        rows.scroll.scroll_to_item(rows.selected_index());
    }

    /// The program of a terminal opened now, looked up again so that a shell removed since it was
    /// chosen is not asked for.
    pub(super) fn shell_for_new_terminal(&self) -> Option<String> {
        let choice = &self.new_terminals.saved.choice;
        match choice.terminal_shell {
            Some(ShellChoice::Path(_)) => choice.resolve_shell(&shell_options()).0,
            Some(ShellChoice::System) | None => None,
        }
    }

    /// Where a new tab or workspace starts. `usual` is the focused terminal's folder, and stands
    /// when the chosen one is not there: `project` is `None` for a workspace still to be made.
    pub(super) fn new_terminal_cwd(&self, usual: PathBuf, project: Option<ProjectId>) -> PathBuf {
        match self.new_terminals.saved.choice.folder() {
            StartFolder::Focused => None,
            StartFolder::Workspace => self
                .workspace
                .projects()
                .iter()
                .find(|candidate| Some(candidate.id) == project)
                .and_then(|project| project.root_path.to_str())
                .and_then(sanitize_local_cwd),
            StartFolder::Home => self.home_dir.as_deref().and_then(sanitize_local_cwd),
        }
        .unwrap_or(usual)
    }

    pub(super) fn run_new_terminal_command(
        &mut self,
        command: NewTerminalCommand,
        cx: &mut Context<Self>,
    ) {
        let unsaved = self.layout_pending();
        let saved = &mut self.new_terminals.saved;
        match command {
            NewTerminalCommand::Shell(shell) => {
                if saved
                    .choice
                    .terminal_shell
                    .as_ref()
                    .unwrap_or(&ShellChoice::System)
                    == &shell
                {
                    return;
                }
                saved.choose(|choice| choice.terminal_shell = Some(shell), unsaved);
            }
            NewTerminalCommand::Folder(folder) => {
                if saved.choice.folder() == folder {
                    return;
                }
                saved.choose(|choice| choice.start_folder = Some(folder), unsaved);
            }
        }
        self.schedule_ui_state_save();
        cx.notify();
    }

    /// `Up`, `Down`, `Home` and `End` on the shell list. Stops at both ends.
    pub(super) fn step_shell(&mut self, key: &str, cx: &mut Context<Self>) {
        let rows = &self.new_terminals;
        let at = rows.selected_index();
        let last = rows.shells.len();
        let next = match key {
            "up" => at.saturating_sub(1),
            "down" => at.saturating_add(1).min(last),
            "home" => 0,
            _ => last,
        };
        let shell = next
            .checked_sub(1)
            .and_then(|index| rows.shells.get(index))
            .map_or(ShellChoice::System, |listed| {
                ShellChoice::Path(listed.path.clone())
            });
        rows.scroll.scroll_to_item(next);
        self.run_new_terminal_command(NewTerminalCommand::Shell(shell), cx);
    }

    /// Arrows, `Home` and `End` on the start folder. Stops at both ends.
    pub(super) fn step_start_folder(&mut self, key: &str, cx: &mut Context<Self>) {
        let folder = self.new_terminals.saved.choice.folder();
        let at = StartFolder::ALL
            .iter()
            .position(|&other| other == folder)
            .unwrap_or(0);
        let last = StartFolder::ALL.len() - 1;
        let next = match key {
            "left" | "up" => at.saturating_sub(1),
            "right" | "down" => at.saturating_add(1).min(last),
            "home" => 0,
            _ => last,
        };
        if let Some(&folder) = StartFolder::ALL.get(next) {
            self.run_new_terminal_command(NewTerminalCommand::Folder(folder), cx);
        }
    }
}
