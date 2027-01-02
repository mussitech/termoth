//! The view's side of [`crate::app_model`], and what takes an id from it.

use std::path::{Path, PathBuf};

use gpui::{Context, Entity};
use termoth_protocol::PaneId;
use termoth_ui::layout::{LayoutError, ProjectId, TabId};

use super::WorkspaceView;
use crate::app_model::{AppModel, Choices, ModelEvent};

impl WorkspaceView {
    /// What this window shows now.
    pub(super) fn shown_choices(&self) -> Choices {
        Choices {
            panels: self.panels.widths,
            forget_age: self.forget_age.age,
            reduced_motion: self.reduced_motion.saved.choice,
            system_motion: self.reduced_motion.system,
            ask_before_closing: self.ask_before_closing.choice,
            terminal_font: self.terminal_font.saved.choice.clone(),
            new_terminals: self.new_terminals.saved.choice.clone(),
            paste_warning: self.pastes.warning.choice,
            copy_on_select: self.copy_on_select.choice,
            clipboard_write: self.clipboard_write.choice,
            notify: self.notifications.on,
        }
    }

    /// Puts a new window in step with the ones already open.
    pub(super) fn join_model(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown_choices();
        let shared = self.app.model.update(cx, |model, _| model.join(&shown));
        self.app.took(shown);
        self.take_choices(shared, cx);
    }

    /// Runs after every change of the view, so that no way of choosing is forgotten.
    pub(super) fn publish_choices(&mut self, cx: &mut Context<Self>) {
        let mine = self.shown_choices();
        self.app.publish(mine, cx);
    }

    pub(super) fn on_model_event(
        &mut self,
        model: Entity<AppModel>,
        event: &ModelEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ModelEvent::Choices => self.take_choices(model.read(cx).choices().clone(), cx),
        }
    }

    fn take_choices(&mut self, choices: Choices, cx: &mut Context<Self>) {
        let mine = self.shown_choices();
        if mine == choices {
            self.app.took(mine);
            return;
        }
        // A border being dragged here is published when it is let go.
        if self.panels.dragged().is_none() {
            self.panels.widths = choices.panels;
        }
        self.forget_age.age = choices.forget_age;
        self.ask_before_closing.choice = choices.ask_before_closing;
        self.new_terminals.saved.choice = choices.new_terminals;
        self.pastes.warning.choice = choices.paste_warning;
        self.clipboard_write.choice = choices.clipboard_write;
        if mine.reduced_motion != choices.reduced_motion
            || mine.system_motion != choices.system_motion
        {
            self.reduced_motion.saved.choice = choices.reduced_motion;
            self.reduced_motion.system = choices.system_motion;
            self.reduced_motion.apply(cx);
        }
        if mine.terminal_font != choices.terminal_font {
            self.terminal_font.saved.choice = choices.terminal_font;
            self.apply_terminal_font(cx);
        }
        if mine.copy_on_select != choices.copy_on_select {
            self.copy_on_select.choice = choices.copy_on_select;
            self.apply_copy_on_select(cx);
        }
        if mine.notify != choices.notify {
            self.refresh_notification_choice(cx);
        }
        let now = self.shown_choices();
        self.app.took(now);
        cx.notify();
    }

    pub(super) fn alloc_project_id(&self) -> ProjectId {
        self.ids.project()
    }

    pub(super) fn alloc_tab_id(&self) -> TabId {
        self.ids.tab()
    }

    /// Adds a workspace with one tab. An id the tree already holds is passed over.
    pub(super) fn add_workspace(
        &mut self,
        name: &str,
        root: &Path,
        title: &str,
        pane: PaneId,
    ) -> Option<ProjectId> {
        loop {
            let (project, tab) = (self.alloc_project_id(), self.alloc_tab_id());
            match self
                .workspace
                .add_project(project, name, root, tab, title, pane)
            {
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
    pub(super) fn add_empty_workspace(&mut self, name: &str, root: PathBuf) -> Option<ProjectId> {
        loop {
            let project = self.alloc_project_id();
            match self
                .workspace
                .add_empty_project(project, name, root.clone())
            {
                Ok(()) => return Some(project),
                Err(LayoutError::DuplicateProject(_)) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "could not add a workspace");
                    return None;
                }
            }
        }
    }

    /// Adds a tab to `project`. `false` when it could not be, as when the workspace has gone.
    pub(super) fn add_tab_to(&mut self, project: ProjectId, title: &str, pane: PaneId) -> bool {
        loop {
            let tab = self.alloc_tab_id();
            match self.workspace.add_tab(project, tab, title, pane) {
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
