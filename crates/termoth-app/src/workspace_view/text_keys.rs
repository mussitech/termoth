//! Keys that act on the terminal's text, and the palette's chord.

use gpui::{Context, Modifiers};

use super::{WorkspaceView, is_chrome_primary_modifier, is_chrome_secondary_shift_modifier};

/// `Cmd+Shift+P` on macOS, `Ctrl+Shift+P` elsewhere.
pub(super) fn is_palette_shortcut(mods: &Modifiers, key: &str) -> bool {
    let held = if cfg!(target_os = "macos") {
        is_chrome_secondary_shift_modifier(mods)
    } else {
        is_chrome_primary_modifier(mods)
    };
    held && key.eq_ignore_ascii_case("p")
}

impl WorkspaceView {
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
