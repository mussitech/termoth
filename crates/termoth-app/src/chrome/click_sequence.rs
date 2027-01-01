//! Which sidebar target a multi-click sequence belongs to.
//!
//! Rows can move under a still pointer between two presses (a collapse at the bottom of a
//! scrolled list clamps the offset), so a double-click belongs to where its first press happened,
//! never to whatever ends up under the later ones.

use termoth_protocol::PaneId;
use termoth_ui::layout::{ProjectId, TabId};

/// A sidebar target that has a double-click action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickTarget {
    WorkspaceName(ProjectId),
    Tab(TabId),
    Pane(PaneId),
    Background,
}

/// What the sidebar does with a press before the element under the pointer sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressClaim {
    /// The element under the pointer handles it.
    Pass,
    /// Completes a workspace name double-click, reversing the first click's toggle if it had one.
    RenameWorkspace {
        project_id: ProjectId,
        reverse_toggle: bool,
    },
    /// Further clicks of an already completed workspace double-click.
    Swallow,
}

/// Origin of the current click sequence. The default belongs to no target.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClickSequence {
    origin: Option<ClickTarget>,
    toggled: bool,
}

impl ClickSequence {
    /// Records `target` as the origin if this press starts a sequence.
    #[must_use]
    pub fn press(self, click_count: usize, target: ClickTarget) -> Self {
        if click_count > 1 {
            return self;
        }
        Self {
            origin: Some(target),
            toggled: false,
        }
    }

    /// Notes that the first click toggled the section of `project_id`.
    #[must_use]
    pub fn toggled(mut self, project_id: ProjectId) -> Self {
        if self.began_on(ClickTarget::WorkspaceName(project_id)) {
            self.toggled = true;
        }
        self
    }

    #[must_use]
    pub fn began_on(self, target: ClickTarget) -> bool {
        self.origin == Some(target)
    }

    #[must_use]
    pub const fn origin(self) -> Option<ClickTarget> {
        self.origin
    }

    #[must_use]
    pub const fn claim(self, click_count: usize) -> PressClaim {
        match self.origin {
            Some(ClickTarget::WorkspaceName(project_id)) if click_count == 2 => {
                PressClaim::RenameWorkspace {
                    project_id,
                    reverse_toggle: self.toggled,
                }
            }
            Some(ClickTarget::WorkspaceName(_)) if click_count > 2 => PressClaim::Swallow,
            _ => PressClaim::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multi_click_stays_with_the_target_of_its_first_press() {
        let (workspace, tab) = (ProjectId(1), ClickTarget::Tab(TabId(2)));
        let name = ClickSequence::default()
            .press(1, ClickTarget::WorkspaceName(workspace))
            .toggled(workspace)
            // Click 2 lands on a tab row that slid under the pointer.
            .press(2, tab);
        assert!(!name.began_on(tab));
        assert_eq!(
            name.claim(2),
            PressClaim::RenameWorkspace {
                project_id: workspace,
                reverse_toggle: true,
            }
        );
        assert_eq!(name.claim(3), PressClaim::Swallow);

        let row = name.press(1, tab);
        assert!(row.began_on(tab));
        assert!(!row.began_on(ClickTarget::Background));
        assert_eq!(row.claim(2), PressClaim::Pass);
    }
}
