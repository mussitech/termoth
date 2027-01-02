//! Which windows the process has, and which of them an effect of the daemon is for.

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
}

/// The open windows, in the order they opened.
#[derive(Debug)]
pub struct Windows<A> {
    open: Vec<WindowEntry<A>>,
    last: u64,
}

impl<A> Default for Windows<A> {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            last: 0,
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
        });
        key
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

    /// Whether the window `key` is one an effect for `audience` is for. `holder` says which
    /// window holds a pane.
    #[must_use]
    pub fn receives(
        &self,
        key: WindowKey,
        audience: Audience,
        holder: impl FnOnce(PaneId) -> Option<WindowKey>,
    ) -> bool {
        let open = |key: &WindowKey| self.entry(*key).is_some();
        let first = self.open.first().map(|entry| entry.key);
        let one = match audience {
            Audience::Every => return open(&key),
            Audience::First => first,
            Audience::Holder(pane) => holder(pane).filter(open).or(first),
            Audience::Asker(asker) => Some(asker).filter(open),
            Audience::AskerOrFirst(asker) => Some(asker).filter(open).or(first),
        };
        one == Some(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A closed window takes nothing; what must happen once still happens, in one window.
    #[test]
    fn an_effect_for_a_closed_window_is_skipped_or_taken_by_one_other() {
        let mut windows = Windows::default();
        let (first, second, third) = (windows.open(()), windows.open(()), windows.open(()));
        let pane = PaneId(7);
        let takers = |windows: &Windows<()>, audience, holder| {
            [first, second, third]
                .into_iter()
                .filter(|key| windows.receives(*key, audience, |_| holder))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            takers(&windows, Audience::Holder(pane), Some(second)),
            [second]
        );
        windows.close(second);
        assert_eq!(takers(&windows, Audience::Every, None), [first, third]);
        assert_eq!(takers(&windows, Audience::Asker(second), None), []);
        assert_eq!(
            takers(&windows, Audience::AskerOrFirst(second), None),
            [first]
        );
        assert_eq!(
            takers(&windows, Audience::Holder(pane), Some(second)),
            [first]
        );
        assert_ne!(windows.open(()), second);
    }
}
