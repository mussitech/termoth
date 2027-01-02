//! Files dropped on a terminal type their paths, quoted for the program that reads them. No
//! line break is sent.

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, ExternalPaths, InteractiveElement, IntoElement, ParentElement, Styled,
    WeakEntity, Window, div,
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
        .on_drop::<ExternalPaths>(move |dropped, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.drop_paths(pane_id, dropped.paths(), window, cx);
            });
        })
        .child(canvas)
        .into_any_element()
}

/// Why files of a drop were not typed. The program's name is a file's name, so it is cleaned.
pub(super) fn left_out_notice(left_out: usize, total: usize, program: Option<&str>) -> String {
    let why = match program.and_then(sanitize_process_name) {
        Some(name) => format!("cannot be typed safely for {name}, the program in front"),
        None => "cannot be typed safely while the program in front is unknown".to_owned(),
    };
    format!("Drop left out {left_out} of {total} files: their names {why}.")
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
        let before = self.workspace.active_pane();
        let _ = self.workspace.select_pane(pane_id);
        self.sync_find_after_pane_switch(before, cx);
        self.sync_focus(window, cx);
        let bracketed = canvas.update(cx, |canvas, cx| canvas.begin_paste(cx));
        self.resume.memory.note_input(pane_id);
        // The sidebar's detection, which also reads the title an agent under `node` sets.
        let agent = self.agent_kind(pane_id).is_some()
            || matches!(
                self.pane_badge(pane_id),
                SessionBadgeKind::Claude | SessionBadgeKind::Antigravity | SessionBadgeKind::Codex
            );
        self.daemon
            .send_dropped_paths(pane_id, paths.to_vec(), bracketed, agent);
        cx.notify();
    }
}
