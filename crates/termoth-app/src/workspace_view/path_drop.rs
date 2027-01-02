//! Files dropped on a terminal type their paths, quoted for its shell. No line break is sent.

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, ExternalPaths, InteractiveElement, IntoElement, ParentElement, Styled,
    WeakEntity, Window, div,
};
use termoth_protocol::PaneId;

use super::{DaemonNotice, WorkspaceView};
use crate::quote_paths::{Quoting, quoted_paths};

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
        if self.has_overlay() {
            return;
        }
        let Some(canvas) = self.panes.get(&pane_id).map(|entry| entry.canvas.clone()) else {
            return;
        };
        let (line, left_out) = quoted_paths(paths, self.pane_quoting(pane_id));
        let _ = self.workspace.select_pane(pane_id);
        self.sync_focus(window, cx);
        if left_out > 0 {
            self.notices.daemon_failed(DaemonNotice {
                text: format!(
                    "Drop left out {left_out} of {} files: their names cannot be typed safely.",
                    paths.len()
                ),
                important: false,
            });
        }
        canvas.update(cx, |canvas, cx| canvas.send_paste(&line, cx));
        cx.notify();
    }

    /// By the pane's shell, else by the one new terminals start.
    fn pane_quoting(&self, pane_id: PaneId) -> Quoting {
        let program = self
            .pane_pids
            .1
            .iter()
            .find(|pane| pane.pane_id == pane_id)
            .and_then(|pane| pane.shell_pid)
            .and_then(termoth_monitor::process_name)
            .or_else(|| {
                termoth_pty::default_shell().map(|shell| shell.path.to_string_lossy().into_owned())
            });
        Quoting::of_program(program.as_deref().unwrap_or_default())
    }
}
