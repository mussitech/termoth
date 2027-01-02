//! Keys that act on the terminal's text, the palette's chord, and copying on select.

use gpui::{ClipboardItem, Context, Modifiers, Window};
use termoth_protocol::{MAX_PANE_TEXT_BYTES, PaneId};

use crate::chrome::footer::NoticeKind;
use crate::state_persist::Choice;

use super::{
    DaemonConnectionState, DaemonNotice, SurfaceMode, WorkspaceView, is_chrome_primary_modifier,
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

/// "Programs may write the clipboard" until the person says otherwise.
pub const CLIPBOARD_WRITE_DEFAULT: bool = true;

fn size_text(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{} KiB", bytes / 1024),
        _ => format!("{} MiB", bytes / 1_048_576),
    }
}

impl WorkspaceView {
    /// Whether letting go of a selection copies it.
    pub fn copy_on_select(&self) -> bool {
        self.win
            .copy_on_select
            .choice
            .unwrap_or(COPY_ON_SELECT_DEFAULT)
    }

    pub fn set_copy_on_select(&mut self, on: bool, cx: &mut Context<Self>) {
        let unsaved = self.save_choice(Choice::CopyOnSelect, &on);
        self.win.copy_on_select.choose(on, unsaved);
        self.apply_copy_on_select(cx);
        cx.notify();
    }

    pub(super) fn apply_copy_on_select(&self, cx: &mut Context<Self>) {
        let on = self.copy_on_select();
        self.shared.update(cx, |shared, cx| {
            for entry in shared.panes.values() {
                entry
                    .canvas
                    .update(cx, |canvas, _| canvas.set_copy_on_select(on));
            }
        });
    }

    /// Whether a program in the focused pane may put text on the clipboard.
    pub fn clipboard_write(&self) -> bool {
        self.win
            .clipboard_write
            .choice
            .unwrap_or(CLIPBOARD_WRITE_DEFAULT)
    }

    pub fn set_clipboard_write(&mut self, on: bool, cx: &mut Context<Self>) {
        let unsaved = self.save_choice(Choice::ClipboardWrite, &on);
        self.win.clipboard_write.choose(on, unsaved);
        cx.notify();
    }

    /// Only the pane the person is looking at: the focused one, in the active window, with nothing
    /// over it. The footer says that it happened, never what was written.
    pub(super) fn apply_clipboard_write(
        &mut self,
        pane_id: PaneId,
        text: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.clipboard_write()
            && !matches!(self.win.control_plane.surface_mode, SurfaceMode::AgentView)
            && !self.has_overlay()
            && window.is_window_active()
            && self.win.workspace.active_pane() == Some(pane_id)
        {
            let size = size_text(text.len());
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            // The title is a program's to set: quoted, and never read as a second notice.
            let pane = self
                .pane_display_title(pane_id, cx)
                .replace('"', "'")
                .replace('\u{b7}', "-");
            let said = format!("Copied {size} to clipboard from \"{pane}\"");
            self.win.notices.clipboard = Some((NoticeKind::Information, said));
            cx.notify();
        }
    }

    /// Copies all the pane holds, which the daemon has.
    pub(super) fn copy_all(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        if matches!(
            self.shared.read(cx).daemon_state,
            DaemonConnectionState::Connected
        ) {
            self.shared.read(cx).daemon.copy_pane_text(pane_id);
        } else {
            self.copy_failed("Copy failed: the daemon is not connected.", cx);
        }
    }

    pub(super) fn apply_pane_text(
        &mut self,
        outcome: Result<Option<(String, bool)>, ()>,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok(Some((text, truncated))) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.win.notices.clipboard = truncated.then(|| {
                    let said = format!(
                        "Copied the newest {}. Older lines left out.",
                        size_text(MAX_PANE_TEXT_BYTES)
                    );
                    (NoticeKind::Error, said)
                });
                cx.notify();
            }
            Ok(None) => self.copy_failed("Copy failed: restart the daemon to copy all.", cx),
            Err(()) => self.copy_failed("Copy failed: the pane's text could not be read.", cx),
        }
    }

    fn copy_failed(&mut self, why: &str, cx: &mut Context<Self>) {
        self.win.notices.daemon_failed(DaemonNotice {
            text: why.to_owned(),
            important: false,
        });
        cx.notify();
    }

    /// `Cmd+K` (`Ctrl+Shift+K`): the daemon forgets the pane's history and the screen above the
    /// cursor. A full-screen program is left as it is.
    pub(super) fn action_clear(&mut self, cx: &mut Context<Self>) {
        let Some(pane_id) = self.win.workspace.active_pane() else {
            return;
        };
        if !matches!(
            self.shared.read(cx).daemon_state,
            DaemonConnectionState::Connected
        ) {
            return;
        }
        if !self.shared.read(cx).daemon.clear_pane(pane_id) {
            self.win.notices.daemon_failed(DaemonNotice {
                text: "Clear failed: restart the daemon to use it.".to_owned(),
                important: false,
            });
            cx.notify();
            return;
        }
        // What was selected is gone.
        if let Some(canvas) = self.canvas_of(Some(pane_id), cx) {
            canvas.update(cx, |canvas, cx| canvas.clear_selection(cx));
        }
    }

    pub(super) fn action_select_all(&mut self, cx: &mut Context<Self>) {
        let canvas = self
            .win
            .workspace
            .active_pane()
            .and_then(|pane_id| self.shared.read(cx).panes.get(&pane_id))
            .map(|entry| entry.canvas.clone());
        if let Some(canvas) = canvas {
            canvas.update(cx, |canvas, cx| canvas.select_all(cx));
        }
    }
}
