//! Which saved tabs come back after their daemon went away, and in what shape.
//!
//! Only titles, pins, order, selection, folders and the split tree are kept: never a command, an
//! environment or screen text.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize};
use termoth_protocol::PaneId;
use termoth_ui::layout::{
    DEFAULT_SPLIT_RATIO, LayoutError, MAX_SPLIT_DEPTH, ProjectId, SplitAxis, SplitBranch,
    SplitNode, TabId, WorkspaceTree,
};

use crate::state_persist::{MAX_PERSISTED_TABS_PER_WORKSPACE, PersistedTab};

/// One node of a split tree in reading order. The list is flat, so a deep tree never nests the
/// JSON past what its reader takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SplitStep {
    Pane(u64),
    /// Direction and the first side's share in thousandths; both sides follow.
    Split(SplitAxis, u16),
}

/// Reads a field, taking its default when the saved value is damaged instead of failing the file.
pub fn lenient<'de, D: Deserializer<'de>, T: Default + for<'a> Deserialize<'a>>(
    deserializer: D,
) -> Result<T, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// The saved form of a tab's split tree; empty for a single terminal.
#[must_use]
pub fn encode_split(root: &SplitNode) -> Vec<SplitStep> {
    fn walk(node: &SplitNode, depth: usize, out: &mut Vec<SplitStep>) {
        if depth > MAX_SPLIT_DEPTH {
            return;
        }
        match node {
            SplitNode::Leaf(pane) => out.push(SplitStep::Pane(pane.0)),
            SplitNode::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                out.push(SplitStep::Split(*axis, (ratio * 1000.0).round() as u16));
                walk(first, depth + 1, out);
                walk(second, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    if matches!(root, SplitNode::Split { .. }) {
        walk(root, 0, &mut out);
    }
    out
}

fn join(axis: SplitAxis, ratio: f32, first: SplitNode, second: SplitNode) -> SplitNode {
    SplitNode::Split {
        axis,
        ratio,
        first: Box::new(first),
        second: Box::new(second),
    }
}

/// `None` inside `Ok` is a branch with no terminal left; `Err` is a damaged list.
fn decode(
    steps: &mut std::slice::Iter<'_, SplitStep>,
    ids: &BTreeMap<u64, PaneId>,
    used: &mut BTreeSet<u64>,
    depth: usize,
) -> Result<Option<SplitNode>, ()> {
    if depth > MAX_SPLIT_DEPTH {
        return Err(());
    }
    match *steps.next().ok_or(())? {
        SplitStep::Pane(old) => Ok(ids
            .get(&old)
            .filter(|_| used.insert(old))
            .map(|&pane| SplitNode::Leaf(pane))),
        SplitStep::Split(axis, share) => {
            let first = decode(steps, ids, used, depth + 1)?;
            let second = decode(steps, ids, used, depth + 1)?;
            Ok(match (first, second) {
                (Some(a), Some(b)) => Some(join(axis, f32::from(share) / 1000.0, a, b)),
                (a, b) => a.or(b),
            })
        }
    }
}

/// The tree of `tab` with the terminals now standing for its saved ones. Terminals the saved
/// tree does not place go side by side after it. `None` when `ids` has none of them.
#[must_use]
pub fn split_of(tab: &PersistedTab, ids: &BTreeMap<u64, PaneId>) -> Option<SplitNode> {
    let mut used = BTreeSet::new();
    let saved = decode(&mut tab.layout.iter(), ids, &mut used, 0).unwrap_or_else(|()| {
        used.clear();
        None
    });
    let side_by_side = |a, b| join(SplitAxis::Horizontal, DEFAULT_SPLIT_RATIO, a, b);
    let rest = tab
        .pane_ids
        .iter()
        .filter(|&&old| used.insert(old))
        .filter_map(|old| ids.get(old))
        .map(|&pane| SplitNode::Leaf(pane))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .reduce(|after, before| side_by_side(before, after));
    match (saved, rest) {
        (Some(saved), Some(rest)) => Some(side_by_side(saved, rest)),
        (saved, rest) => saved.or(rest),
    }
}

/// Adds `root` to `project` as a tab. The tree's selection moves to it.
pub fn add_split_tab(
    tree: &mut WorkspaceTree,
    project: ProjectId,
    tab: TabId,
    title: String,
    root: &SplitNode,
) -> Result<(), LayoutError> {
    fn grow(
        tree: &mut WorkspaceTree,
        tab: TabId,
        node: &SplitNode,
        path: &mut Vec<SplitBranch>,
    ) -> Result<(), LayoutError> {
        let SplitNode::Split {
            axis,
            ratio,
            first,
            second,
        } = node
        else {
            return Ok(());
        };
        tree.split_pane(first.first_leaf(), *axis, second.first_leaf())?;
        tree.set_tab_split_ratio(tab, path, *ratio)?;
        for (branch, child) in [(SplitBranch::First, first), (SplitBranch::Second, second)] {
            path.push(branch);
            grow(tree, tab, child, path)?;
            path.pop();
        }
        Ok(())
    }
    tree.add_tab(project, tab, title, root.first_leaf())?;
    grow(tree, tab, root, &mut Vec::new())?;
    tree.select_pane(root.first_leaf())
}

/// The tabs of one workspace to open again: the ones that were open, with the ones still waiting
/// from an earlier daemon back in their places. Each session in them is offered.
#[must_use]
pub fn tabs_to_recall(
    mut open: Vec<PersistedTab>,
    mut waiting: Vec<PersistedTab>,
) -> Vec<PersistedTab> {
    open.retain(|tab| !tab.pane_ids.is_empty());
    waiting.sort_by_key(|tab| tab.position);
    for tab in waiting {
        let at = tab.position.unwrap_or(usize::MAX).min(open.len());
        open.insert(at, tab);
    }
    open.truncate(MAX_PERSISTED_TABS_PER_WORKSPACE);
    for (position, tab) in open.iter_mut().enumerate() {
        tab.position = Some(position);
        for session in tab.sessions.values_mut() {
            session.offered = true;
        }
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(panes: &[u64]) -> PersistedTab {
        PersistedTab {
            pane_ids: panes.to_vec(),
            ..PersistedTab::default()
        }
    }

    #[test]
    fn every_tab_comes_back_in_its_place_with_its_split() {
        let row = |a, b| join(SplitAxis::Horizontal, 0.3, a, b);
        let leaf = |id| SplitNode::Leaf(PaneId(id));
        let root = join(SplitAxis::Vertical, 0.7, row(leaf(1), leaf(2)), leaf(3));
        let mut split = tab(&[1, 2, 3]);
        split.layout = encode_split(&root);

        // A tab still waiting from an earlier daemon keeps its place among the open ones.
        let mut waiting = tab(&[9]);
        waiting.position = Some(1);
        let recalled = tabs_to_recall(vec![split.clone(), tab(&[4])], vec![waiting]);
        let order: Vec<u64> = recalled.iter().map(|tab| tab.pane_ids[0]).collect();
        assert_eq!(order, [1, 9, 4]);

        let ids = BTreeMap::from([(1, PaneId(11)), (2, PaneId(12)), (3, PaneId(13))]);
        let built = split_of(&split, &ids).unwrap_or(SplitNode::Leaf(PaneId(0)));
        let mut tree = WorkspaceTree::new();
        let added = tree
            .add_empty_project(ProjectId(1), "w", "/tmp")
            .and_then(|()| {
                add_split_tab(&mut tree, ProjectId(1), TabId(1), "t".to_owned(), &built)
            });
        assert!(added.is_ok());
        let expected = join(SplitAxis::Vertical, 0.7, row(leaf(11), leaf(12)), leaf(13));
        assert_eq!(tree.active_tab().map(|tab| &tab.root), Some(&expected));
    }

    #[test]
    fn an_old_or_damaged_record_still_opens_every_terminal() {
        let json = r#"{"pane_ids":[1,2],"layout":[["Horizontal",500],1],"pane_dirs":7,
            "position":"x","selected":3}"#;
        let tab: PersistedTab = serde_json::from_str(json).unwrap_or_default();
        assert_eq!(tab.pane_ids, [1, 2]);
        assert!(tab.pane_dirs.is_empty() && tab.position.is_none() && !tab.selected);
        let ids = BTreeMap::from([(1, PaneId(11)), (2, PaneId(12))]);
        let built = split_of(&tab, &ids);
        assert_eq!(built.map(|root| root.pane_count()), Some(2));
    }
}
