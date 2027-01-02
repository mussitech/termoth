//! The view's side of [`crate::reduced_motion`].

use gpui::{App, Context, ScrollHandle};
use termoth_ui::TermothTheme;

use super::WorkspaceView;
use crate::reduced_motion::MotionChoice;
use crate::state_persist::SavedSwitch;
use crate::system::reduced_motion;

#[derive(Debug)]
pub(super) struct Motion {
    pub(super) saved: SavedSwitch<MotionChoice>,
    /// The system's setting as last read.
    pub(super) system: Option<bool>,
    pub(super) row: ScrollHandle,
}

impl Motion {
    pub(super) fn new(choice: Option<MotionChoice>, cx: &mut App) -> Self {
        let motion = Self {
            saved: SavedSwitch::new(choice),
            system: reduced_motion(),
            row: ScrollHandle::new(),
        };
        motion.apply(cx);
        motion
    }

    fn apply(&self, cx: &mut App) {
        let reduced = MotionChoice::reduced(self.saved.choice, self.system);
        cx.set_reduce_motion(reduced);
        let theme = cx.global::<TermothTheme>();
        if theme.source.reduced_motion != reduced {
            let theme = theme.clone().with_reduced_motion(reduced);
            cx.set_global(theme);
        }
    }

    /// Takes the choice of a loaded layout.
    pub(super) fn load(
        &mut self,
        stored: Option<MotionChoice>,
        cx: &mut App,
    ) -> Option<MotionChoice> {
        let choice = self.saved.load(stored);
        self.apply(cx);
        choice
    }
}

impl WorkspaceView {
    pub(super) fn choose_motion(&mut self, choice: MotionChoice, cx: &mut Context<Self>) {
        self.settings_animate_enter = false;
        let unsaved = self.layout_pending();
        self.reduced_motion.saved.choose(choice, unsaved);
        self.reduced_motion.system = reduced_motion();
        self.reduced_motion.apply(cx);
        self.schedule_ui_state_save();
        cx.notify();
    }

    /// The system's setting may have changed while it was not looked at.
    pub(super) fn refresh_system_motion(&mut self, cx: &mut Context<Self>) {
        let system = reduced_motion();
        if system != self.reduced_motion.system {
            self.reduced_motion.system = system;
            self.reduced_motion.apply(cx);
            cx.notify();
        }
    }
}
