//! The tab keys every terminal has: `Ctrl+Tab` steps through the tabs of the workspace, and the
//! ninth number key goes to the last one.

use gpui::{Context, Modifiers, Window};

use super::{SurfaceMode, WorkspaceView};
use crate::chrome::palette::PaletteCommand;

/// The number key that means the last tab, however many there are.
const LAST_TAB_KEY: usize = 9;

impl WorkspaceView {
    /// `Cmd+1..9` (`Ctrl+Shift` elsewhere).
    pub(super) fn action_tab_number(
        &mut self,
        number: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = match self.win.workspace.active_project() {
            Some(project) if number == LAST_TAB_KEY => project.tabs.len(),
            _ => number,
        };
        self.action_select_tab_index(index, window, cx);
    }

    /// `Ctrl+Tab` and `Ctrl+Shift+Tab`, on every system. `false` for any other key.
    pub(super) fn handle_tab_step_key(
        &mut self,
        mods: &Modifiers,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if key != "tab" || !mods.control || mods.platform || mods.alt {
            return false;
        }
        self.action_step_tab(mods.shift, window, cx);
        true
    }

    /// The palette's rows for what the keys also do.
    pub(super) fn action_palette_text_or_tab(
        &mut self,
        command: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shows_terminal = !matches!(
            self.shared.control_plane.surface_mode,
            SurfaceMode::AgentView
        );
        match command {
            PaletteCommand::SelectAll if shows_terminal => self.action_select_all(cx),
            PaletteCommand::ClearTerminal if shows_terminal => self.action_clear(cx),
            PaletteCommand::NextTab => self.action_step_tab(false, window, cx),
            PaletteCommand::PreviousTab => self.action_step_tab(true, window, cx),
            PaletteCommand::LastTab => self.action_tab_number(LAST_TAB_KEY, window, cx),
            _ => {}
        }
    }

    fn action_step_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.win.workspace.active_project() else {
            return;
        };
        let count = project.tabs.len();
        if let Some(current) = project
            .tabs
            .iter()
            .position(|tab| tab.id == project.active_tab)
        {
            let step = if back { count - 1 } else { 1 };
            self.action_select_tab_index((current + step) % count + 1, window, cx);
        }
    }
}
