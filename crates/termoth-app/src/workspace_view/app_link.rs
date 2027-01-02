//! The view's side of [`crate::app_model`], and what takes an id from it.

use std::path::{Path, PathBuf};

use gpui::{App, Context, Entity, Window};
use termoth_protocol::PaneId;
use termoth_ui::layout::{LayoutError, ProjectId, TabId};

use super::{JumpTrigger, WorkspaceView};
use crate::app_model::{
    AppLink, AppModel, ChoiceFields, Choices, ModelEvent, ShowsChoices, WindowKey,
};

impl ShowsChoices for WorkspaceView {
    fn link(&mut self) -> &mut AppLink {
        &mut self.app
    }

    fn choice_fields(&mut self, cx: &App) -> ChoiceFields<'_> {
        ChoiceFields {
            panels: &mut self.win.panels,
            forget_age: &mut self.win.forget_age.age,
            reduced_motion: &mut self.win.reduced_motion.saved.choice,
            system_motion: &mut self.win.reduced_motion.system,
            ask_before_closing: &mut self.win.ask_before_closing.choice,
            terminal_font: &mut self.win.terminal_font.saved.choice,
            new_terminals: &mut self.win.new_terminals.saved.choice,
            paste_warning: &mut self.win.pastes.warning.choice,
            copy_on_select: &mut self.win.copy_on_select.choice,
            clipboard_write: &mut self.win.clipboard_write.choice,
            notify: self.shared.read(cx).notifications.on,
        }
    }

    fn apply_choices(&mut self, before: &Choices, taken: &Choices, cx: &mut Context<Self>) {
        if before.reduced_motion != taken.reduced_motion
            || before.system_motion != taken.system_motion
        {
            self.win.reduced_motion.apply(cx);
        }
        if before.terminal_font != taken.terminal_font {
            self.apply_terminal_font(cx);
        }
        if before.copy_on_select != taken.copy_on_select {
            self.apply_copy_on_select(cx);
        }
        if before.notify != taken.notify {
            self.refresh_notification_choice(cx);
        }
    }
}

impl WorkspaceView {
    pub(super) fn on_model_event(
        &mut self,
        model: &Entity<AppModel>,
        event: &ModelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ModelEvent::Choices => self.take_choices(model.read(cx).choices().clone(), cx),
            ModelEvent::Git => cx.notify(),
            ModelEvent::Placed {
                window: home,
                keyless,
            } => {
                if *home == self.win.key {
                    let keyless = self.reselect_dropped(cx).or(*keyless);
                    self.show_placed(keyless, window, cx);
                }
            }
            ModelEvent::Show { window: home, pane } => {
                if *home == self.win.key {
                    window.activate_window();
                    // Asked for from another window: what is being written here stays.
                    let draft = std::mem::take(&mut self.win.agent_composer_draft);
                    let target = self.win.agent_composer_target;
                    self.jump_to_pane(*pane, JumpTrigger::Pointer, window, cx);
                    self.win.agent_composer_draft = draft;
                    self.win.agent_composer_target = target;
                }
            }
            ModelEvent::PaneMoved => self.release_moved_canvases(window, cx),
            ModelEvent::Recalls {
                window: home,
                listed,
            } => {
                if *home == self.win.key {
                    self.show_own_recalls(*listed, window, cx);
                }
            }
            ModelEvent::Asks { from, before } => self.follow_asks(*from, before, cx),
            ModelEvent::ConnectionReset { from } => self.follow_connection_reset(*from, window, cx),
            ModelEvent::Monitor => {
                self.monitor_state = model.read(cx).monitor_state();
                self.observe_agents(cx);
                cx.notify();
            }
        }
    }

    pub(super) fn alloc_project_id(&self) -> ProjectId {
        self.ids.project()
    }

    pub(super) fn alloc_tab_id(&self) -> TabId {
        self.ids.tab()
    }

    /// Adds a workspace with one tab to the window `key`. An id the tree already holds is passed
    /// over.
    pub(super) fn add_workspace(
        &mut self,
        key: WindowKey,
        name: &str,
        root: &Path,
        title: &str,
        pane: PaneId,
        cx: &mut App,
    ) -> Option<ProjectId> {
        loop {
            let (project, tab) = (self.alloc_project_id(), self.alloc_tab_id());
            match self.edit_tree_of(key, cx, |tree| {
                tree.add_project(project, name, root, tab, title, pane)
            }) {
                Ok(()) => return Some(project),
                Err(LayoutError::DuplicateProject(_) | LayoutError::DuplicateTab(_)) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "could not add a workspace");
                    return None;
                }
            }
        }
    }

    /// [`Self::add_workspace`] with no tab yet.
    pub(super) fn add_empty_workspace(
        &mut self,
        key: WindowKey,
        name: &str,
        root: PathBuf,
        cx: &mut App,
    ) -> Option<ProjectId> {
        loop {
            let project = self.alloc_project_id();
            match self.edit_tree_of(key, cx, |tree| {
                tree.add_empty_project(project, name, root.clone())
            }) {
                Ok(()) => return Some(project),
                Err(LayoutError::DuplicateProject(_)) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "could not add a workspace");
                    return None;
                }
            }
        }
    }

    /// Adds a tab to `project` of the window `key`. `false` when it could not be, as when the
    /// workspace has gone.
    pub(super) fn add_tab_to(
        &mut self,
        key: WindowKey,
        project: ProjectId,
        title: &str,
        pane: PaneId,
        cx: &mut App,
    ) -> bool {
        loop {
            let tab = self.alloc_tab_id();
            match self.edit_tree_of(key, cx, |tree| tree.add_tab(project, tab, title, pane)) {
                Ok(()) => return true,
                Err(LayoutError::DuplicateTab(_)) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "could not add a tab");
                    return false;
                }
            }
        }
    }
}
