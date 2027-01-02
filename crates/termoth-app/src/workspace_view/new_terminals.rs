//! The shell and folder that terminals opened from now on get.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{Context, ScrollHandle, SharedString, WeakEntity};
use termoth_protocol::{PaneId, PaneStatus};
use termoth_pty::process_cwd;
use termoth_ui::layout::ProjectId;

use super::{WorkspaceView, sanitize_local_cwd};
use crate::chrome::is_disallowed_ui_char;
use crate::chrome::new_terminal_rows::NewTerminalsModel;
use crate::chrome::terminal_font_rows::TerminalControl;
use crate::new_terminals::{
    NewTerminalChoice, NewTerminalCommand, SavedNewTerminals, ShellChoice, ShellOption,
    StartFolder, look, shell_options, system_shell_name,
};
use crate::state_persist::Choice;

const MAX_MISSING_CHARS: usize = 80;

/// A saved path as the sheet may show it: it comes from a file.
fn shown_path(path: &str) -> SharedString {
    let mut chars = path.chars().filter(|&ch| !is_disallowed_ui_char(ch));
    let mut shown: String = chars.by_ref().take(MAX_MISSING_CHARS).collect();
    if chars.next().is_some() {
        shown.push('…');
    }
    shown.into()
}

/// Where `key` takes the choice in `options`: arrows step, `Home` and `End` go to the ends.
pub(super) fn stepped<T: Copy + PartialEq>(options: &[T], now: T, key: &str) -> Option<T> {
    let at = options.iter().position(|&other| other == now).unwrap_or(0);
    let last = options.len().saturating_sub(1);
    let next = match key {
        "left" | "up" => at.saturating_sub(1),
        "right" | "down" => at.saturating_add(1).min(last),
        "home" => 0,
        _ => last,
    };
    options.get(next).copied()
}

pub(super) struct NewTerminals {
    pub(super) saved: SavedNewTerminals,
    /// The shells as last found, `None` until the first answer.
    shells: Option<Rc<[ShellOption]>>,
    searching: bool,
    system_shell: Option<SharedString>,
    scroll: ScrollHandle,
    pub(super) row: ScrollHandle,
}

impl NewTerminals {
    pub(super) fn new(choice: NewTerminalChoice) -> Self {
        Self {
            saved: SavedNewTerminals::new(choice),
            shells: None,
            searching: false,
            system_shell: None,
            scroll: ScrollHandle::new(),
            row: ScrollHandle::new(),
        }
    }

    pub(super) fn model(&self, focus: Option<TerminalControl>) -> NewTerminalsModel {
        // Nothing is called missing before it was looked for.
        let (shell, missing) = self.shells.as_deref().map_or((None, None), |shells| {
            self.saved.choice.resolve_shell(shells)
        });
        NewTerminalsModel {
            shells: self.shells.clone().unwrap_or_else(|| Rc::from([])),
            system_shell: self.system_shell.clone(),
            shell,
            missing: missing.map(|path| shown_path(&path)),
            folder: self.saved.choice.folder(),
            focus,
            scroll: self.scroll.clone(),
            row: self.row.clone(),
        }
    }

    /// The row the choice is on; `System default` is the first.
    fn selected_index(&self) -> usize {
        let shells = self.shells.as_deref().unwrap_or_default();
        let (shell, _) = self.saved.choice.resolve_shell(shells);
        shell
            .and_then(|path| shells.iter().position(|listed| listed.path == path))
            .map_or(0, |index| index + 1)
    }
}

impl WorkspaceView {
    pub(super) fn open_new_terminal_rows(&mut self, cx: &mut Context<Self>) {
        let rows = &mut self.new_terminals;
        rows.scroll = ScrollHandle::new();
        rows.scroll.scroll_to_item(rows.selected_index());
        self.find_shells(cx);
    }

    /// Looks for the shells off the UI thread and keeps what it finds.
    pub(super) fn find_shells(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.new_terminals.searching, true) {
            return;
        }
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let (shells, system_shell) = cx
                .background_executor()
                .spawn(async { (shell_options(), system_shell_name()) })
                .await;
            let _ = this.update(cx, |view, cx| {
                let rows = &mut view.new_terminals;
                rows.searching = false;
                let first = rows.shells.is_none();
                rows.shells = Some(shells.into());
                rows.system_shell = system_shell;
                if first {
                    rows.scroll.scroll_to_item(rows.selected_index());
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The program of a terminal opened now, looked up again so that a shell removed since it was
    /// chosen is not asked for. When that takes too long the shells last found count, and before
    /// any were found, the system's default.
    pub(super) fn shell_for_new_terminal(&self) -> Option<String> {
        let choice = &self.new_terminals.saved.choice;
        let Some(ShellChoice::Path(_)) = choice.terminal_shell else {
            return None;
        };
        match look(shell_options) {
            Some(now) => choice.resolve_shell(&now).0,
            None => {
                choice
                    .resolve_shell(self.new_terminals.shells.as_deref()?)
                    .0
            }
        }
    }

    /// The folder `pane`'s shell is in, when the terminal never told of a move and is no longer
    /// where it says: some shells report no folder at all.
    fn unreported_folder(&self, pane: PaneId) -> Option<PathBuf> {
        let entry = self.panes.get(&pane).filter(|entry| {
            !entry.told_cwd && !matches!(entry.status, PaneStatus::Exited { .. })
        })?;
        let pid = self
            .pane_pids
            .1
            .iter()
            .find(|info| info.pane_id == pane)?
            .shell_pid?;
        let told = entry.cwd.clone();
        let found = look(move || {
            let now = process_cwd(pid)?;
            // The same folder keeps the terminal's spelling of it, links and all.
            let same =
                told.is_some_and(|told| std::fs::canonicalize(told).is_ok_and(|told| told == now));
            (!same).then_some(now)
        })??;
        found.to_str().and_then(sanitize_local_cwd)
    }

    /// Where a new tab or workspace starts. `usual` is the folder of `from`, the terminal in
    /// focus, as it last told it, and stands when the chosen one is not there. `project` is `None`
    /// for a workspace still to be made.
    pub(super) fn new_terminal_cwd(
        &self,
        usual: PathBuf,
        from: Option<PaneId>,
        project: Option<ProjectId>,
    ) -> PathBuf {
        let chosen = match self.new_terminals.saved.choice.folder() {
            StartFolder::Focused => None,
            StartFolder::Workspace => self
                .workspace
                .projects()
                .iter()
                .find(|candidate| Some(candidate.id) == project)
                .and_then(|project| project.root_path.to_str())
                .and_then(sanitize_local_cwd),
            StartFolder::Home => self.home_dir.as_deref().and_then(sanitize_local_cwd),
        };
        if let Some(chosen) = chosen {
            let folder = chosen.clone();
            if look(move || folder.is_dir()) == Some(true) {
                return chosen;
            }
        }
        from.and_then(|pane| self.unreported_folder(pane))
            .unwrap_or(usual)
    }

    pub(super) fn run_new_terminal_command(
        &mut self,
        command: NewTerminalCommand,
        cx: &mut Context<Self>,
    ) {
        match command {
            NewTerminalCommand::Shell(shell) => {
                if self
                    .new_terminals
                    .saved
                    .choice
                    .terminal_shell
                    .as_ref()
                    .unwrap_or(&ShellChoice::System)
                    == &shell
                {
                    return;
                }
                let unsaved = self.save_choice(Choice::TerminalShell, &shell);
                self.new_terminals
                    .saved
                    .choose(|choice| choice.terminal_shell = Some(shell), unsaved);
            }
            NewTerminalCommand::Folder(folder) => {
                if self.new_terminals.saved.choice.folder() == folder {
                    return;
                }
                let unsaved = self.save_choice(Choice::StartFolder, &folder);
                self.new_terminals
                    .saved
                    .choose(|choice| choice.start_folder = Some(folder), unsaved);
            }
        }
        cx.notify();
    }

    /// `Up`, `Down`, `Home` and `End` on the shell list. Stops at both ends.
    pub(super) fn step_shell(&mut self, key: &str, cx: &mut Context<Self>) {
        let rows = &self.new_terminals;
        // Without the list an arrow would only drop the saved choice.
        let Some(shells) = rows.shells.as_deref() else {
            return;
        };
        let at = rows.selected_index();
        let last = shells.len();
        let next = match key {
            "up" => at.saturating_sub(1),
            "down" => at.saturating_add(1).min(last),
            "home" => 0,
            _ => last,
        };
        let shell = next
            .checked_sub(1)
            .and_then(|index| shells.get(index))
            .map_or(ShellChoice::System, |listed| {
                ShellChoice::Path(listed.path.clone())
            });
        rows.scroll.scroll_to_item(next);
        self.run_new_terminal_command(NewTerminalCommand::Shell(shell), cx);
    }

    /// Arrows, `Home` and `End` on the start folder. Stops at both ends.
    pub(super) fn step_start_folder(&mut self, key: &str, cx: &mut Context<Self>) {
        let now = self.new_terminals.saved.choice.folder();
        if let Some(folder) = stepped(&StartFolder::ALL, now, key) {
            self.run_new_terminal_command(NewTerminalCommand::Folder(folder), cx);
        }
    }
}
