use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use termoth_protocol::PaneId;
use termoth_theme::{CursorState, WorkspaceColor};
use thiserror::Error;

/// Minimum allowed split ratio (`15%`).
pub const MIN_SPLIT_RATIO: f32 = 0.15;

/// Maximum allowed split ratio (`85%`).
pub const MAX_SPLIT_RATIO: f32 = 0.85;

/// Default ratio when creating a new binary split (`50%`).
pub const DEFAULT_SPLIT_RATIO: f32 = 0.50;

/// Maximum permitted nesting depth of a [`SplitNode`] tree (guards recursive traversals).
pub const MAX_SPLIT_DEPTH: usize = 64;

/// Maximum permitted Unicode scalar count for custom project, tab, or pane names.
pub const MAX_WORKSPACE_NAME_CHARS: usize = 128;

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
    #[error("workspace name must not be empty")]
    InvalidName,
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
    MaxDepthExceeded,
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

    fn rename_leaf(&mut self, old: PaneId, new_pane: PaneId) -> Result<(), LayoutError> {
        if self.exceeds_max_depth() {
            return Err(LayoutError::MaxSplitDepthExceeded);
        }
        match self {
            Self::Leaf(id) if *id == old => *id = new_pane,
            Self::Leaf(_) => {}
            Self::Split { first, second, .. } => {
                first.rename_leaf(old, new_pane)?;
                second.rename_leaf(old, new_pane)?;
            }
        }
        Ok(())
    }

    fn exceeds_max_depth(&self) -> bool {
        self.exceeds_max_depth_at(0)
    }

    fn exceeds_max_depth_at(&self, depth: usize) -> bool {
        if depth > MAX_SPLIT_DEPTH {
            return true;
        }
        match self {
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.exceeds_max_depth_at(depth + 1) || second.exceeds_max_depth_at(depth + 1)
            }
        }
    }

    fn remove_leaf(&mut self, target: PaneId) -> RemoveLeafResult {
        if self.exceeds_max_depth() {
            return RemoveLeafResult::MaxDepthExceeded;
        }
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

    /// Atomically swaps the positions of two leaf panes inside this split tree.
    ///
    /// Validates `MAX_SPLIT_DEPTH` and leaf membership before mutating any node so
    /// errors leave the tree completely unchanged.
    pub fn swap_panes(&mut self, pane_a: PaneId, pane_b: PaneId) -> Result<(), LayoutError> {
        if self.exceeds_max_depth() {
            return Err(LayoutError::MaxSplitDepthExceeded);
        }
        if !self.contains_pane(pane_a) {
            return Err(LayoutError::PaneNotFound(pane_a));
        }
        if !self.contains_pane(pane_b) {
            return Err(LayoutError::PaneNotFound(pane_b));
        }
        if pane_a == pane_b {
            return Ok(());
        }
        self.swap_panes_depth(pane_a, pane_b, 0)
    }

    fn swap_panes_depth(
        &mut self,
        pane_a: PaneId,
        pane_b: PaneId,
        depth: usize,
    ) -> Result<(), LayoutError> {
        if depth > MAX_SPLIT_DEPTH {
            return Err(LayoutError::MaxSplitDepthExceeded);
        }
        match self {
            Self::Leaf(id) => {
                if *id == pane_a {
                    *id = pane_b;
                } else if *id == pane_b {
                    *id = pane_a;
                }
                Ok(())
            }
            Self::Split { first, second, .. } => {
                first.swap_panes_depth(pane_a, pane_b, depth + 1)?;
                second.swap_panes_depth(pane_a, pane_b, depth + 1)
            }
        }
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
    pub custom_title: Option<String>,
    pub root: SplitNode,
    pub active_pane: PaneId,
    pub pinned: bool,
    pub zoomed_pane: Option<PaneId>,
    pub pane_titles: BTreeMap<PaneId, String>,
    pub cursor_state: CursorState,
}

impl TabState {
    /// Creates a new unpinned idle tab containing a single pane.
    #[must_use]
    pub fn new(id: TabId, title: impl Into<String>, initial_pane: PaneId) -> Self {
        let raw_title = title.into();
        Self {
            id,
            title: sanitize_label_text(&raw_title, MAX_WORKSPACE_NAME_CHARS).unwrap_or_default(),
            custom_title: None,
            root: SplitNode::leaf(initial_pane),
            active_pane: initial_pane,
            pinned: false,
            zoomed_pane: None,
            pane_titles: BTreeMap::new(),
            cursor_state: CursorState::Idle,
        }
    }

    /// Returns the number of terminal panes inside this tab.
    #[must_use]
    pub fn pane_count(&self) -> usize {
        self.root.pane_count()
    }

    /// Splits `target` along `axis`, inserts `new_pane`, clears active zoom, and focuses `new_pane`.
    pub fn split_pane(
        &mut self,
        target: PaneId,
        axis: SplitAxis,
        new_pane: PaneId,
    ) -> Result<(), LayoutError> {
        self.root.split_pane(target, axis, new_pane)?;
        self.active_pane = new_pane;
        self.zoomed_pane = None;
        Ok(())
    }

    fn take_leaf_over(&mut self, old: PaneId, new_pane: PaneId) -> Result<(), LayoutError> {
        self.root.rename_leaf(old, new_pane)?;
        if self.active_pane == old {
            self.active_pane = new_pane;
        }
        if self.zoomed_pane == Some(old) {
            self.zoomed_pane = Some(new_pane);
        }
        if let Some(title) = self.pane_titles.remove(&old) {
            self.pane_titles.insert(new_pane, title);
        }
        Ok(())
    }

    /// Swaps two leaf panes in place, clearing `zoomed_pane` if either swapped pane was zoomed.
    pub fn swap_panes(&mut self, pane_a: PaneId, pane_b: PaneId) -> Result<(), LayoutError> {
        self.root.swap_panes(pane_a, pane_b)?;
        if pane_a != pane_b
            && self
                .zoomed_pane
                .is_some_and(|zoomed| zoomed == pane_a || zoomed == pane_b)
        {
            self.zoomed_pane = None;
        }
        Ok(())
    }

    /// Toggles zoom state for `pane_id`, focusing it when zooming in.
    ///
    /// Single-pane tabs cannot be zoomed; returns `Ok(None)` without mutating zoom state.
    pub fn toggle_zoom_pane(&mut self, pane_id: PaneId) -> Result<Option<PaneId>, LayoutError> {
        if !self.root.contains_pane(pane_id) {
            return Err(LayoutError::PaneNotFound(pane_id));
        }
        if self.pane_count() <= 1 {
            self.zoomed_pane = None;
            return Ok(None);
        }
        if self.zoomed_pane == Some(pane_id) {
            self.zoomed_pane = None;
        } else {
            self.zoomed_pane = Some(pane_id);
            self.active_pane = pane_id;
        }
        Ok(self.zoomed_pane)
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
    ///
    /// When a pane is zoomed, returns that single pane filling the entire `viewport`.
    pub fn compute_pane_rects(&self, viewport: LayoutRect) -> Result<Vec<PaneRect>, LayoutError> {
        if let Some(zoomed) = self.zoomed_pane
            && self.root.contains_pane(zoomed)
        {
            if !viewport.is_valid_viewport() {
                return Err(LayoutError::InvalidViewportRect);
            }
            return Ok(vec![PaneRect {
                pane_id: zoomed,
                rect: viewport,
            }]);
        }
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
        let rects = self.compute_pane_rects(viewport).ok()?;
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
    pub color: WorkspaceColor,
    pub collapsed: bool,
    pub tabs: Vec<TabState>,
    pub active_tab: TabId,
    /// Stays when its last tab closes, because other tabs of it are still to appear.
    pub kept_when_empty: bool,
}

impl ProjectState {
    /// Creates a new expanded workspace project initialized with [`WorkspaceColor::Default`].
    #[must_use]
    pub fn new(
        id: ProjectId,
        name: impl Into<String>,
        root_path: impl Into<PathBuf>,
        initial_tab: TabState,
    ) -> Self {
        let active_tab = initial_tab.id;
        let raw_name = name.into();
        Self {
            id,
            name: sanitize_label_text(&raw_name, MAX_WORKSPACE_NAME_CHARS).unwrap_or_default(),
            root_path: root_path.into(),
            color: WorkspaceColor::Default,
            collapsed: false,
            tabs: vec![initial_tab],
            active_tab,
            kept_when_empty: false,
        }
    }

    /// Returns the number of pinned tabs in this project.
    #[must_use]
    pub fn pinned_tab_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.pinned).count()
    }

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

    /// Takes out the tab at `index`. If it was active, the tab now in its place takes over.
    fn remove_tab(&mut self, index: usize) -> TabState {
        let tab = self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.active_tab = TabId(0);
        } else if self.active_tab == tab.id
            && let Some(next) = self.tabs.get(index.min(self.tabs.len() - 1))
        {
            self.active_tab = next.id;
        }
        tab
    }

    /// Puts `tab` as close to `index` as pinned-first allows.
    fn insert_tab(&mut self, tab: TabState, index: usize) {
        let pinned_count = self.pinned_tab_count();
        let index = if tab.pinned {
            index.min(pinned_count)
        } else {
            index.clamp(pinned_count, self.tabs.len())
        };
        self.tabs.insert(index, tab);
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
        self.projects
            .push(ProjectState::new(id, name, root_path, tab));
        self.active_project = Some(id);
        Ok(())
    }

    /// Adds a project with no tabs. It becomes active only if no project is.
    pub fn add_empty_project(
        &mut self,
        id: ProjectId,
        name: impl Into<String>,
        root_path: impl Into<PathBuf>,
    ) -> Result<(), LayoutError> {
        if self.projects.iter().any(|p| p.id == id) {
            return Err(LayoutError::DuplicateProject(id));
        }
        let placeholder = TabState::new(TabId(0), "", PaneId(0));
        let mut project = ProjectState::new(id, name, root_path, placeholder);
        project.tabs.clear();
        self.projects.push(project);
        self.active_project.get_or_insert(id);
        Ok(())
    }

    /// Says which workspaces stay when their last tab closes.
    pub fn keep_when_empty(&mut self, kept: impl Fn(ProjectId) -> bool) {
        for project in &mut self.projects {
            project.kept_when_empty = kept(project.id);
        }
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
    ///
    /// Clears `zoomed_pane` when focusing a different pane inside a zoomed tab.
    pub fn select_pane(&mut self, pane_id: PaneId) -> Result<(), LayoutError> {
        for project in &mut self.projects {
            for tab in &mut project.tabs {
                if tab.root.contains_pane(pane_id) {
                    tab.active_pane = pane_id;
                    if tab.zoomed_pane.is_some_and(|zoomed| zoomed != pane_id) {
                        tab.zoomed_pane = None;
                    }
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

    /// Puts `new_pane` exactly where `old` is: same tab, split and focus.
    pub fn replace_pane(&mut self, old: PaneId, new_pane: PaneId) -> Result<(), LayoutError> {
        if self.contains_pane(new_pane) {
            return Err(LayoutError::DuplicatePane(new_pane));
        }
        let tab = self
            .projects
            .iter_mut()
            .flat_map(|project| &mut project.tabs)
            .find(|tab| tab.root.contains_pane(old))
            .ok_or(LayoutError::PaneNotFound(old))?;
        tab.take_leaf_over(old, new_pane)
    }

    /// Removes `target` from its split tree, promotes its sibling automatically (zero
    /// degenerate empty splits), updates `active_pane` to a surviving neighbor, or removes
    /// the empty tab cleanly if `target` was the last pane in that tab. A project left without tabs
    /// goes too, unless it is [`ProjectState::kept_when_empty`].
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
            RemoveLeafResult::MaxDepthExceeded => Err(LayoutError::MaxSplitDepthExceeded),
            RemoveLeafResult::Removed { promoted_neighbor } => {
                let tab = self
                    .projects
                    .get_mut(p_idx)
                    .and_then(|p| p.tabs.get_mut(t_idx))
                    .ok_or(LayoutError::PaneNotFound(target))?;
                tab.pane_titles.remove(&target);
                if tab.active_pane == target || !tab.root.contains_pane(tab.active_pane) {
                    tab.active_pane = promoted_neighbor;
                }
                if tab
                    .zoomed_pane
                    .is_some_and(|zoomed| zoomed != tab.active_pane)
                    || tab.root.pane_count() <= 1
                {
                    tab.zoomed_pane = None;
                }
                let new_active_pane = tab.active_pane;
                Ok(ClosePaneOutcome::Promoted {
                    project_id,
                    tab_id,
                    new_active_pane,
                })
            }
            RemoveLeafResult::RemovedSelf => {
                let mut project_has_remaining_tabs = false;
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
                        project_has_remaining_tabs = true;
                    } else if project.kept_when_empty {
                        project.active_tab = TabId(0);
                        project_has_remaining_tabs = true;
                    }
                }

                if project_has_remaining_tabs {
                    let new_active_tab = self.active_tab().map(|t| t.id);
                    let new_active_pane = self.active_pane();
                    return Ok(ClosePaneOutcome::TabClosed {
                        project_id,
                        closed_tab: tab_id,
                        new_active_tab,
                        new_active_pane,
                    });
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

    /// Renames `project_id`, trimming whitespace, rejecting empty names, and capping at
    /// [`MAX_WORKSPACE_NAME_CHARS`].
    pub fn rename_project(
        &mut self,
        project_id: ProjectId,
        name: impl Into<String>,
    ) -> Result<(), LayoutError> {
        let project = self
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        let raw = name.into();
        let clean =
            sanitize_label_text(&raw, MAX_WORKSPACE_NAME_CHARS).ok_or(LayoutError::InvalidName)?;
        project.name = clean;
        Ok(())
    }

    /// Assigns a curated dark-mode [`WorkspaceColor`] tint to `project_id`.
    pub fn set_project_color(
        &mut self,
        project_id: ProjectId,
        color: WorkspaceColor,
    ) -> Result<(), LayoutError> {
        let project = self
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        project.color = color;
        Ok(())
    }

    /// Sets the collapsed visibility state of `project_id` in the sidebar.
    pub fn set_project_collapsed(
        &mut self,
        project_id: ProjectId,
        collapsed: bool,
    ) -> Result<(), LayoutError> {
        let project = self
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        project.collapsed = collapsed;
        Ok(())
    }

    /// Toggles the collapsed state of `project_id` and returns the new value.
    pub fn toggle_project_collapsed(&mut self, project_id: ProjectId) -> Result<bool, LayoutError> {
        let project = self
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        project.collapsed = !project.collapsed;
        Ok(project.collapsed)
    }

    /// Moves `project_id` to `target_index` in sidebar order, clamping to valid bounds.
    pub fn reorder_project(
        &mut self,
        project_id: ProjectId,
        target_index: usize,
    ) -> Result<(), LayoutError> {
        let from_idx = self
            .projects
            .iter()
            .position(|p| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        let clamped = target_index.min(self.projects.len().saturating_sub(1));
        if from_idx == clamped {
            return Ok(());
        }
        let project = self.projects.remove(from_idx);
        self.projects.insert(clamped, project);
        Ok(())
    }

    /// Removes `project_id`, returning all owned pane IDs across every tab and updating
    /// `active_project` to the nearest remaining project (or `None`).
    pub fn close_project(&mut self, project_id: ProjectId) -> Result<Vec<PaneId>, LayoutError> {
        let p_idx = self
            .projects
            .iter()
            .position(|p| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        let project = self.remove_project(p_idx);
        let mut panes = Vec::new();
        for tab in &project.tabs {
            panes.extend(tab.root.pane_ids());
        }
        Ok(panes)
    }

    /// Takes out the project at `index`. If it was active, the nearest one takes over.
    fn remove_project(&mut self, index: usize) -> ProjectState {
        let project = self.projects.remove(index);
        if self.projects.is_empty() {
            self.active_project = None;
        } else if self.active_project == Some(project.id) {
            let fallback_idx = index.min(self.projects.len() - 1);
            self.active_project = self.projects.get(fallback_idx).map(|p| p.id);
        }
        project
    }

    /// Refuses a tab whose tab or pane ids are already used in this tree.
    fn accepts_tab(&self, tab: &TabState) -> Result<(), LayoutError> {
        if self.contains_tab(tab.id) {
            return Err(LayoutError::DuplicateTab(tab.id));
        }
        match tab
            .root
            .pane_ids()
            .into_iter()
            .find(|pane| self.contains_pane(*pane))
        {
            Some(pane) => Err(LayoutError::DuplicatePane(pane)),
            None => Ok(()),
        }
    }

    /// Moves `tab_id` into `destination`, as it is, and makes it active there.
    ///
    /// It joins the first workspace of the same folder, or else a new one with `new_project_id`
    /// and the name, colour and folder of the one it left. That one stays, even when empty. Returns
    /// the workspace the tab is now in. On error neither tree changes.
    pub fn move_tab_to(
        &mut self,
        tab_id: TabId,
        destination: &mut Self,
        new_project_id: ProjectId,
    ) -> Result<ProjectId, LayoutError> {
        let (p_idx, t_idx, source, tab) = self
            .projects
            .iter()
            .enumerate()
            .find_map(|(p_idx, project)| {
                let t_idx = project.tabs.iter().position(|t| t.id == tab_id)?;
                Some((p_idx, t_idx, project, project.tabs.get(t_idx)?))
            })
            .ok_or(LayoutError::TabNotFound(tab_id))?;
        destination.accepts_tab(tab)?;
        let joined = destination
            .projects
            .iter()
            .position(|p| p.root_path == source.root_path);
        let taken_id = |tree: &Self| tree.projects.iter().any(|p| p.id == new_project_id);
        if joined.is_none() && (taken_id(self) || taken_id(destination)) {
            return Err(LayoutError::DuplicateProject(new_project_id));
        }
        let d_idx = joined.unwrap_or_else(|| {
            destination.projects.push(ProjectState {
                id: new_project_id,
                name: source.name.clone(),
                root_path: source.root_path.clone(),
                color: source.color,
                collapsed: false,
                tabs: Vec::new(),
                active_tab: TabId(0),
                kept_when_empty: false,
            });
            destination.projects.len() - 1
        });
        // Nothing can fail from here on, so the tab is never outside both trees.
        let Some(target) = destination.projects.get_mut(d_idx) else {
            return Err(LayoutError::ProjectNotFound(new_project_id));
        };

        let source_id = source.id;
        let Some(source) = self.projects.get_mut(p_idx) else {
            return Err(LayoutError::TabNotFound(tab_id));
        };
        let tab = source.remove_tab(t_idx);
        if source.tabs.is_empty() && self.active_project == Some(source_id) {
            // Show something that has tabs, the nearest after it first.
            let after = self.projects.iter().skip(p_idx + 1);
            let before = self.projects.iter().take(p_idx).rev();
            if let Some(next) = after.chain(before).find(|p| !p.tabs.is_empty()) {
                self.active_project = Some(next.id);
            }
        }

        target.insert_tab(tab, usize::MAX);
        target.active_tab = tab_id;
        target.collapsed = false;
        destination.active_project = Some(target.id);
        Ok(target.id)
    }

    /// Moves a whole workspace to the end of `destination`, as it is, and makes it active there.
    /// It stays a workspace of its own even if one there has the same folder. On error neither
    /// tree changes.
    pub fn move_project_to(
        &mut self,
        project_id: ProjectId,
        destination: &mut Self,
    ) -> Result<(), LayoutError> {
        let (p_idx, project) = self
            .projects
            .iter()
            .enumerate()
            .find(|(_, p)| p.id == project_id)
            .ok_or(LayoutError::ProjectNotFound(project_id))?;
        if destination.projects.iter().any(|p| p.id == project_id) {
            return Err(LayoutError::DuplicateProject(project_id));
        }
        for tab in &project.tabs {
            destination.accepts_tab(tab)?;
        }
        let project = self.remove_project(p_idx);
        destination.projects.push(project);
        destination.active_project = Some(project_id);
        Ok(())
    }

    /// Sets or clears a custom title on `tab_id` (empty/whitespace clears to `None`).
    pub fn rename_tab(
        &mut self,
        tab_id: TabId,
        custom_title: Option<String>,
    ) -> Result<(), LayoutError> {
        for project in &mut self.projects {
            if let Some(tab) = project.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.custom_title =
                    custom_title.and_then(|s| sanitize_label_text(&s, MAX_WORKSPACE_NAME_CHARS));
                return Ok(());
            }
        }
        Err(LayoutError::TabNotFound(tab_id))
    }

    /// Sets or clears a custom title for `pane_id` inside its owning tab.
    pub fn rename_pane(
        &mut self,
        pane_id: PaneId,
        custom_title: Option<String>,
    ) -> Result<(), LayoutError> {
        for project in &mut self.projects {
            for tab in &mut project.tabs {
                if tab.root.contains_pane(pane_id) {
                    match custom_title
                        .and_then(|s| sanitize_label_text(&s, MAX_WORKSPACE_NAME_CHARS))
                    {
                        Some(clean) => {
                            tab.pane_titles.insert(pane_id, clean);
                        }
                        None => {
                            tab.pane_titles.remove(&pane_id);
                        }
                    }
                    return Ok(());
                }
            }
        }
        Err(LayoutError::PaneNotFound(pane_id))
    }

    /// Returns the custom title assigned to `pane_id`, if any.
    #[must_use]
    pub fn pane_custom_title(&self, pane_id: PaneId) -> Option<&str> {
        for project in &self.projects {
            for tab in &project.tabs {
                if tab.root.contains_pane(pane_id) {
                    return tab.pane_titles.get(&pane_id).map(String::as_str);
                }
            }
        }
        None
    }

    /// Toggles the pinned state of `tab_id`, maintaining the contiguous pinned-first
    /// invariant (`0..pinned_count` pinned, `pinned_count..` unpinned).
    ///
    /// Pinning moves the tab to the end of the pinned section; unpinning moves it to the
    /// start of the unpinned section.
    pub fn toggle_pin_tab(&mut self, tab_id: TabId) -> Result<bool, LayoutError> {
        for project in &mut self.projects {
            if let Some(t_idx) = project.tabs.iter().position(|t| t.id == tab_id) {
                let mut tab = project.tabs.remove(t_idx);
                tab.pinned = !tab.pinned;
                let new_pinned = tab.pinned;
                let insert_idx = project.pinned_tab_count();
                project.tabs.insert(insert_idx, tab);
                return Ok(new_pinned);
            }
        }
        Err(LayoutError::TabNotFound(tab_id))
    }

    /// Moves `tab_id` to `target_index` inside `target_project_id` (supporting both
    /// intra-project reorder and cross-workspace tab moves).
    ///
    /// Enforces the pinned-first invariant in `target_project_id`, keeps the source
    /// project alive even if its final tab was moved out, and activates
    /// `target_project_id` + `tab_id` if the moved tab was active.
    pub fn reorder_tab(
        &mut self,
        tab_id: TabId,
        target_project_id: ProjectId,
        target_index: usize,
    ) -> Result<(), LayoutError> {
        let mut src_location: Option<(usize, usize)> = None;
        'outer: for (p_idx, project) in self.projects.iter().enumerate() {
            for (t_idx, tab) in project.tabs.iter().enumerate() {
                if tab.id == tab_id {
                    src_location = Some((p_idx, t_idx));
                    break 'outer;
                }
            }
        }
        let Some((src_p_idx, src_t_idx)) = src_location else {
            return Err(LayoutError::TabNotFound(tab_id));
        };
        let dst_p_idx = self
            .projects
            .iter()
            .position(|p| p.id == target_project_id)
            .ok_or(LayoutError::ProjectNotFound(target_project_id))?;

        if src_p_idx == dst_p_idx {
            let project = self
                .projects
                .get_mut(src_p_idx)
                .ok_or(LayoutError::ProjectNotFound(target_project_id))?;
            let tab = project.tabs.remove(src_t_idx);
            project.insert_tab(tab, target_index);
            return Ok(());
        }

        let (src_project_id, was_source_active_tab) = {
            let src = self
                .projects
                .get(src_p_idx)
                .ok_or(LayoutError::TabNotFound(tab_id))?;
            (src.id, src.active_tab == tab_id)
        };
        let was_workspace_active_tab =
            self.active_project == Some(src_project_id) && was_source_active_tab;

        let tab = {
            let src = self
                .projects
                .get_mut(src_p_idx)
                .ok_or(LayoutError::TabNotFound(tab_id))?;
            src.remove_tab(src_t_idx)
        };

        {
            let dst = self
                .projects
                .get_mut(dst_p_idx)
                .ok_or(LayoutError::ProjectNotFound(target_project_id))?;
            let dst_was_empty = dst.tabs.is_empty();
            dst.insert_tab(tab, target_index);
            if dst_was_empty || was_workspace_active_tab {
                dst.active_tab = tab_id;
            }
        }

        if was_workspace_active_tab {
            self.active_project = Some(target_project_id);
        }

        Ok(())
    }

    /// Swaps two leaf panes inside `tab_id`, clearing `zoomed_pane` if affected.
    pub fn swap_panes(
        &mut self,
        tab_id: TabId,
        pane_a: PaneId,
        pane_b: PaneId,
    ) -> Result<(), LayoutError> {
        for project in &mut self.projects {
            if let Some(tab) = project.tabs.iter_mut().find(|t| t.id == tab_id) {
                return tab.swap_panes(pane_a, pane_b);
            }
        }
        Err(LayoutError::TabNotFound(tab_id))
    }

    /// Toggles zoom state for `pane_id` inside `tab_id` and returns the new zoomed pane.
    pub fn toggle_zoom_pane(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
    ) -> Result<Option<PaneId>, LayoutError> {
        for project in &mut self.projects {
            if let Some(tab) = project.tabs.iter_mut().find(|t| t.id == tab_id) {
                return tab.toggle_zoom_pane(pane_id);
            }
        }
        Err(LayoutError::TabNotFound(tab_id))
    }

    /// Updates the auto-derived `title` (when `Some`) and aggregated `cursor_state` on `tab_id`
    /// in place without modifying `active_project` or any project's `active_tab`.
    pub fn set_tab_metadata(
        &mut self,
        tab_id: TabId,
        title: Option<String>,
        cursor_state: CursorState,
    ) -> Result<(), LayoutError> {
        for project in &mut self.projects {
            if let Some(tab) = project.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.cursor_state = cursor_state;
                if let Some(raw_title) = title
                    && let Some(clean) = sanitize_label_text(&raw_title, MAX_WORKSPACE_NAME_CHARS)
                {
                    tab.title = clean;
                }
                return Ok(());
            }
        }
        Err(LayoutError::TabNotFound(tab_id))
    }

    /// Returns the number of panes in `tab_id`, or `None` if the tab does not exist.
    #[must_use]
    pub fn tab_pane_count(&self, tab_id: TabId) -> Option<usize> {
        for project in &self.projects {
            if let Some(tab) = project.tabs.iter().find(|t| t.id == tab_id) {
                return Some(tab.pane_count());
            }
        }
        None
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
                if project.active_tab != TabId(0) {
                    return false;
                }
            } else if !project.tabs.iter().any(|t| t.id == project.active_tab) {
                return false;
            }
            let mut seen_unpinned = false;
            for tab in &project.tabs {
                if tab.pinned {
                    if seen_unpinned {
                        return false;
                    }
                } else {
                    seen_unpinned = true;
                }
                if !seen_tabs.insert(tab.id) {
                    return false;
                }
                if !tab.root.invariants_hold() {
                    return false;
                }
                if !tab.root.contains_pane(tab.active_pane) {
                    return false;
                }
                if let Some(zoomed) = tab.zoomed_pane
                    && (tab.root.pane_count() <= 1
                        || !tab.root.contains_pane(zoomed)
                        || tab.active_pane != zoomed)
                {
                    return false;
                }
                if !tab
                    .pane_titles
                    .keys()
                    .all(|pane_id| tab.root.contains_pane(*pane_id))
                {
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

pub(crate) fn is_disallowed_label_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// Strips C0/C1 controls, Unicode Bidi overrides/isolates/marks, zero-width characters,
/// and line/paragraph separators, trims surrounding whitespace, and caps length to
/// `max_chars` Unicode scalar values on a valid UTF-8 boundary.
pub(crate) fn sanitize_label_text(raw: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let mut out = String::new();
    let mut count = 0usize;
    for ch in raw.chars() {
        if is_disallowed_label_char(ch) {
            continue;
        }
        if out.is_empty() && ch.is_whitespace() {
            continue;
        }
        out.push(ch);
        count += 1;
        if count >= max_chars {
            break;
        }
    }
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    if out.is_empty() { None } else { Some(out) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: ProjectId = ProjectId(1);
    const OTHER: ProjectId = ProjectId(2);

    /// Two workspaces; tab 1 is pinned, split, zoomed and named, tab 2 is plain.
    fn source() -> Result<WorkspaceTree, LayoutError> {
        let mut tree = WorkspaceTree::new();
        tree.add_project(WORK, "work", "/work", TabId(1), "one", PaneId(1))?;
        tree.set_project_color(WORK, WorkspaceColor::Teal)?;
        tree.split_pane(PaneId(1), SplitAxis::Vertical, PaneId(2))?;
        tree.set_tab_split_ratio(TabId(1), &[], 0.3)?;
        tree.rename_pane(PaneId(2), Some("logs".into()))?;
        tree.toggle_zoom_pane(TabId(1), PaneId(2))?;
        tree.toggle_pin_tab(TabId(1))?;
        tree.add_tab(WORK, TabId(2), "two", PaneId(3))?;
        tree.add_project(OTHER, "other", "/other", TabId(3), "three", PaneId(4))?;
        tree.select_tab(WORK, TabId(1))?;
        Ok(tree)
    }

    fn tabs(trees: [&WorkspaceTree; 2]) -> Vec<TabState> {
        let mut tabs: Vec<TabState> = trees
            .iter()
            .flat_map(|tree| tree.projects())
            .flat_map(|project| project.tabs.clone())
            .collect();
        tabs.sort_by_key(|tab| tab.id);
        tabs
    }

    #[test]
    fn a_moved_tab_or_workspace_is_neither_lost_nor_doubled() -> Result<(), LayoutError> {
        let mut from = source()?;
        let mut to = WorkspaceTree::new();
        let before = tabs([&from, &to]);

        // A new window: the workspace is made there, with the same name, colour and folder.
        assert_eq!(
            from.move_tab_to(TabId(2), &mut to, ProjectId(7))?,
            ProjectId(7)
        );
        // The same folder: the pinned tab joins it, ahead of the unpinned one.
        assert_eq!(
            from.move_tab_to(TabId(1), &mut to, ProjectId(8))?,
            ProjectId(7)
        );
        assert_eq!(tabs([&from, &to]), before);
        assert!(from.invariants_hold() && to.invariants_hold());
        let joined = to.active_project().ok_or(LayoutError::NoActiveTab)?;
        assert_eq!(
            (joined.name.as_str(), joined.color),
            ("work", WorkspaceColor::Teal)
        );
        assert_eq!(joined.root_path, PathBuf::from("/work"));
        assert_eq!((joined.tabs[0].id, joined.active_tab), (TabId(1), TabId(1)));
        // The emptied workspace stays, and the window shows the one that still has a tab.
        assert_eq!(from.projects().len(), 2);
        assert_eq!(from.active_project_id(), Some(OTHER));

        // Whole workspaces, until the source has none.
        from.move_project_to(WORK, &mut to)?;
        from.move_project_to(OTHER, &mut to)?;
        assert_eq!(tabs([&from, &to]), before);
        assert!(from.projects().is_empty() && from.invariants_hold() && to.invariants_hold());
        assert_eq!(to.active_project_id(), Some(OTHER));
        Ok(())
    }

    #[test]
    fn a_refused_move_changes_neither_tree() -> Result<(), LayoutError> {
        let mut from = source()?;
        let mut to = WorkspaceTree::new();
        // Takes a pane of tab 1, the id of tab 3 and the id of the other workspace.
        to.add_project(OTHER, "x", "/x", TabId(3), "x", PaneId(2))?;
        let before = (from.clone(), to.clone());

        assert_eq!(
            from.move_tab_to(TabId(1), &mut to, ProjectId(7)),
            Err(LayoutError::DuplicatePane(PaneId(2)))
        );
        assert_eq!(
            from.move_tab_to(TabId(3), &mut to, ProjectId(7)),
            Err(LayoutError::DuplicateTab(TabId(3)))
        );
        assert_eq!(
            from.move_tab_to(TabId(2), &mut to, OTHER),
            Err(LayoutError::DuplicateProject(OTHER))
        );
        assert_eq!(
            from.move_project_to(WORK, &mut to),
            Err(LayoutError::DuplicatePane(PaneId(2)))
        );
        assert_eq!(
            from.move_project_to(OTHER, &mut to),
            Err(LayoutError::DuplicateProject(OTHER))
        );
        assert_eq!((from, to), before);
        Ok(())
    }
}
