use core::fmt;
use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use termoth_protocol::PaneId;
use termoth_theme::CursorState;
use thiserror::Error;

/// Minimum allowed split ratio (`15%`).
pub const MIN_SPLIT_RATIO: f32 = 0.15;

/// Maximum allowed split ratio (`85%`).
pub const MAX_SPLIT_RATIO: f32 = 0.85;

/// Default ratio when creating a new binary split (`50%`).
pub const DEFAULT_SPLIT_RATIO: f32 = 0.50;

/// Maximum permitted nesting depth of a [`SplitNode`] tree (guards recursive traversals).
pub const MAX_SPLIT_DEPTH: usize = 64;

/// Unique identifier for a tab inside a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TabId(pub u64);

impl fmt::Display for TabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tab-{}", self.0)
    }
}

/// Unique identifier for a workspace project group in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProjectId(pub u64);

impl fmt::Display for ProjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "project-{}", self.0)
    }
}

/// Orientation of a binary split container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SplitAxis {
    /// Side-by-side layout: `first` on the left, `second` on the right (vertical divider).
    Horizontal,
    /// Stacked layout: `first` on top, `second` on the bottom (horizontal divider).
    Vertical,
}

/// Directional focus navigation between neighboring panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SplitDirection {
    Left,
    Right,
    Up,
    Down,
}

/// Child selector along a path from the root of a [`SplitNode`] tree to a specific split node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SplitBranch {
    First,
    Second,
}

/// Axis-aligned logical rectangle used for deterministic split layout computation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LayoutRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl LayoutRect {
    /// Normalized unit viewport `[0, 1] x [0, 1]` used for resolution-independent focus navigation.
    pub const UNIT: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };

    /// Creates a new rectangle from origin and dimensions.
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Right edge `x + width`.
    #[must_use]
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    /// Bottom edge `y + height`.
    #[must_use]
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    /// Horizontal midpoint.
    #[must_use]
    pub fn center_x(self) -> f32 {
        self.x + (self.width * 0.5)
    }

    /// Vertical midpoint.
    #[must_use]
    pub fn center_y(self) -> f32 {
        self.y + (self.height * 0.5)
    }

    /// Surface area `width * height`.
    #[must_use]
    pub fn area(self) -> f32 {
        self.width * self.height
    }

    /// Returns `true` when all coordinates and edges are finite and dimensions are strictly positive.
    #[must_use]
    pub fn is_valid_viewport(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
            && self.right().is_finite()
            && self.bottom().is_finite()
    }

    /// Returns `true` if the interiors of `self` and `other` strictly overlap beyond `eps`.
    #[must_use]
    pub fn overlaps_interior(self, other: Self, eps: f32) -> bool {
        let overlap_x = self.right().min(other.right()) - self.x.max(other.x);
        let overlap_y = self.bottom().min(other.bottom()) - self.y.max(other.y);
        overlap_x > eps && overlap_y > eps
    }
}

/// Computed layout rectangle for a single terminal pane leaf.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PaneRect {
    pub pane_id: PaneId,
    pub rect: LayoutRect,
}

/// Errors returned by split-tree and workspace state transitions.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum LayoutError {
    #[error("project {0} was not found")]
    ProjectNotFound(ProjectId),
    #[error("tab {0} was not found")]
    TabNotFound(TabId),
    #[error("pane {0} was not found")]
    PaneNotFound(PaneId),
    #[error("project {0} already exists in workspace")]
    DuplicateProject(ProjectId),
    #[error("tab {0} already exists in workspace")]
    DuplicateTab(TabId),
    #[error("pane {0} already exists in workspace")]
    DuplicatePane(PaneId),
    #[error("split ratio {0} is not finite")]
    InvalidRatio(f32),
    #[error("workspace has no active tab")]
    NoActiveTab,
    #[error("split tree exceeds maximum nesting depth of {MAX_SPLIT_DEPTH}")]
    MaxSplitDepthExceeded,
    #[error("split path does not reference an internal split node")]
    InvalidSplitPath,
    #[error("viewport rectangle must have finite coordinates and positive dimensions")]
    InvalidViewportRect,
}

/// Result of closing a pane in [`WorkspaceTree::close_pane`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosePaneOutcome {
    /// Leaf was removed inside its tab and its sibling was promoted automatically.
    Promoted {
        project_id: ProjectId,
        tab_id: TabId,
        new_active_pane: PaneId,
    },
    /// Closed leaf was the final pane in its tab; the empty tab was removed cleanly.
    TabClosed {
        project_id: ProjectId,
        closed_tab: TabId,
        new_active_tab: Option<TabId>,
        new_active_pane: Option<PaneId>,
    },
}

enum RemoveLeafResult {
    NotFound,
    RemovedSelf,
    Removed { promoted_neighbor: PaneId },
}

/// Pure-Rust binary split tree representing tiled panes inside a single tab.
///
/// Structural invariant: every `Split` node always owns two non-empty children
/// with a finite ratio in `MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO`, so no degenerate
/// empty split container can ever exist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SplitNode {
    Leaf(PaneId),
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    /// Creates a single-pane leaf node.
    #[must_use]
    pub const fn leaf(pane_id: PaneId) -> Self {
        Self::Leaf(pane_id)
    }

    /// Returns `true` if `pane_id` appears anywhere in this subtree (within [`MAX_SPLIT_DEPTH`]).
    #[must_use]
    pub fn contains_pane(&self, pane_id: PaneId) -> bool {
        self.contains_pane_depth(pane_id, 0)
    }

    fn contains_pane_depth(&self, pane_id: PaneId, depth: usize) -> bool {
        if depth > MAX_SPLIT_DEPTH {
            return false;
        }
        match self {
            Self::Leaf(id) => *id == pane_id,
            Self::Split { first, second, .. } => {
                first.contains_pane_depth(pane_id, depth + 1)
                    || second.contains_pane_depth(pane_id, depth + 1)
            }
        }
    }

    /// Counts the total number of pane leaves in this subtree (within [`MAX_SPLIT_DEPTH`]).
    #[must_use]
    pub fn pane_count(&self) -> usize {
        self.pane_count_depth(0)
    }

    fn pane_count_depth(&self, depth: usize) -> usize {
        if depth > MAX_SPLIT_DEPTH {
            return 0;
        }
        match self {
            Self::Leaf(_) => 1,
            Self::Split { first, second, .. } => first
                .pane_count_depth(depth + 1)
                .saturating_add(second.pane_count_depth(depth + 1)),
        }
    }

    /// Collects all pane IDs in deterministic left-to-right / top-to-bottom order.
    #[must_use]
    pub fn pane_ids(&self) -> Vec<PaneId> {
        let mut out = Vec::with_capacity(self.pane_count().min(1024));
        self.collect_pane_ids(&mut out, 0);
        out
    }

    fn collect_pane_ids(&self, out: &mut Vec<PaneId>, depth: usize) {
        if depth > MAX_SPLIT_DEPTH {
            return;
        }
        match self {
            Self::Leaf(id) => out.push(*id),
            Self::Split { first, second, .. } => {
                first.collect_pane_ids(out, depth + 1);
                second.collect_pane_ids(out, depth + 1);
            }
        }
    }

    /// Returns the first leaf in pre-order traversal.
    #[must_use]
    pub fn first_leaf(&self) -> PaneId {
        let mut current = self;
        while let Self::Split { first, .. } = current {
            current = first.as_ref();
        }
        match current {
            Self::Leaf(id) => *id,
            Self::Split { .. } => PaneId(0),
        }
    }

    /// Returns the last leaf in pre-order traversal.
    #[must_use]
    pub fn last_leaf(&self) -> PaneId {
        let mut current = self;
        while let Self::Split { second, .. } = current {
            current = second.as_ref();
        }
        match current {
            Self::Leaf(id) => *id,
            Self::Split { .. } => PaneId(0),
        }
    }

    /// Splits `target` along `axis`, placing `target` in `first` and `new_pane` in `second`.
    pub fn split_pane(
        &mut self,
        target: PaneId,
        axis: SplitAxis,
        new_pane: PaneId,
    ) -> Result<(), LayoutError> {
        if self.contains_pane(new_pane) {
            return Err(LayoutError::DuplicatePane(new_pane));
        }
        if self.split_pane_inner(target, axis, new_pane, 0)? {
            Ok(())
        } else {
            Err(LayoutError::PaneNotFound(target))
        }
    }

    fn split_pane_inner(
        &mut self,
        target: PaneId,
        axis: SplitAxis,
        new_pane: PaneId,
        depth: usize,
    ) -> Result<bool, LayoutError> {
        if depth > MAX_SPLIT_DEPTH {
            return Err(LayoutError::MaxSplitDepthExceeded);
        }
        match self {
            Self::Leaf(id) if *id == target => {
                if depth >= MAX_SPLIT_DEPTH {
                    return Err(LayoutError::MaxSplitDepthExceeded);
                }
                *self = Self::Split {
                    axis,
                    ratio: DEFAULT_SPLIT_RATIO,
                    first: Box::new(Self::Leaf(target)),
                    second: Box::new(Self::Leaf(new_pane)),
                };
                Ok(true)
            }
            Self::Leaf(_) => Ok(false),
            Self::Split { first, second, .. } => {
                if first.split_pane_inner(target, axis, new_pane, depth + 1)? {
                    return Ok(true);
                }
                second.split_pane_inner(target, axis, new_pane, depth + 1)
            }
        }
    }

    fn remove_leaf(&mut self, target: PaneId) -> RemoveLeafResult {
        self.remove_leaf_depth(target, 0)
    }

    fn remove_leaf_depth(&mut self, target: PaneId, depth: usize) -> RemoveLeafResult {
        if depth > MAX_SPLIT_DEPTH {
            return RemoveLeafResult::NotFound;
        }
        let promote_side = match self {
            Self::Leaf(id) => {
                return if *id == target {
                    RemoveLeafResult::RemovedSelf
                } else {
                    RemoveLeafResult::NotFound
                };
            }
            Self::Split { first, second, .. } => {
                if matches!(first.as_ref(), Self::Leaf(id) if *id == target) {
                    Some(SplitBranch::Second)
                } else if matches!(second.as_ref(), Self::Leaf(id) if *id == target) {
                    Some(SplitBranch::First)
                } else {
                    match first.remove_leaf_depth(target, depth + 1) {
                        RemoveLeafResult::NotFound => {
                            return second.remove_leaf_depth(target, depth + 1);
                        }
                        other => return other,
                    }
                }
            }
        };

        if let Some(surviving) = promote_side {
            let old = core::mem::replace(self, Self::Leaf(target));
            if let Self::Split { first, second, .. } = old {
                let (promoted, neighbor) = match surviving {
                    SplitBranch::First => {
                        let neighbor = first.last_leaf();
                        (*first, neighbor)
                    }
                    SplitBranch::Second => {
                        let neighbor = second.first_leaf();
                        (*second, neighbor)
                    }
                };
                *self = promoted;
                return RemoveLeafResult::Removed {
                    promoted_neighbor: neighbor,
                };
            }
        }

        RemoveLeafResult::NotFound
    }

    /// Updates the split ratio at `path`, clamping to `0.15..=0.85` and rejecting non-finite floats.
    pub fn set_split_ratio(
        &mut self,
        path: &[SplitBranch],
        ratio: f32,
    ) -> Result<f32, LayoutError> {
        if !ratio.is_finite() {
            return Err(LayoutError::InvalidRatio(ratio));
        }
        let clamped = ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
        let mut current = self;
        for branch in path {
            match current {
                Self::Split { first, second, .. } => {
                    current = match branch {
                        SplitBranch::First => first.as_mut(),
                        SplitBranch::Second => second.as_mut(),
                    };
                }
                Self::Leaf(_) => return Err(LayoutError::InvalidSplitPath),
            }
        }
        match current {
            Self::Split { ratio: slot, .. } => {
                *slot = clamped;
                Ok(clamped)
            }
            Self::Leaf(_) => Err(LayoutError::InvalidSplitPath),
        }
    }

    /// Returns the split ratio stored at `path`, if `path` addresses an internal `Split` node.
    #[must_use]
    pub fn split_ratio(&self, path: &[SplitBranch]) -> Option<f32> {
        let mut current = self;
        for branch in path {
            match current {
                Self::Split { first, second, .. } => {
                    current = match branch {
                        SplitBranch::First => first.as_ref(),
                        SplitBranch::Second => second.as_ref(),
                    };
                }
                Self::Leaf(_) => return None,
            }
        }
        match current {
            Self::Split { ratio, .. } => Some(*ratio),
            Self::Leaf(_) => None,
        }
    }

    /// Computes exact, non-overlapping geometric rectangles tiling `viewport`.
    pub fn compute_pane_rects(&self, viewport: LayoutRect) -> Result<Vec<PaneRect>, LayoutError> {
        if !viewport.is_valid_viewport() {
            return Err(LayoutError::InvalidViewportRect);
        }
        let mut rects = Vec::with_capacity(self.pane_count().min(1024));
        self.compute_pane_rects_into(viewport, 0, &mut rects)?;
        Ok(rects)
    }

    fn compute_pane_rects_into(
        &self,
        rect: LayoutRect,
        depth: usize,
        out: &mut Vec<PaneRect>,
    ) -> Result<(), LayoutError> {
        if depth > MAX_SPLIT_DEPTH {
            return Err(LayoutError::MaxSplitDepthExceeded);
        }
        match self {
            Self::Leaf(pane_id) => {
                out.push(PaneRect {
                    pane_id: *pane_id,
                    rect,
                });
                Ok(())
            }
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                if !ratio.is_finite() {
                    return Err(LayoutError::InvalidRatio(*ratio));
                }
                let r = ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
                let (first_rect, second_rect) = match axis {
                    SplitAxis::Horizontal => {
                        let first_w = rect.width * r;
                        let second_w = rect.width - first_w;
                        (
                            LayoutRect::new(rect.x, rect.y, first_w, rect.height),
                            LayoutRect::new(rect.x + first_w, rect.y, second_w, rect.height),
                        )
                    }
                    SplitAxis::Vertical => {
                        let first_h = rect.height * r;
                        let second_h = rect.height - first_h;
                        (
                            LayoutRect::new(rect.x, rect.y, rect.width, first_h),
                            LayoutRect::new(rect.x, rect.y + first_h, rect.width, second_h),
                        )
                    }
                };
                first.compute_pane_rects_into(first_rect, depth + 1, out)?;
                second.compute_pane_rects_into(second_rect, depth + 1, out)?;
                Ok(())
            }
        }
    }

    /// Verifies structural invariants: unique pane IDs, bounded depth, and valid finite ratios in `0.15..=0.85`.
    #[must_use]
    pub fn invariants_hold(&self) -> bool {
        let mut seen = BTreeSet::new();
        self.check_invariants_inner(&mut seen, 0)
    }

    fn check_invariants_inner(&self, seen: &mut BTreeSet<PaneId>, depth: usize) -> bool {
        if depth > MAX_SPLIT_DEPTH {
            return false;
        }
        match self {
            Self::Leaf(id) => seen.insert(*id),
            Self::Split {
                ratio,
                first,
                second,
                ..
            } => {
                ratio.is_finite()
                    && *ratio >= MIN_SPLIT_RATIO
                    && *ratio <= MAX_SPLIT_RATIO
                    && first.check_invariants_inner(seen, depth + 1)
                    && second.check_invariants_inner(seen, depth + 1)
            }
        }
    }
}

/// State of a single workspace tab owning a binary split tree of terminal panes.
#[derive(Debug, Clone, PartialEq)]
pub struct TabState {
    pub id: TabId,
    pub title: String,
    pub root: SplitNode,
    pub active_pane: PaneId,
    pub pinned: bool,
    pub cursor_state: CursorState,
}

impl TabState {
    /// Creates a new unpinned idle tab containing a single pane.
    #[must_use]
    pub fn new(id: TabId, title: impl Into<String>, initial_pane: PaneId) -> Self {
        Self {
            id,
            title: title.into(),
            root: SplitNode::leaf(initial_pane),
            active_pane: initial_pane,
            pinned: false,
            cursor_state: CursorState::Idle,
        }
    }

    /// Splits `target` along `axis`, inserts `new_pane`, and focuses `new_pane`.
    pub fn split_pane(
        &mut self,
        target: PaneId,
        axis: SplitAxis,
        new_pane: PaneId,
    ) -> Result<(), LayoutError> {
        self.root.split_pane(target, axis, new_pane)?;
        self.active_pane = new_pane;
        Ok(())
    }

    /// Updates the split ratio at `path`, clamping to `0.15..=0.85` and rejecting non-finite values.
    pub fn set_split_ratio(
        &mut self,
        path: &[SplitBranch],
        ratio: f32,
    ) -> Result<f32, LayoutError> {
        self.root.set_split_ratio(path, ratio)
    }

    /// Computes exact geometric pane rectangles for this tab inside `viewport`.
    pub fn compute_pane_rects(&self, viewport: LayoutRect) -> Result<Vec<PaneRect>, LayoutError> {
        self.root.compute_pane_rects(viewport)
    }

    /// Moves focus from `active_pane` to the closest overlapping neighbor in `direction`
    /// using normalized unit coordinates.
    pub fn focus_direction(&mut self, direction: SplitDirection) -> Option<PaneId> {
        self.focus_direction_in(direction, LayoutRect::UNIT)
    }

    /// Moves focus from `active_pane` to the closest overlapping neighbor in `direction`
    /// within `viewport`.
    pub fn focus_direction_in(
        &mut self,
        direction: SplitDirection,
        viewport: LayoutRect,
    ) -> Option<PaneId> {
        let rects = self.root.compute_pane_rects(viewport).ok()?;
        let active = rects.iter().find(|p| p.pane_id == self.active_pane)?;
        let eps_x = 1e-4 * viewport.width;
        let eps_y = 1e-4 * viewport.height;

        let mut best: Option<(f32, f32, PaneId)> = None;
        for candidate in &rects {
            if candidate.pane_id == active.pane_id {
                continue;
            }
            let metrics =
                directional_candidate(active.rect, candidate.rect, direction, eps_x, eps_y);
            if let Some((primary_dist, secondary_dist)) = metrics {
                let candidate_key = (primary_dist, secondary_dist, candidate.pane_id);
                let replace = match best {
                    None => true,
                    Some(current) => compare_candidate_keys(candidate_key, current).is_lt(),
                };
                if replace {
                    best = Some(candidate_key);
                }
            }
        }

        if let Some((_, _, next_pane)) = best {
            self.active_pane = next_pane;
            Some(next_pane)
        } else {
            None
        }
    }
}

fn directional_candidate(
    active: LayoutRect,
    candidate: LayoutRect,
    direction: SplitDirection,
    eps_x: f32,
    eps_y: f32,
) -> Option<(f32, f32)> {
    match direction {
        SplitDirection::Right => {
            if candidate.x < active.right() - eps_x {
                return None;
            }
            let overlap = active.bottom().min(candidate.bottom()) - active.y.max(candidate.y);
            if overlap <= eps_y {
                return None;
            }
            let primary = (candidate.x - active.right()).max(0.0);
            let secondary = (candidate.center_y() - active.center_y()).abs();
            Some((primary, secondary))
        }
        SplitDirection::Left => {
            if candidate.right() > active.x + eps_x {
                return None;
            }
            let overlap = active.bottom().min(candidate.bottom()) - active.y.max(candidate.y);
            if overlap <= eps_y {
                return None;
            }
            let primary = (active.x - candidate.right()).max(0.0);
            let secondary = (candidate.center_y() - active.center_y()).abs();
            Some((primary, secondary))
        }
        SplitDirection::Down => {
            if candidate.y < active.bottom() - eps_y {
                return None;
            }
            let overlap = active.right().min(candidate.right()) - active.x.max(candidate.x);
            if overlap <= eps_x {
                return None;
            }
            let primary = (candidate.y - active.bottom()).max(0.0);
            let secondary = (candidate.center_x() - active.center_x()).abs();
            Some((primary, secondary))
        }
        SplitDirection::Up => {
            if candidate.bottom() > active.y + eps_y {
                return None;
            }
            let overlap = active.right().min(candidate.right()) - active.x.max(candidate.x);
            if overlap <= eps_x {
                return None;
            }
            let primary = (active.y - candidate.bottom()).max(0.0);
            let secondary = (candidate.center_x() - active.center_x()).abs();
            Some((primary, secondary))
        }
    }
}

fn compare_candidate_keys(a: (f32, f32, PaneId), b: (f32, f32, PaneId)) -> core::cmp::Ordering {
    a.0.total_cmp(&b.0)
        .then_with(|| a.1.total_cmp(&b.1))
        .then_with(|| a.2.cmp(&b.2))
}

/// Workspace project entry grouping related tabs under a directory root.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectState {
    pub id: ProjectId,
    pub name: String,
    pub root_path: PathBuf,
    pub tabs: Vec<TabState>,
    pub active_tab: TabId,
}

impl ProjectState {
    /// Returns the active tab inside this project, if present.
    #[must_use]
    pub fn active_tab(&self) -> Option<&TabState> {
        self.tabs.iter().find(|t| t.id == self.active_tab)
    }

    /// Returns a mutable reference to the active tab inside this project, if present.
    pub fn active_tab_mut(&mut self) -> Option<&mut TabState> {
        let active_id = self.active_tab;
        self.tabs.iter_mut().find(|t| t.id == active_id)
    }
}

/// Top-level workspace tree managing projects, tabs, and binary pane split trees.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorkspaceTree {
    projects: Vec<ProjectState>,
    active_project: Option<ProjectId>,
}

impl WorkspaceTree {
    /// Creates an empty workspace tree.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            projects: Vec::new(),
            active_project: None,
        }
    }

    /// Returns all projects in sidebar order.
    #[must_use]
    pub fn projects(&self) -> &[ProjectState] {
        &self.projects
    }

    /// Returns the currently active project ID.
    #[must_use]
    pub const fn active_project_id(&self) -> Option<ProjectId> {
        self.active_project
    }

    /// Returns a reference to the active project.
    #[must_use]
    pub fn active_project(&self) -> Option<&ProjectState> {
        let active_id = self.active_project?;
        self.projects.iter().find(|p| p.id == active_id)
    }

    /// Returns a mutable reference to the active project.
    pub fn active_project_mut(&mut self) -> Option<&mut ProjectState> {
        let active_id = self.active_project?;
        self.projects.iter_mut().find(|p| p.id == active_id)
    }

    /// Returns the active tab of the active project.
    #[must_use]
    pub fn active_tab(&self) -> Option<&TabState> {
        self.active_project()?.active_tab()
    }

    /// Returns a mutable reference to the active tab of the active project.
    pub fn active_tab_mut(&mut self) -> Option<&mut TabState> {
        self.active_project_mut()?.active_tab_mut()
    }

    /// Returns the currently focused pane ID across the workspace.
    #[must_use]
    pub fn active_pane(&self) -> Option<PaneId> {
        self.active_tab().map(|t| t.active_pane)
    }

    /// Returns `true` if `pane_id` exists in any project/tab.
    #[must_use]
    pub fn contains_pane(&self, pane_id: PaneId) -> bool {
        self.projects
            .iter()
            .any(|p| p.tabs.iter().any(|t| t.root.contains_pane(pane_id)))
    }

    /// Returns `true` if `tab_id` exists in any project.
    #[must_use]
    pub fn contains_tab(&self, tab_id: TabId) -> bool {
        self.projects
            .iter()
            .any(|p| p.tabs.iter().any(|t| t.id == tab_id))
    }

    /// Adds a new project initialized with a single tab and single pane, and activates it.
    pub fn add_project(
        &mut self,
        id: ProjectId,
        name: impl Into<String>,
        root_path: impl Into<PathBuf>,
        initial_tab_id: TabId,
        initial_tab_title: impl Into<String>,
        initial_pane: PaneId,
    ) -> Result<(), LayoutError> {
        if self.projects.iter().any(|p| p.id == id) {
            return Err(LayoutError::DuplicateProject(id));
        }
        if self.contains_tab(initial_tab_id) {
            return Err(LayoutError::DuplicateTab(initial_tab_id));
        }
        if self.contains_pane(initial_pane) {
            return Err(LayoutError::DuplicatePane(initial_pane));
        }

        let tab = TabState::new(initial_tab_id, initial_tab_title, initial_pane);
        self.projects.push(ProjectState {
            id,
            name: name.into(),
            root_path: root_path.into(),
            tabs: vec![tab],
            active_tab: initial_tab_id,
        });
        self.active_project = Some(id);
        Ok(())
    }

    /// Adds a new single-pane tab to `project_id` and makes it active.
    pub fn add_tab(
        &mut self,
        project_id: ProjectId,
        tab_id: TabId,
        title: impl Into<String>,
        initial_pane: PaneId,
    ) -> Result<(), LayoutError> {
        if self.contains_tab(tab_id) {
            return Err(LayoutError::DuplicateTab(tab_id));
        }
        if self.contains_pane(initial_pane) {
            return Err(LayoutError::DuplicatePane(initial_pane));
        }
        let project = self
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        project
            .tabs
            .push(TabState::new(tab_id, title, initial_pane));
        project.active_tab = tab_id;
        self.active_project = Some(project_id);
        Ok(())
    }

    /// Switches focus to `project_id`.
    pub fn select_project(&mut self, project_id: ProjectId) -> Result<(), LayoutError> {
        if !self.projects.iter().any(|p| p.id == project_id) {
            return Err(LayoutError::ProjectNotFound(project_id));
        }
        self.active_project = Some(project_id);
        Ok(())
    }

    /// Switches focus to `tab_id` inside `project_id`.
    pub fn select_tab(&mut self, project_id: ProjectId, tab_id: TabId) -> Result<(), LayoutError> {
        let project = self
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        if !project.tabs.iter().any(|t| t.id == tab_id) {
            return Err(LayoutError::TabNotFound(tab_id));
        }
        project.active_tab = tab_id;
        self.active_project = Some(project_id);
        Ok(())
    }

    /// Switches focus directly to `pane_id`, activating its owning project and tab.
    pub fn select_pane(&mut self, pane_id: PaneId) -> Result<(), LayoutError> {
        for project in &mut self.projects {
            for tab in &mut project.tabs {
                if tab.root.contains_pane(pane_id) {
                    tab.active_pane = pane_id;
                    project.active_tab = tab.id;
                    self.active_project = Some(project.id);
                    return Ok(());
                }
            }
        }
        Err(LayoutError::PaneNotFound(pane_id))
    }

    /// Splits `target` along `axis` with `new_pane` and focuses `new_pane`.
    pub fn split_pane(
        &mut self,
        target: PaneId,
        axis: SplitAxis,
        new_pane: PaneId,
    ) -> Result<(), LayoutError> {
        if self.contains_pane(new_pane) {
            return Err(LayoutError::DuplicatePane(new_pane));
        }
        for project in &mut self.projects {
            for tab in &mut project.tabs {
                if tab.root.contains_pane(target) {
                    tab.split_pane(target, axis, new_pane)?;
                    project.active_tab = tab.id;
                    self.active_project = Some(project.id);
                    return Ok(());
                }
            }
        }
        Err(LayoutError::PaneNotFound(target))
    }

    /// Removes `target` from its split tree, promotes its sibling automatically (zero
    /// degenerate empty splits), updates `active_pane` to a surviving neighbor, or removes
    /// the empty tab cleanly if `target` was the last pane in that tab.
    pub fn close_pane(&mut self, target: PaneId) -> Result<ClosePaneOutcome, LayoutError> {
        let mut location: Option<(usize, usize)> = None;
        'outer: for (p_idx, project) in self.projects.iter().enumerate() {
            for (t_idx, tab) in project.tabs.iter().enumerate() {
                if tab.root.contains_pane(target) {
                    location = Some((p_idx, t_idx));
                    break 'outer;
                }
            }
        }
        let Some((p_idx, t_idx)) = location else {
            return Err(LayoutError::PaneNotFound(target));
        };

        let (project_id, tab_id, outcome) = {
            let project = self
                .projects
                .get_mut(p_idx)
                .ok_or(LayoutError::PaneNotFound(target))?;
            let project_id = project.id;
            let tab = project
                .tabs
                .get_mut(t_idx)
                .ok_or(LayoutError::PaneNotFound(target))?;
            let tab_id = tab.id;
            let outcome = tab.root.remove_leaf(target);
            (project_id, tab_id, outcome)
        };

        match outcome {
            RemoveLeafResult::NotFound => Err(LayoutError::PaneNotFound(target)),
            RemoveLeafResult::Removed { promoted_neighbor } => {
                let tab = self
                    .projects
                    .get_mut(p_idx)
                    .and_then(|p| p.tabs.get_mut(t_idx))
                    .ok_or(LayoutError::PaneNotFound(target))?;
                if tab.active_pane == target || !tab.root.contains_pane(tab.active_pane) {
                    tab.active_pane = promoted_neighbor;
                }
                let new_active_pane = tab.active_pane;
                Ok(ClosePaneOutcome::Promoted {
                    project_id,
                    tab_id,
                    new_active_pane,
                })
            }
            RemoveLeafResult::RemovedSelf => {
                {
                    let project = self
                        .projects
                        .get_mut(p_idx)
                        .ok_or(LayoutError::ProjectNotFound(project_id))?;
                    if t_idx < project.tabs.len() {
                        project.tabs.remove(t_idx);
                    }

                    if !project.tabs.is_empty() {
                        if project.active_tab == tab_id {
                            let fallback_idx = t_idx.min(project.tabs.len().saturating_sub(1));
                            if let Some(fallback_tab) = project.tabs.get(fallback_idx) {
                                project.active_tab = fallback_tab.id;
                            }
                        }
                        let new_active_tab = project.active_tab;
                        let new_active_pane = project.active_tab().map(|t| t.active_pane);
                        return Ok(ClosePaneOutcome::TabClosed {
                            project_id,
                            closed_tab: tab_id,
                            new_active_tab: Some(new_active_tab),
                            new_active_pane,
                        });
                    }
                }

                if p_idx < self.projects.len() {
                    self.projects.remove(p_idx);
                }

                if self.projects.is_empty() {
                    self.active_project = None;
                    Ok(ClosePaneOutcome::TabClosed {
                        project_id,
                        closed_tab: tab_id,
                        new_active_tab: None,
                        new_active_pane: None,
                    })
                } else {
                    if self.active_project == Some(project_id) {
                        let fallback_p = p_idx.min(self.projects.len().saturating_sub(1));
                        self.active_project = self.projects.get(fallback_p).map(|p| p.id);
                    }
                    let new_active_tab = self.active_tab().map(|t| t.id);
                    let new_active_pane = self.active_pane();
                    Ok(ClosePaneOutcome::TabClosed {
                        project_id,
                        closed_tab: tab_id,
                        new_active_tab,
                        new_active_pane,
                    })
                }
            }
        }
    }

    /// Updates a split ratio on the currently active tab (`0.15..=0.85`, rejects `NaN`/infinite).
    pub fn set_split_ratio(
        &mut self,
        path: &[SplitBranch],
        ratio: f32,
    ) -> Result<f32, LayoutError> {
        let tab = self.active_tab_mut().ok_or(LayoutError::NoActiveTab)?;
        tab.set_split_ratio(path, ratio)
    }

    /// Updates a split ratio on a specific tab (`0.15..=0.85`, rejects `NaN`/infinite).
    pub fn set_tab_split_ratio(
        &mut self,
        tab_id: TabId,
        path: &[SplitBranch],
        ratio: f32,
    ) -> Result<f32, LayoutError> {
        for project in &mut self.projects {
            if let Some(tab) = project.tabs.iter_mut().find(|t| t.id == tab_id) {
                return tab.set_split_ratio(path, ratio);
            }
        }
        Err(LayoutError::TabNotFound(tab_id))
    }

    /// Computes exact geometric pane rectangles for the currently active tab inside `viewport`.
    pub fn compute_pane_rects(&self, viewport: LayoutRect) -> Result<Vec<PaneRect>, LayoutError> {
        let tab = self.active_tab().ok_or(LayoutError::NoActiveTab)?;
        tab.compute_pane_rects(viewport)
    }

    /// Moves focus inside the active tab to the closest overlapping neighbor in `direction`.
    pub fn focus_direction(&mut self, direction: SplitDirection) -> Option<PaneId> {
        self.active_tab_mut()?.focus_direction(direction)
    }

    /// Moves focus inside the active tab to the closest overlapping neighbor in `direction`
    /// using explicit `viewport` dimensions.
    pub fn focus_direction_in(
        &mut self,
        direction: SplitDirection,
        viewport: LayoutRect,
    ) -> Option<PaneId> {
        self.active_tab_mut()?
            .focus_direction_in(direction, viewport)
    }

    /// Validates all structural invariants across projects, tabs, active pointers, and split trees.
    #[must_use]
    pub fn invariants_hold(&self) -> bool {
        let mut seen_projects = BTreeSet::new();
        let mut seen_tabs = BTreeSet::new();
        let mut seen_panes = BTreeSet::new();

        if let Some(active_p) = self.active_project
            && !self.projects.iter().any(|p| p.id == active_p)
        {
            return false;
        }
        if self.active_project.is_none() && !self.projects.is_empty() {
            return false;
        }

        for project in &self.projects {
            if !seen_projects.insert(project.id) {
                return false;
            }
            if project.tabs.is_empty() {
                return false;
            }
            if !project.tabs.iter().any(|t| t.id == project.active_tab) {
                return false;
            }
            for tab in &project.tabs {
                if !seen_tabs.insert(tab.id) {
                    return false;
                }
                if !tab.root.invariants_hold() {
                    return false;
                }
                if !tab.root.contains_pane(tab.active_pane) {
                    return false;
                }
                for pane_id in tab.root.pane_ids() {
                    if !seen_panes.insert(pane_id) {
                        return false;
                    }
                }
            }
        }

        true
    }
}
