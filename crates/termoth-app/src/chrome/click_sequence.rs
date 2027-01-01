//! Which sidebar target a multi-click sequence belongs to.
//!
//! Rows can move under a still pointer between two presses (a collapse at the bottom of a
//! scrolled list clamps the offset, a closed row lets the next one slide up), so a later click
//! acts only on the target of the first press, never on whatever ends up under it.

use termoth_protocol::PaneId;
use termoth_ui::layout::{ProjectId, TabId};

/// Something on the sidebar that a press can land on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickTarget {
    WorkspaceName(ProjectId),
    /// A workspace header outside its name and buttons.
    WorkspaceHeader(ProjectId),
    CloseWorkspace(ProjectId),
    WorkspaceMenu(ProjectId),
    AddTab(ProjectId),
    EmptyRowAdd(ProjectId),
    Tab(TabId),
    CloseTab(TabId),
    UnpinTab(TabId),
    TabMenu(TabId),
    Pane(PaneId),
    NewWorkspace,
    Background,
}

impl ClickTarget {
    /// Removes a row or its protection, so only a single click may trigger it.
    const fn is_single_click_only(self) -> bool {
        matches!(
            self,
            Self::CloseWorkspace(_) | Self::CloseTab(_) | Self::UnpinTab(_)
        )
    }
}

/// What the sidebar does with a press before the element under the pointer sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressClaim {
    /// The element under the pointer handles it.
    Pass,
    /// Second press of a workspace name double-click: the rename completes on release. The
    /// element under the pointer still sees the press, so it can start a drag.
    RenameOnRelease,
    /// Further clicks of a workspace double-click.
    Swallow,
}

/// Origin of the current click sequence. The default belongs to no target.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClickSequence {
    origin: Option<ClickTarget>,
    /// Target of the latest press, which is not the origin once rows have moved.
    pressed: Option<ClickTarget>,
    toggled: bool,
    rename_armed: bool,
}

impl ClickSequence {
    /// Every press anywhere in the window, before any target records it.
    #[must_use]
    pub fn begin(mut self, click_count: usize) -> Self {
        if click_count <= 1 {
            return Self::default();
        }
        self.pressed = None;
        self
    }

    /// Records the target under the press. Handlers run innermost first, so the first one wins.
    #[must_use]
    pub fn press(mut self, click_count: usize, target: ClickTarget) -> Self {
        if self.pressed.is_some() {
            return self;
        }
        self.pressed = Some(target);
        if click_count <= 1 {
            self.origin = Some(target);
        }
        self
    }

    /// Notes that the first click toggled the section of `project_id`.
    #[must_use]
    pub fn toggled(mut self, project_id: ProjectId) -> Self {
        if self.origin == Some(ClickTarget::WorkspaceName(project_id)) {
            self.toggled = true;
        }
        self
    }

    /// Whether a click on `target` may act. A workspace name double-click only renames.
    #[must_use]
    pub fn accepts(self, click_count: usize, target: ClickTarget) -> bool {
        click_count <= 1
            || (!target.is_single_click_only()
                && !matches!(self.origin, Some(ClickTarget::WorkspaceName(_)))
                && self.origin == Some(target))
    }

    #[must_use]
    pub const fn origin(self) -> Option<ClickTarget> {
        self.origin
    }

    #[must_use]
    pub const fn pressed(self) -> Option<ClickTarget> {
        self.pressed
    }

    #[must_use]
    pub const fn claim(self, click_count: usize) -> PressClaim {
        match self.origin {
            Some(ClickTarget::WorkspaceName(_)) if click_count == 2 => PressClaim::RenameOnRelease,
            Some(ClickTarget::WorkspaceName(_)) if click_count > 2 => PressClaim::Swallow,
            _ => PressClaim::Pass,
        }
    }

    #[must_use]
    pub const fn arm_rename(mut self) -> Self {
        self.rename_armed = true;
        self
    }

    /// The workspace to rename on this release, and whether to reverse the first click's toggle.
    #[must_use]
    pub fn release(mut self) -> (Self, Option<(ProjectId, bool)>) {
        let rename = match self.origin {
            Some(ClickTarget::WorkspaceName(project_id)) if self.rename_armed => {
                Some((project_id, self.toggled))
            }
            _ => None,
        };
        self.rename_armed = false;
        (self, rename)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multi_click_stays_with_the_target_of_its_first_press() {
        let (workspace, tab) = (ProjectId(1), TabId(2));
        let first = |target| ClickSequence::default().begin(1).press(1, target);

        // Click 2 lands on a tab row that slid under the pointer.
        let name = first(ClickTarget::WorkspaceName(workspace)).toggled(workspace);
        assert_eq!(name.claim(2), PressClaim::RenameOnRelease);
        let second = name.arm_rename().begin(2).press(2, ClickTarget::Tab(tab));
        assert!(!second.accepts(2, ClickTarget::Tab(tab)));
        assert_eq!(second.release().1, Some((workspace, true)));
        assert_eq!(second.claim(3), PressClaim::Swallow);

        let close = ClickTarget::CloseTab(tab);
        assert!(first(close).accepts(1, close));
        assert!(!first(close).accepts(2, close));

        let add = ClickTarget::AddTab(workspace);
        assert!(first(add).accepts(3, add));
        assert!(!first(add).accepts(2, ClickTarget::Tab(tab)));

        // The name records before the header around it.
        let header = ClickTarget::WorkspaceHeader(workspace);
        let on_name = first(header)
            .begin(2)
            .press(2, ClickTarget::WorkspaceName(workspace))
            .press(2, header);
        assert_eq!(
            on_name.pressed(),
            Some(ClickTarget::WorkspaceName(workspace))
        );
    }
}
