//! Closing a workspace asks first when it would end something.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, Context, ScrollHandle, WeakEntity, Window};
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
use crate::chrome::scroll_hint::scroll_by_key;

/// What the app knows of one terminal of the workspace.
#[derive(Debug, Clone, Copy)]
struct PaneFacts<'a> {
    pane: PaneId,
    /// `None` for a terminal of a tab that has not appeared.
    status: Option<PaneStatus>,
    /// Opened by this window and never shown, so nothing ran in it.
    untouched: bool,
    /// The foreground process and the size of the process tree; `None` before the first sample.
    sample: Option<(Option<&'a str>, usize)>,
    /// The shell marked a command as started and not yet ended.
    command_running: bool,
    /// An `mthop` session is placed in it.
    session: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Running {
    Agent,
    Program,
    Unknown,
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
    if !is_shell_or_wrapper(name) || facts.command_running {
        return Some(Running::Program);
    }
    // A shell script looks like a shell. Only the shell's own mark says that the children of one
    // at its prompt are its helpers.
    (processes > 1 && facts.status != Some(PaneStatus::Idle)).then_some(Running::Unknown)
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
            || self.running.iter().any(|(pane, &what)| {
                seen.running
                    .get(pane)
                    .is_none_or(|&before| what == Running::Agent && before == Running::Program)
            })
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

/// The open confirmation. Keyboard focus starts on Cancel.
pub(super) struct CloseDialog {
    project: ProjectId,
    seen: AtStake,
    confirm_focused: bool,
    presses: PressGuard,
}

impl WorkspaceView {
    fn at_stake_in(&self, project_id: ProjectId) -> AtStake {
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
        let facts = panes.into_iter().map(|(pane, untouched)| {
            let entry = self.panes.get(&pane);
            PaneFacts {
                pane,
                status: entry.map(|entry| entry.status),
                untouched,
                sample: self
                    .monitor_state
                    .pane_usage(pane)
                    .map(|usage| (usage.foreground_process.as_deref(), usage.process_count)),
                // A shell without marks stays `Working` and never reports an exit code.
                command_running: entry.is_some_and(|entry| {
                    entry.status == PaneStatus::Working && entry.last_exit_code.is_some()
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

    fn open_workspace_close(
        &mut self,
        project: ProjectId,
        seen: AtStake,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_transient_overlays(cx);
        self.confirmation_scroll = ScrollHandle::new();
        self.workspace_close = Some(CloseDialog {
            project,
            seen,
            confirm_focused: false,
            presses: PressGuard::new(Instant::now()),
        });
        self.sync_focus(window, cx);
        // For the count on confirm.
        if let Some(monitor) = self.monitor.as_ref() {
            monitor.refresh_now();
        }
    }

    /// Opens the confirmation if closing would end something; `false` if it would not.
    pub(super) fn ask_to_close_workspace(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let at_stake = self.at_stake_in(project);
        if at_stake.is_empty() {
            return false;
        }
        self.open_workspace_close(project, at_stake, window, cx);
        true
    }

    fn cancel_workspace_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace_close = None;
        self.sync_focus(window, cx);
    }

    fn confirm_workspace_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.workspace_close.take() else {
            return;
        };
        let now = self.at_stake_in(dialog.project);
        if now.has_more_than(&dialog.seen) {
            self.open_workspace_close(dialog.project, now, window, cx);
            return;
        }
        self.sync_focus(window, cx);
        if !self.refuse_while_disconnected(cx) {
            self.close_workspace(dialog.project, window, cx);
        }
    }

    /// The open confirmation captures every key. `false` with none open.
    pub(super) fn handle_workspace_close_key(
        &mut self,
        key: &str,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.workspace_close.as_mut() else {
            return false;
        };
        match key {
            "escape" => self.cancel_workspace_close(window, cx),
            "enter" | "space" if !held => {
                let confirm = dialog.confirm_focused;
                // Its auto-repeat must not reach what is behind the dialog.
                if key == "enter" {
                    self.enter_repeat_guard.arm(Instant::now());
                }
                if confirm {
                    self.confirm_workspace_close(window, cx);
                } else {
                    self.cancel_workspace_close(window, cx);
                }
            }
            "tab" | "left" | "right" => dialog.confirm_focused = !dialog.confirm_focused,
            "up" | "down" | "pageup" | "pagedown" | "home" | "end" => {
                scroll_by_key(&self.confirmation_scroll, key);
            }
            _ => {}
        }
        true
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
            body: format!(
                "{}. What runs in it ends and pending approvals are cancelled.",
                dialog.seen.summary(project.tabs.len())
            )
            .into(),
            names: vec![ListedName {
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
            command_running: false,
            session: false,
        };
        let idle = pane(1, PaneStatus::Idle, Some((Some("zsh"), 2)));
        assert!(AtStake::of([idle], []).is_empty());

        for busy in [
            pane(1, PaneStatus::Idle, Some((Some("vim"), 2))),
            pane(1, PaneStatus::Working, Some((Some("bash"), 2))),
            pane(1, PaneStatus::Idle, Some((None, 0))),
            pane(1, PaneStatus::Idle, None),
            PaneFacts {
                command_running: true,
                ..idle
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
    }
}
