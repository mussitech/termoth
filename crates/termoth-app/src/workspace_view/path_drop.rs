//! Files dropped on a terminal type their paths, quoted for its shell. No line break is sent.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    AnyElement, Context, ExternalPaths, InteractiveElement, IntoElement, ParentElement, Styled,
    WeakEntity, Window, div,
};
use termoth_monitor::PaneResourceUsage;
use termoth_protocol::PaneId;

use super::{DaemonNotice, WorkspaceView};
use crate::quote_paths::{Quoting, quoted_paths, quoted_paths_for_unknown_shell};

/// How long after an Enter a sample of the processes may still miss what it started.
const PROGRAM_START: Duration = Duration::from_secs(1);

/// The shell that reads the pane's line, only when certain: the one process of the pane. A shell
/// in a shell, `sudo`, `su` or any program leaves it unknown, as nothing says who reads.
///
/// shortcut: a shell with a helper beside it, such as a background job, counts as unknown too;
/// read the terminal's foreground group if that is missed.
fn lone_shell(usage: &PaneResourceUsage) -> Option<Quoting> {
    if usage.process_count != 1 {
        return None;
    }
    usage
        .foreground_process
        .as_deref()
        .and_then(Quoting::of_shell)
}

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

    /// Quoted for the pane's shell when it is certain. Else, as under an agent, `ssh` or a
    /// second shell, by the shell of Settings, and only names no shell reads otherwise.
    fn typed_paths(&self, pane_id: PaneId, paths: &[PathBuf]) -> (String, usize) {
        // The list of processes must be newer than the last Enter, which may have started `cmd`.
        let listed_since_submit = self.daemon.since_submit(pane_id).is_none_or(|submitted| {
            self.monitor_state
                .sample_age()
                .is_some_and(|age| age + PROGRAM_START <= submitted)
        });
        let running = self
            .monitor_state
            .pane_usage(pane_id)
            .filter(|_| listed_since_submit)
            .and_then(lone_shell);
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

#[cfg(test)]
mod tests {
    use termoth_monitor::{PaneTarget, ProcessRecord, aggregate_process_tree};

    use super::*;

    /// Quoting for the outer shell lets a crafted name run in the inner one.
    #[test]
    fn strict_quoting_needs_a_shell_alone_in_the_pane() {
        let cases: [(&[&str], Option<Quoting>); 7] = [
            (&["-zsh"], Some(Quoting::Posix)),
            (&["pwsh.exe"], Some(Quoting::PowerShell)),
            (&["powershell", "cmd"], None),
            (&["cmd", "pwsh"], None),
            (&["zsh", "pwsh"], None),
            (&["zsh", "sudo", "sh"], None),
            (&["bash", "su", "bash"], None),
        ];
        for (chain, expected) in cases {
            let records: Vec<ProcessRecord> = (100u32..)
                .zip(chain)
                .map(|(pid, name)| ProcessRecord {
                    pid,
                    parent_pid: Some(pid - 1),
                    name: (*name).to_owned(),
                    start_time: 0,
                    cpu_percent: 0.0,
                    rss_bytes: 1,
                })
                .collect();
            let targets = [PaneTarget {
                pane_id: PaneId(1),
                shell_pid: Some(100),
            }];
            let panes = aggregate_process_tree(&records, 1, None, &targets).panes;
            assert_eq!(panes.first().and_then(lone_shell), expected, "{chain:?}");
        }
    }
}
