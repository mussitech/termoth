//! Files dropped on a terminal type their paths, quoted for its shell. No line break is sent.

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, ExternalPaths, InteractiveElement, IntoElement, ParentElement, Styled,
    WeakEntity, Window, div,
};
use termoth_protocol::PaneId;

use super::{DaemonNotice, WorkspaceView};
use crate::quote_paths::{Quoting, quoted_paths, quoted_paths_for_unknown_shell};

/// Makes `canvas` take files dropped on it.
pub(super) fn target(
    pane_id: PaneId,
    view: WeakEntity<WorkspaceView>,
    canvas: AnyElement,
) -> AnyElement {
    div()
        .size_full()
        .on_drop::<ExternalPaths>(move |dropped, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.drop_paths(pane_id, dropped.paths(), window, cx);
            });
        })
        .child(canvas)
        .into_any_element()
}

impl WorkspaceView {
    fn drop_paths(
        &mut self,
        pane_id: PaneId,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.takes_paste(cx) {
            return;
        }
        let Some(canvas) = self.panes.get(&pane_id).map(|entry| entry.canvas.clone()) else {
            return;
        };
        let (line, left_out) = self.typed_paths(pane_id, paths);
        let before = self.workspace.active_pane();
        let _ = self.workspace.select_pane(pane_id);
        self.sync_find_after_pane_switch(before, cx);
        self.sync_focus(window, cx);
        if left_out > 0 {
            self.notices.daemon_failed(DaemonNotice {
                text: format!(
                    "Drop left out {left_out} of {} files: their names cannot be typed safely here.",
                    paths.len()
                ),
                important: false,
            });
        }
        canvas.update(cx, |canvas, cx| canvas.send_paste(&line, cx));
        cx.notify();
    }

    /// Quoted for the shell in the foreground of the pane. With none known there, as under an
    /// agent or `ssh`, by the shell of Settings, and only names no shell reads otherwise.
    fn typed_paths(&self, pane_id: PaneId, paths: &[PathBuf]) -> (String, usize) {
        let running = self
            .monitor_state
            .foreground_process(pane_id)
            .and_then(Quoting::of_shell);
        if let Some(quoting) = running {
            return quoted_paths(paths, quoting);
        }
        let chosen = self.shell_for_new_terminal().or_else(|| {
            termoth_pty::default_shell().map(|shell| shell.path.to_string_lossy().into_owned())
        });
        let guess = Quoting::of_program(chosen.as_deref().unwrap_or_default());
        quoted_paths_for_unknown_shell(paths, guess)
    }
}
