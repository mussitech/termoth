//! What is done once for every window: the layout file holds all of them, and one restore gives
//! each its workspaces back.

use std::collections::{BTreeMap, HashMap};

use gpui::{App, Context};
use termoth_ui::layout::{ProjectId, WorkspaceTree};

use super::WorkspaceView;
use crate::app_model::{ModelEvent, WindowKey, Windows};
use crate::state_persist::{PersistedUiState, PersistedWorkspace};

/// The workspace each window showed, as the saved layout says it.
#[derive(Debug, Default)]
pub(super) struct SavedActive {
    chosen: BTreeMap<WindowKey, ProjectId>,
    /// How many workspaces of each saved window were read.
    read: HashMap<u32, usize>,
}

impl SavedActive {
    /// Whether the window of `saved`, restored as `key`, showed it. Asked once for each
    /// workspace, in the order of the file.
    pub(super) fn shows(
        &mut self,
        key: WindowKey,
        layout: &PersistedUiState,
        saved: &PersistedWorkspace,
    ) -> bool {
        let Some(id) = saved.window else { return false };
        let at = self.read.entry(id).or_default();
        let this = Some(*at);
        *at += 1;
        let said = |w: &crate::state_persist::PersistedWindow| w.active_workspace == this;
        id == Windows::<()>::saved_id(key) && layout.windows.iter().any(|w| w.id == id && said(w))
    }

    /// `active` is the front window's, and wins over what another merged into it showed.
    pub(super) fn take(&mut self, key: WindowKey, project: ProjectId, active: bool, shown: bool) {
        if active {
            self.chosen.insert(key, project);
        } else if shown {
            self.chosen.entry(key).or_insert(project);
        }
    }
}

/// The file's view of every window's tree, each read by `capture`. `None` with no window: there
/// is no tree then, and an empty layout must not be saved.
fn layout_of<A>(
    windows: &Windows<A>,
    capture: impl Fn(&WorkspaceTree) -> PersistedUiState,
) -> Option<PersistedUiState> {
    if windows.is_empty() {
        return None;
    }
    let trees = windows.layout_trees().into_iter();
    let parts = trees.map(|(slot, tree)| (slot, capture(&tree)));
    Some(PersistedUiState::of_windows(parts.collect()))
}

impl WorkspaceView {
    /// Whether no window has a workspace.
    pub(super) fn no_workspaces(&self, cx: &App) -> bool {
        let windows = self.app.model.read(cx).windows();
        windows.projects().next().is_none()
    }

    /// The trees of every window as the file holds them, without stamp or choices.
    fn capture_all(&self, cx: &App) -> Option<PersistedUiState> {
        layout_of(self.app.model.read(cx).windows(), |tree| {
            let mut part = PersistedUiState::capture(tree, self.redactor.as_deref());
            self.write_sessions(&mut part, tree, cx);
            part
        })
    }

    pub(super) fn layout_snapshot(&self, cx: &App) -> Option<PersistedUiState> {
        self.redactor.as_ref()?;
        let shared = self.shared.read(cx);
        let mut snapshot = self.capture_all(cx)?;
        snapshot.set_daemon_stamp(shared.layout_daemon);
        snapshot.keep_choices_of(&shared.persisted_ui);
        Some(snapshot)
    }

    /// The layout the windows hold now; with no workspace in any, the one last loaded.
    pub(super) fn layout_in_memory(&self, cx: &App) -> PersistedUiState {
        let shared = self.shared.read(cx);
        let trees = self.app.model.read(cx).windows().layout_trees();
        if trees.iter().all(|(_, tree)| tree.projects().is_empty()) {
            return shared.persisted_ui.clone();
        }
        let Some(mut mine) = self.capture_all(cx) else {
            return shared.persisted_ui.clone();
        };
        mine.set_daemon_stamp(shared.layout_daemon);
        mine
    }

    pub(super) fn keep_layout(&self, cx: &mut App) {
        let layout = self.layout_in_memory(cx);
        self.shared
            .update(cx, |shared, _| shared.kept_layout = Some(layout));
    }

    /// For a window released while others stay: ends the terminals opened for its waiting tabs
    /// that nobody has seen. At a quit the terminals are the quit's business.
    pub(super) fn close_unused_shells(&self, cx: &mut App) {
        if self.app.model.read(cx).windows().len() <= 1 || self.shared.read(cx).leaving {
            return;
        }
        let projects: Vec<ProjectId> = self.tree(cx).projects().iter().map(|p| p.id).collect();
        self.shared.update(cx, |shared, _| {
            for pane in shared.resume.release_shells(&projects) {
                shared.daemon.close_pane(pane, false);
            }
        });
    }

    /// The window the workspaces of the saved window `saved` go to: that one when it is open,
    /// else this one.
    pub(super) fn window_for(&self, saved: Option<u32>, cx: &App) -> WindowKey {
        let windows = self.app.model.read(cx).windows();
        let mut keys = windows.iter().map(|(key, _)| key);
        keys.find(|&key| saved == Some(Windows::<()>::saved_id(key)))
            .unwrap_or(self.win.key)
    }

    /// Selects what each window showed, and has the others take up their terminals.
    pub(super) fn show_restored(&mut self, saved: SavedActive, cx: &mut Context<Self>) {
        for (key, project) in saved.chosen {
            let _ = self.edit_tree_of(key, cx, |tree| tree.select_project(project));
        }
        let windows = self.app.model.read(cx).windows();
        let others: Vec<WindowKey> = windows
            .iter()
            .map(|(key, _)| key)
            .filter(|&key| key != self.win.key && !windows.tree(key).projects().is_empty())
            .collect();
        for window in others {
            let placed = ModelEvent::Placed {
                window,
                keyless: None,
            };
            self.tell_other_windows(placed, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::{env, fs};

    use termoth_redact::Redactor;

    use super::*;
    use crate::state_persist::{UiStateSaver, load_ui_state};

    /// The quit writes once; windows going one by one after it leave nothing to write.
    #[test]
    fn quitting_with_two_windows_keeps_both_in_the_file() -> Result<(), Box<dyn Error>> {
        let redactor = Redactor::new()?;
        let mut windows = Windows::default();
        let (first, second) = (windows.open(()), windows.open(()));
        for (key, id, name) in [(first, 1, "api"), (second, 2, "web")] {
            windows.edit_tree(key, |tree| {
                tree.add_empty_project(ProjectId(id), name, std::path::PathBuf::from(name))
            })?;
        }
        let layout = |windows: &Windows<()>| {
            layout_of(windows, |tree| {
                PersistedUiState::capture(tree, Some(&redactor))
            })
        };
        let dir = env::temp_dir().join(format!("termoth-ui-quit-{}", std::process::id()));
        let path = dir.join("workspace-ui.json");
        let saver = UiStateSaver::open(path.clone()).1.ok_or("no saver")?;
        saver.schedule(layout(&windows).ok_or("no layout")?);
        saver.hurry().wait();
        for key in [second, first] {
            windows.close(key);
        }
        assert_eq!(layout(&windows), None);
        saver.finish();

        let read = load_ui_state(&path)?;
        let held: Vec<_> = read
            .workspaces
            .iter()
            .map(|ws| (ws.name.as_str(), ws.window))
            .collect();
        assert_eq!(held, [("api", Some(1)), ("web", Some(2))]);
        let _ = fs::remove_dir_all(dir);
        Ok(())
    }
}
