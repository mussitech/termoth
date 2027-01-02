//! Which windows the process has, and which of them an effect of the daemon is for.

use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

use termoth_protocol::PaneId;
use termoth_ui::layout::{ProjectId, ProjectState, WorkspaceTree};

use crate::state_persist::PersistedWindow;

/// Restored windows count as used before any that is used now.
const RESTORED: u64 = 1 << 32;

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
    /// What names it in the layout file.
    saved: u32,
    /// Where it is reached.
    address: A,
    /// Its workspaces, tabs and splits. Shared only with who is reading it: a change made while
    /// someone does goes to a copy of its own.
    tree: Rc<WorkspaceTree>,
    /// When it was last in front, as a count: the higher, the later.
    last_active: u64,
    /// Where it is on the screen, as the layout file holds it.
    place: Option<PersistedWindow>,
}

/// One tree of the layout file, with its window's id and place from the front; `None` for what a
/// closed window left.
pub type LayoutTree = (Option<(u32, u32)>, Rc<WorkspaceTree>);

/// The open windows, in the order they opened.
#[derive(Debug)]
pub struct Windows<A> {
    open: Vec<WindowEntry<A>>,
    last: u64,
    activations: u64,
    /// The highest id of the layout file taken.
    last_saved: u32,
    /// Workspaces of windows that went without closing them. Still saved while others are open.
    left: Vec<Rc<WorkspaceTree>>,
}

impl<A> Default for Windows<A> {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            last: 0,
            activations: 0,
            last_saved: 0,
            left: Vec::new(),
        }
    }
}

impl<A> Windows<A> {
    pub fn open(&mut self, address: A) -> WindowKey {
        self.last_saved = self.last_saved.saturating_add(1);
        let key = self.add(address, self.last_saved);
        // A window opens in front.
        self.activated(key);
        key
    }

    /// Opens the window the layout file holds as `entry`: under its id, and behind the windows
    /// used since, as far from the front as it was.
    pub fn restore(&mut self, address: A, entry: &PersistedWindow) -> WindowKey {
        self.reserve(entry.id);
        let key = self.add(address, entry.id);
        if let Some(opened) = self.open.last_mut() {
            opened.last_active = RESTORED.saturating_sub(entry.order.into());
        }
        key
    }

    fn add(&mut self, address: A, saved: u32) -> WindowKey {
        self.last = self.last.saturating_add(1);
        let key = WindowKey(self.last);
        self.open.push(WindowEntry {
            key,
            saved,
            address,
            tree: Rc::new(WorkspaceTree::new()),
            last_active: 0,
            place: None,
        });
        key
    }

    /// No window that is not restored takes `id` or one below it.
    pub fn reserve(&mut self, id: u32) {
        self.last_saved = self.last_saved.max(id);
    }

    /// The window `key` came to the front.
    pub fn activated(&mut self, key: WindowKey) {
        let next = self.activations.max(RESTORED).saturating_add(1);
        if let Some(entry) = self.open.iter_mut().find(|entry| entry.key == key) {
            entry.last_active = next;
            self.activations = next;
        }
    }

    /// Takes where the window `key` is. `true` when it differs from where it was.
    pub fn set_place(&mut self, key: WindowKey, mut place: PersistedWindow) -> bool {
        let Some(entry) = self.open.iter_mut().find(|entry| entry.key == key) else {
            return false;
        };
        place.id = entry.saved;
        let moved = entry.place.as_ref().is_some_and(|was| *was != place);
        entry.place = Some(place);
        moved
    }

    /// Where each open window is, named by its id in the layout file.
    pub fn places(&self) -> impl Iterator<Item = &PersistedWindow> {
        self.open.iter().filter_map(|entry| entry.place.as_ref())
    }

    /// The window in front, or the one that was last.
    #[must_use]
    pub fn last_active(&self) -> Option<WindowKey> {
        let latest = self.open.iter().max_by_key(|entry| entry.last_active);
        latest.map(|entry| entry.key)
    }

    /// The terminals of every window but `key`.
    #[must_use]
    pub fn away_from(&self, key: WindowKey) -> HashSet<PaneId> {
        let others = self.open.iter().filter(|entry| entry.key != key);
        let tabs = others.flat_map(|entry| entry.tree.projects().iter().flat_map(|p| &p.tabs));
        tabs.flat_map(|tab| tab.root.pane_ids()).collect()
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

    /// A window closed by the person holds nothing by now. What one still holds is kept for the
    /// layout file, as long as another window is there to save it.
    pub fn close(&mut self, key: WindowKey) {
        if let Some(at) = self.open.iter().position(|entry| entry.key == key) {
            let entry = self.open.remove(at);
            if !entry.tree.projects().is_empty() {
                self.left.push(entry.tree);
            }
        }
        if self.open.is_empty() {
            self.left.clear();
        }
    }

    /// Forgets what closed windows held, once it is back in an open one.
    pub fn forget_left(&mut self) {
        self.left.clear();
    }

    /// What names the window `key` in the layout file; `None` once it is closed.
    #[must_use]
    pub fn saved_id(&self, key: WindowKey) -> Option<u32> {
        self.entry(key).map(|entry| entry.saved)
    }

    /// Each tree the layout file holds: the open windows in the order they opened, then what
    /// closed windows left.
    #[must_use]
    pub fn layout_trees(&self) -> Vec<LayoutTree> {
        let place = |of: &WindowEntry<A>| {
            let before = self.open.iter().filter(|e| e.last_active > of.last_active);
            u32::try_from(before.count()).unwrap_or(u32::MAX)
        };
        let open = self.open.iter().map(|entry| {
            let slot = (entry.saved, place(entry));
            (Some(slot), Rc::clone(&entry.tree))
        });
        let left = self.left.iter().map(|tree| (None, self.without_held(tree)));
        open.chain(left).collect()
    }

    /// `left` without the terminals an open window has taken since.
    fn without_held(&self, left: &Rc<WorkspaceTree>) -> Rc<WorkspaceTree> {
        let mut tree = Rc::clone(left);
        let tabs = left.projects().iter().flat_map(|project| &project.tabs);
        for pane in tabs.flat_map(|tab| tab.root.pane_ids()) {
            if self.holder(pane).is_some() {
                // Listed just now, so it is there to close.
                let _ = Rc::make_mut(&mut tree).close_pane(pane);
            }
        }
        tree
    }

    /// Whether `pane` has a place: in an open window, or in what a closed one left.
    #[must_use]
    pub fn is_placed(&self, pane: PaneId) -> bool {
        self.holder(pane).is_some() || self.left.iter().any(|tree| tree.contains_pane(pane))
    }

    /// The workspaces of every open window.
    pub fn projects(&self) -> impl Iterator<Item = &ProjectState> {
        self.open.iter().flat_map(|entry| entry.tree.projects())
    }

    /// The window that has the workspace `project`.
    #[must_use]
    pub fn window_of(&self, project: ProjectId) -> Option<WindowKey> {
        let has = |entry: &&WindowEntry<A>| entry.tree.projects().iter().any(|p| p.id == project);
        self.open.iter().find(has).map(|entry| entry.key)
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

    /// The file keeps what a window held when it went without closing it; one the person closed
    /// leaves nothing, and neither does the last one.
    #[test]
    fn releasing_a_window_keeps_its_workspaces_in_the_layout_while_another_is_open() {
        let mut windows = Windows::default();
        let (first, second) = (windows.open(()), windows.open(()));
        for (key, id) in [(first, 1), (second, 2)] {
            let added = windows.edit_tree(key, |tree| {
                tree.add_empty_project(ProjectId(id), "api", Path::new("/api"))
            });
            assert!(added.is_ok());
        }
        let held = |windows: &Windows<()>| {
            let trees = windows.layout_trees();
            let projects = trees.iter().flat_map(|(_, tree)| tree.projects());
            projects.map(|project| project.id.0).collect::<Vec<_>>()
        };
        windows.close(first);
        assert_eq!(held(&windows), [2, 1]);
        // A terminal of the released window has a place still, and is listed once when an open
        // window takes it.
        let (mut released, pane) = (Windows::default(), PaneId(9));
        let (kept, gone) = (released.open(()), released.open(()));
        let add = |tree: &mut WorkspaceTree| {
            tree.add_project(ProjectId(3), "web", "/web", TabId(1), "sh", pane)
        };
        assert!(released.edit_tree(gone, add).is_ok());
        released.close(gone);
        assert!(released.is_placed(pane) && released.holder(pane).is_none());
        assert!(released.edit_tree(kept, add).is_ok());
        let trees = released.layout_trees();
        let holding = trees.iter().filter(|(_, tree)| tree.contains_pane(pane));
        assert_eq!(holding.count(), 1);
        let third = windows.open(());
        windows.close(third);
        assert_eq!(held(&windows), [2, 1]);
        windows.close(second);
        assert!(held(&windows).is_empty());
    }

    #[test]
    fn a_restored_window_keeps_its_id_and_its_order_of_use() {
        let saved = |id, order| PersistedWindow {
            id,
            order,
            ..PersistedWindow::default()
        };
        let mut windows = Windows::default();
        windows.reserve(9);
        // Opened front first, and still the one in front afterwards.
        let front = windows.restore((), &saved(5, 0));
        let back = windows.restore((), &saved(9, 1));
        assert_eq!(windows.last_active(), Some(front));
        assert_eq!(windows.saved_id(back), Some(9));
        // One that brings nothing back takes no saved window's id, and is in front.
        let new = windows.open(());
        assert_eq!(windows.saved_id(new), Some(10));
        assert_eq!(windows.last_active(), Some(new));
    }
}
