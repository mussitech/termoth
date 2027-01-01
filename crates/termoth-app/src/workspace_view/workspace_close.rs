//! Closing a workspace asks first when it would end something.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AnyElement, App, Context, ScrollHandle, Task, WeakEntity, Window};
use termoth_monitor::{PaneResourceUsage, PaneTarget, ResourceSampler};
use termoth_protocol::{
    ApprovalId, CodingAgent, MthopPeerLocation, PaneId, PaneStatus, PendingAskSource,
    is_shell_or_wrapper,
};
use termoth_ui::TermothTheme;
use termoth_ui::layout::ProjectId;

use super::WorkspaceView;
use crate::chrome::daemon_restart::{
    ConfirmationText, DaemonRestartActions, ListedName, PressGuard, render_confirmation,
};

/// How long a click waits for the processes to be read before it asks without them.
const SAMPLE_WAIT: Duration = Duration::from_millis(500);

/// What the app knows of one terminal of the workspace.
#[derive(Debug, Clone, Copy)]
struct PaneFacts<'a> {
    pane: PaneId,
    /// `None` for a terminal of a tab that has not appeared.
    status: Option<PaneStatus>,
    /// Opened by this window and never shown, so nothing ran in it.
    untouched: bool,
    /// The foreground process and the size of the process tree, read for this decision; `None`
    /// when they could not be read.
    sample: Option<(Option<&'a str>, usize)>,
    /// The shell has marked the end of a command before.
    marks_commands: bool,
    /// The terminal takes bracketed paste: a line editor waits for input.
    line_editor: bool,
    /// An `mthop` session is placed in it.
    session: bool,
}

/// Ordered by how much is known to be lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Running {
    Unknown,
    Program,
    Agent,
}

fn running(facts: &PaneFacts<'_>) -> Option<Running> {
    if matches!(facts.status, Some(PaneStatus::Exited { .. })) {
        return None;
    }
    let name = facts.sample.and_then(|(name, _)| name);
    if facts.session || name.is_some_and(|name| CodingAgent::from_process_name(name).is_some()) {
        return Some(Running::Agent);
    }
    if facts.untouched {
        return None;
    }
    let (Some(name), Some((_, processes @ 1..))) = (name, facts.sample) else {
        return Some(Running::Unknown);
    };
    // A command of the shell itself. After `exec` the end mark never comes, but the new shell's
    // line editor shows that it waits.
    let own_command =
        facts.status == Some(PaneStatus::Working) && facts.marks_commands && !facts.line_editor;
    // A shell script looks like a shell. Only the shell's own mark says that the children of one
    // at its prompt are its helpers.
    let child = processes > 1 && facts.status != Some(PaneStatus::Idle);
    (!is_shell_or_wrapper(name) || own_command || child).then_some(Running::Program)
}

/// What closing would end.
#[derive(Debug, Default, PartialEq, Eq)]
struct AtStake {
    running: BTreeMap<PaneId, Running>,
    approvals: BTreeSet<(PaneId, Option<ApprovalId>)>,
}

impl AtStake {
    fn of<'a>(
        panes: impl IntoIterator<Item = PaneFacts<'a>>,
        approvals: impl IntoIterator<Item = (PaneId, Option<ApprovalId>)>,
    ) -> Self {
        let mut all = BTreeSet::new();
        let mut at_stake = Self::default();
        for facts in panes {
            all.insert(facts.pane);
            if let Some(what) = running(&facts) {
                at_stake.running.insert(facts.pane, what);
            }
        }
        at_stake.approvals = approvals
            .into_iter()
            .filter(|(pane, _)| all.contains(pane))
            .collect();
        at_stake
    }

    fn is_empty(&self) -> bool {
        self.running.is_empty() && self.approvals.is_empty()
    }

    /// Whether something is at stake that was not when the person was shown `seen`. Programs are
    /// not told apart by name, which changes all through a build.
    fn has_more_than(&self, seen: &Self) -> bool {
        !self.approvals.is_subset(&seen.approvals)
            || self
                .running
                .iter()
                .any(|(pane, &what)| seen.running.get(pane).is_none_or(|&before| what > before))
    }

    fn summary(&self, tabs: usize) -> String {
        let count = |what| self.running.values().filter(|&&r| r == what).count();
        [
            (tabs, "tab", "tabs"),
            (count(Running::Agent), "agent running", "agents running"),
            (
                count(Running::Program),
                "program running",
                "programs running",
            ),
            (
                count(Running::Unknown),
                "terminal that may be running something",
                "terminals that may be running something",
            ),
            (
                self.approvals.len(),
                "approval waiting",
                "approvals waiting",
            ),
        ]
        .into_iter()
        .filter(|&(n, _, _)| n > 0)
        .map(|(n, one, many)| format!("{n} {}", if n == 1 { one } else { many }))
        .collect::<Vec<_>>()
        .join(", ")
    }
}

/// The open confirmation. Keyboard focus starts on Cancel. Its text is of the moment `seen` was.
pub(super) struct CloseDialog {
    project: ProjectId,
    seen: AtStake,
    body: String,
    pub(super) confirm_focused: bool,
    pub(super) presses: PressGuard,
}

/// The processes are being read, after a click on close or on the confirmation.
pub(super) struct CloseCheck {
    project: ProjectId,
    _sample: Task<()>,
    _limit: Task<()>,
}

impl WorkspaceView {
    /// The terminals of a workspace, each with whether nothing ran in it.
    fn terminals_of(&self, project_id: ProjectId) -> Vec<(PaneId, bool)> {
        let mut panes: Vec<(PaneId, bool)> = self
            .workspace
            .projects()
            .iter()
            .filter(|project| project.id == project_id)
            .flat_map(|project| project.tabs.iter())
            .flat_map(|tab| tab.root.pane_ids())
            .map(|pane| (pane, false))
            .collect();
        panes.extend(self.resume.shells_of(project_id));
        panes
    }

    fn at_stake_in(
        &self,
        project_id: ProjectId,
        sample: &[PaneResourceUsage],
        cx: &App,
    ) -> AtStake {
        let facts = self
            .terminals_of(project_id)
            .into_iter()
            .map(|(pane, untouched)| {
                let entry = self.panes.get(&pane);
                PaneFacts {
                    pane,
                    status: entry.map(|entry| entry.status),
                    untouched,
                    sample: sample
                        .iter()
                        .find(|usage| usage.pane_id == pane)
                        .map(|usage| (usage.foreground_process.as_deref(), usage.process_count)),
                    marks_commands: entry.is_some_and(|entry| entry.last_exit_code.is_some()),
                    line_editor: entry.is_some_and(|entry| {
                        let canvas = entry.canvas.read(cx);
                        canvas.viewport().key_mode_state().bracketed_paste
                    }),
                    session: self
                        .control_plane
                        .mthop_places
                        .iter()
                        .any(|place| place.location == MthopPeerLocation::InPane(pane)),
                }
            });
        let approvals = self
            .control_plane
            .pending_asks
            .iter()
            .filter(|ask| ask.source == PendingAskSource::HookApproval)
            .filter_map(|ask| Some((ask.pane_id?, ask.approval_id)));
        AtStake::of(facts, approvals)
    }

    /// Reads the processes of the workspace off the UI thread, then closes it or asks.
    pub(super) fn check_workspace_close(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panes: BTreeSet<PaneId> = self
            .terminals_of(project)
            .into_iter()
            .map(|(pane, _)| pane)
            .collect();
        let (daemon_pid, pids) = &self.pane_pids;
        let daemon_pid = *daemon_pid;
        let targets: Vec<PaneTarget> = pids
            .iter()
            .filter(|info| panes.contains(&info.pane_id))
            .copied()
            .map(PaneTarget::from)
            .collect();
        let read = cx
            .background_executor()
            .spawn(async move { ResourceSampler::new().sample(daemon_pid, &targets).panes });
        let sample = cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            let sample = read.await;
            // A closed window has nothing to close.
            let _ = this.update_in(cx, |view, window, cx| {
                view.finish_workspace_check(&sample, window, cx);
            });
        });
        let limit = cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            cx.background_executor().timer(SAMPLE_WAIT).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.finish_workspace_check(&[], window, cx);
            });
        });
        self.workspace_close_check = Some(CloseCheck {
            project,
            _sample: sample,
            _limit: limit,
        });
    }

    /// The first of the sample and the time limit answers; the other is dropped with the check.
    fn finish_workspace_check(
        &mut self,
        sample: &[PaneResourceUsage],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(check) = self.workspace_close_check.take() else {
            return;
        };
        cx.notify();
        let now = self.at_stake_in(check.project, sample, cx);
        let ask = match self.workspace_close.as_ref() {
            Some(dialog) => now.has_more_than(&dialog.seen),
            None => !now.is_empty(),
        };
        if ask {
            self.open_workspace_close(check.project, now, window, cx);
            return;
        }
        if self.workspace_close.take().is_some() {
            self.enter_repeat_guard.closed_on_answer(Instant::now());
        }
        self.sync_focus(window, cx);
        if !self.refuse_while_disconnected(cx) {
            self.close_workspace(check.project, window, cx);
        }
    }

    fn open_workspace_close(
        &mut self,
        project: ProjectId,
        seen: AtStake,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tabs) = self
            .workspace
            .projects()
            .iter()
            .find(|candidate| candidate.id == project)
            .map(|project| project.tabs.len())
        else {
            return;
        };
        self.close_transient_overlays(cx);
        self.confirmation_scroll = ScrollHandle::new();
        self.workspace_close = Some(CloseDialog {
            project,
            body: format!(
                "{}. What runs in it ends and pending approvals are cancelled.",
                seen.summary(tabs)
            ),
            seen,
            confirm_focused: false,
            presses: PressGuard::new(Instant::now()),
        });
        self.sync_focus(window, cx);
    }

    /// Drops the confirmation, and the read behind it, of a workspace that is gone.
    pub(super) fn prune_workspace_close(&mut self) {
        let projects = self.workspace.projects();
        let gone = |id| !projects.iter().any(|project| project.id == id);
        if self
            .workspace_close
            .as_ref()
            .is_some_and(|dialog| gone(dialog.project))
        {
            self.workspace_close = None;
        }
        if self
            .workspace_close_check
            .as_ref()
            .is_some_and(|check| gone(check.project))
        {
            self.workspace_close_check = None;
        }
    }

    /// Whether the processes of this workspace are being read.
    pub(super) fn is_checking_workspace(&self, project: ProjectId) -> bool {
        self.workspace_close_check
            .as_ref()
            .is_some_and(|check| check.project == project)
    }

    pub(super) fn cancel_workspace_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace_close = None;
        self.workspace_close_check = None;
        self.sync_focus(window, cx);
    }

    /// The dialog stays while the terminals are read again.
    pub(super) fn confirm_workspace_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.workspace_close.as_ref().map(|dialog| dialog.project) else {
            return;
        };
        if self.workspace_close_check.is_none() {
            self.check_workspace_close(project, window, cx);
        }
    }

    pub(super) fn render_workspace_close(
        &self,
        theme: &TermothTheme,
        view: WeakEntity<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.workspace_close.as_ref()?;
        let project = self
            .workspace
            .projects()
            .iter()
            .find(|project| project.id == dialog.project)?;
        let text = ConfirmationText {
            id: "workspace-close",
            title: "Close workspace?".into(),
            body: dialog.body.clone().into(),
            names: vec![ListedName {
                asked: None,
                quote: None,
                name: self.sanitize(&project.name).into(),
                note: None,
            }],
            after: None,
            confirm: "Close workspace".into(),
            confirm_enabled: true,
            destructive: true,
        };
        let actions = DaemonRestartActions {
            on_confirm: {
                let view = view.clone();
                Rc::new(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.confirm_workspace_close(window, cx);
                        cx.notify();
                    });
                })
            },
            on_cancel: Rc::new(move |window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.cancel_workspace_close(window, cx);
                    cx.notify();
                });
            }),
        };
        Some(render_confirmation(
            theme,
            text,
            dialog.confirm_focused,
            &dialog.presses,
            &self.confirmation_scroll,
            &actions,
            None,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_workspace_asks_only_when_it_would_end_something() {
        let pane = |id, status, sample| PaneFacts {
            pane: PaneId(id),
            status: Some(status),
            untouched: false,
            sample,
            marks_commands: false,
            line_editor: false,
            session: false,
        };
        let shell = Some((Some("zsh"), 1));
        let with_child = Some((Some("bash"), 2));
        let idle = pane(1, PaneStatus::Idle, Some((Some("zsh"), 2)));
        assert!(AtStake::of([idle], []).is_empty());
        // After `exec zsh` the end mark never comes: the new shell waits in its line editor.
        let replaced = PaneFacts {
            marks_commands: true,
            line_editor: true,
            ..pane(1, PaneStatus::Working, shell)
        };
        assert!(AtStake::of([replaced], []).is_empty());
        // Nor is a shell without marks, which stays `Working`.
        assert!(AtStake::of([pane(1, PaneStatus::Working, shell)], []).is_empty());

        for busy in [
            pane(1, PaneStatus::Idle, Some((Some("vim"), 2))),
            // A command just typed in a new tab or a shell without marks.
            pane(1, PaneStatus::Working, with_child),
            pane(1, PaneStatus::Idle, Some((None, 0))),
            pane(1, PaneStatus::Idle, None),
            PaneFacts {
                line_editor: false,
                ..replaced
            },
        ] {
            assert!(!AtStake::of([busy], []).is_empty(), "{busy:?}");
        }

        let approval = (PaneId(1), None);
        let seen = AtStake::of([idle], [approval, (PaneId(9), None)]);
        assert_eq!(seen.approvals, BTreeSet::from([approval]));

        let agent = pane(2, PaneStatus::Working, Some((Some("claude"), 3)));
        let now = AtStake::of([idle, agent], [approval]);
        assert!(now.has_more_than(&seen));
        assert!(!seen.has_more_than(&now));

        // What was not known and is now asks again.
        let unread = AtStake::of([pane(2, PaneStatus::Working, None)], []);
        let program = AtStake::of([pane(2, PaneStatus::Working, with_child)], []);
        let agent = AtStake::of([agent], []);
        assert!(program.has_more_than(&unread));
        assert!(agent.has_more_than(&unread));
        assert!(agent.has_more_than(&program));
        assert!(!unread.has_more_than(&program));
    }
}
