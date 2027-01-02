//! Keys that act on the terminal's text, the palette's chord, and copying on select.

use gpui::{Context, Modifiers};

use crate::state_persist::Choice;

use super::{
    DaemonConnectionState, DaemonNotice, WorkspaceView, is_chrome_primary_modifier,
    is_chrome_secondary_shift_modifier,
};

/// `Cmd+Shift+P` on macOS, `Ctrl+Shift+P` elsewhere.
pub(super) fn is_palette_shortcut(mods: &Modifiers, key: &str) -> bool {
    let held = if cfg!(target_os = "macos") {
        is_chrome_secondary_shift_modifier(mods)
    } else {
        is_chrome_primary_modifier(mods)
    };
    held && key.eq_ignore_ascii_case("p")
}

/// "Copy on select" until the person says otherwise.
pub const COPY_ON_SELECT_DEFAULT: bool = false;

impl WorkspaceView {
    /// Whether letting go of a selection copies it.
    pub fn copy_on_select(&self) -> bool {
        self.copy_on_select.choice.unwrap_or(COPY_ON_SELECT_DEFAULT)
    }

    pub fn set_copy_on_select(&mut self, on: bool, cx: &mut Context<Self>) {
        let unsaved = self.save_choice(Choice::CopyOnSelect, &on);
        self.copy_on_select.choose(on, unsaved);
        self.apply_copy_on_select(cx);
        cx.notify();
    }

    pub(super) fn apply_copy_on_select(&self, cx: &mut Context<Self>) {
        let on = self.copy_on_select();
        for entry in self.panes.values() {
            entry
                .canvas
                .update(cx, |canvas, _| canvas.set_copy_on_select(on));
        }
    }

    /// `Cmd+K` (`Ctrl+Shift+K`): the daemon forgets the pane's history and the screen above the
    /// cursor. A full-screen program is left as it is.
    pub(super) fn action_clear(&mut self, cx: &mut Context<Self>) {
        let Some(pane_id) = self.workspace.active_pane() else {
            return;
        };
        if !matches!(self.daemon_state, DaemonConnectionState::Connected) {
            return;
        }
        if !self.daemon.clear_pane(pane_id) {
            self.notices.daemon_failed(DaemonNotice {
                text: "Clear failed: restart the daemon to use it.".to_owned(),
                important: false,
            });
            cx.notify();
        }
    }

    pub(super) fn action_select_all(&mut self, cx: &mut Context<Self>) {
        let canvas = self
            .workspace
            .active_pane()
            .and_then(|pane_id| self.panes.get(&pane_id))
            .map(|entry| entry.canvas.clone());
        if let Some(canvas) = canvas {
            canvas.update(cx, |canvas, cx| canvas.select_all(cx));
        }
    }
}
