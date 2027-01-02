//! Files dropped on a terminal type their paths, quoted for the program that reads them. No
//! line break is sent.

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, ExternalPaths, InteractiveElement, IntoElement, ParentElement,
    PlatformInput, Styled, WeakEntity, Window, div,
};
use termoth_monitor::sanitize_process_name;
use termoth_protocol::PaneId;
use termoth_ui::SessionBadgeKind;

use super::WorkspaceView;

/// Makes `canvas` take files dropped on it.
pub(super) fn target(
    pane_id: PaneId,
    view: WeakEntity<WorkspaceView>,
    canvas: AnyElement,
) -> AnyElement {
    div()
        .size_full()
        // A file drag does not end GPUI's keyboard mode, in which nothing is hovered: a drop
        // after typing would find no pane. The drag's move, said again as the mouse's, ends it,
        // and the pane under the pointer takes the drop.
        .on_drag_move::<ExternalPaths>(|dragged, window, cx| {
            if window.last_input_was_keyboard() {
                let moved = PlatformInput::MouseMove(dragged.event.clone());
                window.defer(cx, |window, cx| {
                    window.dispatch_event(moved, cx);
                });
            }
        })
        .on_drop::<ExternalPaths>(move |dropped, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.drop_paths(pane_id, dropped.paths(), window, cx);
            });
        })
        .child(canvas)
        .into_any_element()
}

/// Why files of a drop were not typed. The program's name is a file's name, so it is cleaned; it
/// comes last, where a narrow footer cuts.
pub(super) fn left_out_notice(left_out: usize, total: usize, program: Option<&str>) -> String {
    let names = if left_out == 1 { "name" } else { "names" };
    let files = if total == 1 { "file" } else { "files" };
    let why = program.and_then(sanitize_process_name).map_or_else(
        || format!("unsafe {names}, program unknown"),
        |program| format!("unsafe {names} for {program}"),
    );
    format!("Left out {left_out} of {total} {files}: {why}")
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
        let Some(canvas) = self
            .shared
            .read(cx)
            .panes
            .get(&pane_id)
            .map(|entry| entry.canvas.clone())
        else {
            return;
        };
        let before = self.tree(cx).active_pane();
        let _ = self.edit_tree(cx, |tree| tree.select_pane(pane_id));
        self.sync_find_after_pane_switch(before, cx);
        self.sync_focus(window, cx);
        let bracketed = canvas.update(cx, |canvas, cx| canvas.begin_paste(cx));
        self.shared
            .update(cx, |shared, _| shared.resume.memory.note_input(pane_id));
        // The sidebar's detection, which also reads the title an agent under `node` sets.
        let agent = self.agent_kind(pane_id, cx).is_some()
            || matches!(
                self.pane_badge(pane_id, cx),
                SessionBadgeKind::Claude | SessionBadgeKind::Antigravity | SessionBadgeKind::Codex
            );
        self.shared
            .read(cx)
            .daemon
            .send_dropped_paths(pane_id, paths.to_vec(), bracketed, agent);
        cx.notify();
    }
}
