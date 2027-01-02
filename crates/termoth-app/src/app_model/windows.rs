//! Which windows the process has, and which of them an effect of the daemon is for.

use std::path::Path;
use std::rc::Rc;

use termoth_protocol::PaneId;
use termoth_ui::layout::WorkspaceTree;

/// One window, for the life of the process: never given out again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct WindowKey(u64);

impl WindowKey {
    /// Where this window starts to number its searches, so that no answer to another window's
    /// search is taken for its own.
    #[must_use]
    pub fn first_ticket(self) -> u64 {
        self.0 << 32
    }
}

/// Whom an effect is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// Each window.
    Every,
    /// One window, once for the process: the first one open.
    First,
    /// Each window but that one.
    AllButFirst,
    /// The window that holds the pane; with none, the first one.
    Holder(PaneId),
    /// The window that asked; closed since, nobody.
    Asker(WindowKey),
    /// The window that asked; closed since, the first one, for the work that must go on.
    AskerOrFirst(WindowKey),
}

/// One window of the process.
#[derive(Debug)]
struct WindowEntry<A> {
    key: WindowKey,
    /// Where it is reached.
    address: A,
    /// Its workspaces, tabs and splits. Shared only with who is reading it: a change made while
    /// someone does goes to a copy of its own.
    tree: Rc<WorkspaceTree>,
    /// When it was last in front, as a count: the higher, the later.
    last_active: u64,
}

/// The open windows, in the order they opened.
#[derive(Debug)]
pub struct Windows<A> {
    open: Vec<WindowEntry<A>>,
    last: u64,
    activations: u64,
}

impl<A> Default for Windows<A> {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            last: 0,
            activations: 0,
        }
    }
}

impl<A> Windows<A> {
    pub fn open(&mut self, address: A) -> WindowKey {
        self.last = self.last.saturating_add(1);
        let key = WindowKey(self.last);
        self.open.push(WindowEntry {
            key,
            address,
            tree: Rc::new(WorkspaceTree::new()),
            last_active: 0,
        });
        // A window opens in front.
        self.activated(key);
        key
    }

    /// The window `key` came to the front.
    pub fn activated(&mut self, key: WindowKey) {
        let next = self.activations.saturating_add(1);
        if let Some(entry) = self.open.iter_mut().find(|entry| entry.key == key) {
            entry.last_active = next;
            self.activations = next;
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.open.len()
    }

    #[must_use]
    pub fn is_open(&self, key: WindowKey) -> bool {
        self.entry(key).is_some()
    }

    /// The window for a terminal of `folder` that no window asked for: one with a workspace of
    /// that folder, else any; of those, the one last in front.
    #[must_use]
    pub fn home_of(&self, folder: &Path) -> Option<WindowKey> {
        let has = |entry: &WindowEntry<A>| {
            let projects = entry.tree.projects();
            projects.iter().any(|project| project.root_path == folder)
        };
        self.open
            .iter()
            .max_by_key(|entry| (has(entry), entry.last_active))
            .map(|entry| entry.key)
    }

    pub fn close(&mut self, key: WindowKey) {
        self.open.retain(|entry| entry.key != key);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (WindowKey, &A)> {
        self.open.iter().map(|entry| (entry.key, &entry.address))
    }

    fn entry(&self, key: WindowKey) -> Option<&WindowEntry<A>> {
        self.open.iter().find(|entry| entry.key == key)
    }

    /// The tree of the window `key`, as it is now; an empty one for a window that has closed.
    #[must_use]
    pub fn tree(&self, key: WindowKey) -> Rc<WorkspaceTree> {
        self.entry(key).map_or_else(
            || Rc::new(WorkspaceTree::new()),
            |entry| Rc::clone(&entry.tree),
        )
    }

    /// Changes the tree of the window `key`. Of a window that has closed, nothing is kept.
    pub fn edit_tree<R>(
        &mut self,
        key: WindowKey,
        change: impl FnOnce(&mut WorkspaceTree) -> R,
    ) -> R {
        match self.open.iter_mut().find(|entry| entry.key == key) {
            Some(entry) => change(Rc::make_mut(&mut entry.tree)),
            None => change(&mut WorkspaceTree::new()),
        }
    }

    /// The window whose tree holds `pane`.
    #[must_use]
    pub fn holder(&self, pane: PaneId) -> Option<WindowKey> {
        let holds = |entry: &&WindowEntry<A>| entry.tree.contains_pane(pane);
        self.open.iter().find(holds).map(|entry| entry.key)
    }

    /// The name of the workspace that holds `pane`, in whichever window it is.
    #[must_use]
    pub fn workspace_of(&self, pane: PaneId) -> Option<&str> {
        self.open
            .iter()
            .flat_map(|entry| entry.tree.projects())
            .find(|project| project.tabs.iter().any(|tab| tab.root.contains_pane(pane)))
            .map(|project| project.name.as_str())
    }

    /// Whether the window `key` is one an effect for `audience` is for.
    #[must_use]
    pub fn receives(&self, key: WindowKey, audience: Audience) -> bool {
        let open = |key: &WindowKey| self.is_open(*key);
        let first = self.open.first().map(|entry| entry.key);
        let one = match audience {
            Audience::Every => return open(&key),
            Audience::First => first,
            Audience::AllButFirst => return open(&key) && first != Some(key),
            Audience::Holder(pane) => self.holder(pane).or(first),
            Audience::Asker(asker) => Some(asker).filter(open),
            Audience::AskerOrFirst(asker) => Some(asker).filter(open).or(first),
        };
        one == Some(key)
    }
}

#[cfg(test)]
mod tests {
    use termoth_ui::layout::{ProjectId, TabId};

    use super::*;

    /// A closed window takes nothing; what must happen once still happens, in one window.
    #[test]
    fn an_effect_for_a_closed_window_is_skipped_or_taken_by_one_other() {
        let mut windows = Windows::default();
        let (first, second, third) = (windows.open(()), windows.open(()), windows.open(()));
        let pane = PaneId(7);
        let takers = |windows: &Windows<()>, audience| {
            [first, second, third]
                .into_iter()
                .filter(|key| windows.receives(*key, audience))
                .collect::<Vec<_>>()
        };
        let placed = windows.edit_tree(second, |tree| {
            tree.add_project(ProjectId(1), "api", "/api", TabId(1), "sh", pane)
        });
        assert!(placed.is_ok());
        assert_eq!(windows.workspace_of(pane), Some("api"));
        assert_eq!(takers(&windows, Audience::Holder(pane)), [second]);
        windows.close(second);
        assert_eq!(takers(&windows, Audience::Every), [first, third]);
        assert_eq!(takers(&windows, Audience::Asker(second)), []);
        assert_eq!(takers(&windows, Audience::AskerOrFirst(second)), [first]);
        assert_eq!(takers(&windows, Audience::Holder(pane)), [first]);
        assert_ne!(windows.open(()), second);
    }

    #[test]
    fn closing_a_pane_in_one_window_leaves_the_tree_of_another() {
        let mut windows = Windows::default();
        let (first, second) = (windows.open(()), windows.open(()));
        let (left, right) = (PaneId(1), PaneId(2));
        for (key, pane) in [(first, left), (second, right)] {
            let placed = windows.edit_tree(key, |tree| {
                tree.add_project(ProjectId(1), "api", "/api", TabId(1), "sh", pane)
            });
            assert!(placed.is_ok());
        }
        let _ = windows.edit_tree(first, |tree| tree.close_pane(left));
        assert_eq!(windows.holder(left), None);
        assert_eq!(windows.holder(right), Some(second));
    }

    #[test]
    fn an_outside_terminal_goes_to_its_workspace_else_to_the_window_last_in_front() {
        let mut windows = Windows::default();
        let (first, second) = (windows.open(()), windows.open(()));
        let placed = windows.edit_tree(first, |tree| {
            tree.add_project(ProjectId(1), "api", "/api", TabId(1), "sh", PaneId(1))
        });
        assert!(placed.is_ok());
        windows.activated(second);
        assert_eq!(windows.home_of(Path::new("/api")), Some(first));
        assert_eq!(windows.home_of(Path::new("/web")), Some(second));
        windows.activated(first);
        assert_eq!(windows.home_of(Path::new("/web")), Some(first));
    }
}
