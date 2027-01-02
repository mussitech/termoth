//! Closing a pane, a tab or a workspace, restarting a shell and quitting ask first when they
//! would end something.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AnyElement, App, Context, ScrollHandle, SharedString, Task, WeakEntity, Window};
use termoth_monitor::{PaneResourceUsage, PaneTarget, ResourceSampler};
use termoth_protocol::{MthopPeerLocation, PaneId, PanePidInfo, PendingAskSource};
use termoth_pty::ShellJobs;
use termoth_ui::TermothTheme;
use termoth_ui::layout::{ProjectId, TabId};

use super::close_stake::{AtStake, Held, PaneFacts, Running};
use super::{SpawnPurpose, WorkspaceView};
use crate::ask_before_closing::AskBeforeClosing;
use crate::chrome::daemon_restart::{
    ConfirmationText, DaemonRestartActions, ListedName, PressGuard, render_confirmation,
};
use crate::runtime::Look;
use crate::state_persist::Choice;

/// How long a close waits for the processes to be read before it asks without them.
const SAMPLE_WAIT: Duration = Duration::from_millis(500);

/// What a person asked to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseTarget {
    Pane(PaneId),
    Tab(TabId),
    Workspace(ProjectId),
    /// The shell of this pane, replaced by a new one.
    Restart(PaneId),
    /// One window of several, with everything in it.
    Window,
    Quit,
}

impl CloseTarget {
    const fn title(self) -> &'static str {
        match self {
            Self::Pane(_) => "Close pane?",
            Self::Tab(_) => "Close tab?",
            Self::Workspace(_) => "Close workspace?",
            Self::Restart(_) => "Restart shell?",
            Self::Window => "Close window?",
            Self::Quit => "Quit Termoth?",
        }
    }

    const fn confirm(self) -> &'static str {
        match self {
            Self::Pane(_) => "Close pane",
            Self::Tab(_) => "Close tab",
            Self::Workspace(_) => "Close workspace",
            Self::Restart(_) => "Restart shell",
            Self::Window => "Close window",
            Self::Quit => "Quit Termoth",
        }
    }

    const fn consequence(self) -> &'static str {
        match self {
            Self::Pane(_) | Self::Tab(_) | Self::Workspace(_) => "What runs in it ends.",
            Self::Restart(_) => "What runs in it ends and a new shell starts.",
            Self::Window => "Its terminals end, with what runs in them. Other windows stay.",
            Self::Quit => {
                "Every terminal ends, with what runs in it. The layout comes back at the next start."
            }
        }
    }
}

/// Why quitting leaves the terminals running, said before leaving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stays {
    OtherApp,
    OldDaemon,
}

impl Stays {
    const fn sentence(self) -> &'static str {
        match self {
            Self::OtherApp => "Another Termoth is connected, so the terminals keep running.",
            Self::OldDaemon => {
                "The background daemon is from an older version, so the terminals keep running."
            }
        }
    }
}

/// A terminal, and whether nothing ran in it.
type Terminal = (PaneId, bool);

/// The open confirmation. Keyboard focus starts on Cancel. Its text is of the moment `seen` was.
pub(super) struct CloseDialog {
    target: CloseTarget,
    seen: AtStake,
    stays: Option<Stays>,
    body: String,
    names: Vec<ListedName>,
    pub(super) confirm_focused: bool,
    pub(super) presses: PressGuard,
}

/// The processes are being read, after a close or after its confirmation.
pub(super) struct CloseCheck {
    target: CloseTarget,
    terminals: Vec<Terminal>,
    _sample: Task<()>,
    _limit: Task<()>,
}

impl WorkspaceView {
    /// When closing and quitting ask.
    #[must_use]
    pub fn ask_before_closing(&self) -> AskBeforeClosing {
        self.win.ask_before_closing.choice.unwrap_or_default()
    }

    pub fn choose_ask_before_closing(&mut self, choice: AskBeforeClosing, cx: &mut Context<Self>) {
        let unsaved = self.save_choice(Choice::AskBeforeClosing, &choice);
        self.win.ask_before_closing.choose(choice, unsaved);
        cx.notify();
    }

    /// The terminals of a workspace.
    fn terminals_of(&self, project_id: ProjectId, cx: &App) -> Vec<Terminal> {
        let mut panes: Vec<Terminal> = self
            .app
            .model
            .read(cx)
            .windows()
            .projects()
            .filter(|project| project.id == project_id)
            .flat_map(|project| project.tabs.iter())
            .flat_map(|tab| tab.root.pane_ids())
            .map(|pane| (pane, false))
            .collect();
        panes.extend(self.shared.read(cx).resume.shells_of(project_id));
        panes
    }

    /// The terminals that closing `target` ends. Quitting also ends those the daemon lists.
    fn terminals_ending(
        &self,
        target: CloseTarget,
        listed: &[PanePidInfo],
        cx: &App,
    ) -> Vec<Terminal> {
        match target {
            CloseTarget::Pane(pane) | CloseTarget::Restart(pane) => vec![(pane, false)],
            CloseTarget::Tab(tab_id) => self
                .tree(cx)
                .projects()
                .iter()
                .flat_map(|project| project.tabs.iter())
                .filter(|tab| tab.id == tab_id)
                .flat_map(|tab| tab.root.pane_ids())
                .map(|pane| (pane, false))
                .collect(),
            CloseTarget::Workspace(project) => self.terminals_of(project, cx),
            CloseTarget::Window => self
                .tree(cx)
                .projects()
                .iter()
                .flat_map(|project| self.terminals_of(project.id, cx))
                .collect(),
            CloseTarget::Quit => {
                let mut all: Vec<Terminal> = self
                    .app
                    .model
                    .read(cx)
                    .windows()
                    .projects()
                    .flat_map(|project| self.terminals_of(project.id, cx))
                    .collect();
                let known: BTreeSet<PaneId> = all.iter().map(|&(pane, _)| pane).collect();
                all.extend(
                    listed
                        .iter()
                        .filter(|info| !known.contains(&info.pane_id))
                        .map(|info| (info.pane_id, false)),
                );
                all
            }
        }
    }

    fn at_stake(
        &self,
        target: CloseTarget,
        terminals: &[Terminal],
        sample: &[PaneResourceUsage],
        shells: &[(PaneId, ShellJobs)],
        cx: &App,
    ) -> AtStake {
        let shared = self.shared.read(cx);
        let facts = terminals.iter().map(|&(pane, untouched)| {
            let entry = shared.panes.get(&pane);
            PaneFacts {
                pane,
                status: entry.map(|entry| entry.status),
                untouched,
                sample: sample
                    .iter()
                    .find(|usage| usage.pane_id == pane)
                    .map(|usage| (usage.foreground_process.as_deref(), usage.process_count)),
                shell: shells
                    .iter()
                    .find(|(of, _)| *of == pane)
                    .map(|(_, found)| found),
                marks_commands: entry.is_some_and(|entry| entry.last_exit_code.is_some()),
                line_editor: entry.is_some_and(|entry| {
                    let canvas = entry.canvas.read(cx);
                    canvas.viewport().key_mode_state().bracketed_paste
                }),
                session: shared
                    .control_plane
                    .mthop_places
                    .iter()
                    .any(|place| place.location == MthopPeerLocation::InPane(pane)),
            }
        });
        let approvals = shared
            .control_plane
            .pending_asks
            .iter()
            .filter(|ask| ask.source == PendingAskSource::HookApproval)
            // One from no terminal is denied only when the daemon ends.
            .filter(|ask| ask.pane_id.is_some() || target == CloseTarget::Quit)
            .map(|ask| -> Held { (ask.pane_id, ask.approval_id) });
        AtStake::of(facts, approvals)
    }

    /// The one way a person closes something.
    pub(super) fn request_close(
        &mut self,
        target: CloseTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shared.read(cx).leaving
            || self.is_quit_pending()
            || self.refuse_while_disconnected(cx)
        {
            return;
        }
        self.dismiss_inline_rename_if_active(window, cx);
        self.win.workspace_close = None;
        if self.ask_before_closing() == AskBeforeClosing::Never {
            self.win.workspace_close_check = None;
            self.perform_close(target, window, cx);
        } else {
            self.check_close(target, window, cx);
        }
    }

    /// Reads what would end off the UI thread, then closes or asks.
    pub(super) fn check_close(
        &mut self,
        target: CloseTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target != CloseTarget::Quit {
            let terminals = self.terminals_ending(target, &[], cx);
            let (daemon_pid, listed) = self.shared.read(cx).pane_pids.clone();
            self.sample_for_close(target, terminals, daemon_pid, &listed, window, cx);
            return;
        }
        // Who else uses the daemon, and what it runs now.
        let looked = self.shared.read(cx).daemon.look_for_apps();
        let look = cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            let found = looked.await.unwrap_or(Look::NoAnswer);
            let _ = this.update_in(cx, |view, window, cx| {
                view.watch_awaited_dialog(|view| view.looked_before_quit(found, window, cx));
            });
        });
        self.win.workspace_close_check = Some(CloseCheck {
            target,
            terminals: Vec::new(),
            _sample: look,
            _limit: Task::ready(()),
        });
    }

    fn looked_before_quit(&mut self, found: Look, window: &mut Window, cx: &mut Context<Self>) {
        let (daemon_pid, listed) = match found {
            // A daemon this app hosts ends with it, whoever else is connected.
            Look::Apps(apps) if apps.others == 0 || self.shared.read(cx).daemon.hosts_daemon() => {
                (Some(apps.daemon_pid), apps.panes)
            }
            Look::Apps(_) => return self.say_terminals_stay(Stays::OtherApp, window, cx),
            Look::TooOld => return self.say_terminals_stay(Stays::OldDaemon, window, cx),
            // What was last listed is still read, and the daemon still decides.
            Look::NoAnswer => self.shared.read(cx).pane_pids.clone(),
        };
        if self.ask_before_closing() == AskBeforeClosing::Never {
            self.leave(true, cx);
            return;
        }
        // The person was told that they stay: ending them is a new question.
        if self
            .win
            .workspace_close
            .as_ref()
            .is_some_and(|dialog| dialog.stays.is_some())
        {
            self.win.workspace_close = None;
        }
        let terminals = self.terminals_ending(CloseTarget::Quit, &listed, cx);
        self.sample_for_close(
            CloseTarget::Quit,
            terminals,
            daemon_pid,
            &listed,
            window,
            cx,
        );
    }

    /// Says it once; confirmed, the quit goes to the daemon, which decides.
    fn say_terminals_stay(&mut self, stays: Stays, window: &mut Window, cx: &mut Context<Self>) {
        self.win.workspace_close_check = None;
        cx.notify();
        if self
            .win
            .workspace_close
            .as_ref()
            .is_some_and(|dialog| dialog.stays == Some(stays))
        {
            self.win.workspace_close = None;
            self.leave(true, cx);
            return;
        }
        self.show_close_dialog(
            CloseDialog {
                target: CloseTarget::Quit,
                seen: AtStake::default(),
                stays: Some(stays),
                body: stays.sentence().to_owned(),
                names: Vec::new(),
                confirm_focused: false,
                presses: PressGuard::new(Instant::now()),
            },
            window,
            cx,
        );
    }

    fn show_close_dialog(
        &mut self,
        dialog: CloseDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dialog.target == CloseTarget::Quit {
            super::app_quit::bring_forward(window, cx);
        }
        self.close_transient_overlays(cx);
        self.win.confirmation_scroll = ScrollHandle::new();
        self.win.workspace_close = Some(dialog);
        self.sync_focus(window, cx);
    }

    fn sample_for_close(
        &mut self,
        target: CloseTarget,
        terminals: Vec<Terminal>,
        daemon_pid: Option<u32>,
        listed: &[PanePidInfo],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<PaneTarget> = listed
            .iter()
            .filter(|info| terminals.iter().any(|&(pane, _)| pane == info.pane_id))
            .copied()
            .map(PaneTarget::from)
            .collect();
        let read = cx.background_executor().spawn(async move {
            let pids: Vec<u32> = targets
                .iter()
                .filter_map(|target| target.shell_pid)
                .collect();
            let mut found = termoth_pty::shell_jobs(&pids);
            let shells: Vec<(PaneId, ShellJobs)> = targets
                .iter()
                .filter_map(|target| Some((target.pane_id, found.remove(&target.shell_pid?)?)))
                .collect();
            let panes = ResourceSampler::new().sample(daemon_pid, &targets).panes;
            (panes, shells)
        });
        let sample = cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            let (sample, shells) = read.await;
            // A closed window has nothing to close.
            let _ = this.update_in(cx, |view, window, cx| {
                view.watch_awaited_dialog(|view| {
                    view.finish_close_check(&sample, &shells, window, cx)
                });
            });
        });
        let limit = cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
            cx.background_executor().timer(SAMPLE_WAIT).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.watch_awaited_dialog(|view| view.finish_close_check(&[], &[], window, cx));
            });
        });
        self.win.workspace_close_check = Some(CloseCheck {
            target,
            terminals,
            _sample: sample,
            _limit: limit,
        });
    }

    /// The first of the sample and the time limit answers; the other is dropped with the check.
    fn finish_close_check(
        &mut self,
        sample: &[PaneResourceUsage],
        shells: &[(PaneId, ShellJobs)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(check) = self.win.workspace_close_check.take() else {
            return;
        };
        cx.notify();
        let now = self.at_stake(check.target, &check.terminals, sample, shells, cx);
        let ask = match self.win.workspace_close.as_ref() {
            Some(dialog) => now.has_more_than(&dialog.seen),
            None => self.ask_before_closing() == AskBeforeClosing::Always || !now.is_empty(),
        };
        if ask {
            self.open_workspace_close(check.target, now, window, cx);
            return;
        }
        self.win.workspace_close = None;
        self.sync_focus(window, cx);
        if check.target == CloseTarget::Quit || !self.refuse_while_disconnected(cx) {
            self.perform_close(check.target, window, cx);
        }
    }

    /// Ends it; whoever calls has asked where asking was due.
    fn perform_close(&mut self, target: CloseTarget, window: &mut Window, cx: &mut Context<Self>) {
        // The quit under way ends it: nothing is ended twice.
        if self.shared.read(cx).leaving {
            return;
        }
        match target {
            CloseTarget::Pane(pane) => self.close_pane_local_and_remote(pane, window, cx),
            CloseTarget::Tab(tab) => self.close_tab(tab, window, cx),
            CloseTarget::Workspace(project) => self.close_workspace(project, window, cx),
            CloseTarget::Restart(pane) => {
                let cwd = self.pane_cwd_for(pane, cx);
                let purpose = SpawnPurpose::Restart {
                    replacing_pane: pane,
                };
                self.spawn_pane_request(cwd, None, purpose, cx);
            }
            CloseTarget::Window => self.close_this_window(window, cx),
            CloseTarget::Quit => self.leave(true, cx),
        }
    }

    /// The workspace of a terminal, as a person knows it.
    fn workspace_name_of(&self, pane: PaneId, cx: &App) -> Option<SharedString> {
        self.app
            .model
            .read(cx)
            .windows()
            .projects()
            .find(|project| {
                self.terminals_of(project.id, cx)
                    .iter()
                    .any(|t| t.0 == pane)
            })
            .map(|project| self.shared.read(cx).sanitize(&project.name).into())
    }

    /// What is named in the question: each program and where it runs, then each approval.
    fn names_at_stake(&self, target: CloseTarget, stake: &AtStake, cx: &App) -> Vec<ListedName> {
        let shared = self.shared.read(cx);
        let listed = |name: String, word: &str, place: Option<SharedString>| ListedName {
            name: name.into(),
            asked: place.map(|place| (SharedString::from(word.to_owned()), place)),
            quote: None,
            note: None,
        };
        let mut seen = BTreeSet::new();
        let mut names = Vec::new();
        if let CloseTarget::Workspace(project) = target
            && let Some(project) = self.tree(cx).projects().iter().find(|p| p.id == project)
        {
            names.push(listed(shared.sanitize(&project.name), "", None));
        }
        for (&pane, (what, process)) in &stake.running {
            let name = match (process, what) {
                (Some(process), _) => shared.sanitize(process),
                (None, Running::Agent) => "an agent".to_owned(),
                (None, _) => "something".to_owned(),
            };
            let place = self.workspace_name_of(pane, cx);
            let stays = stake.may_stay.get(&pane);
            let noted = stays.is_some() && stays == process.as_ref();
            // Another user's program under an agent has its own line.
            let other = stays
                .filter(|_| !noted)
                .map(|job| (shared.sanitize(job), true));
            for (name, may_stay) in std::iter::once((name, noted)).chain(other) {
                if seen.insert((name.clone(), place.clone(), may_stay)) {
                    let mut listed = listed(name, "in", place.clone());
                    listed.note = may_stay.then(|| "Another user's: it may keep running.".into());
                    names.push(listed);
                }
            }
        }
        for &(pane, approval_id) in &stake.approvals {
            let title = shared
                .control_plane
                .pending_asks
                .iter()
                .find(|ask| ask.pane_id == pane && ask.approval_id == approval_id)
                .map_or_else(|| "approval".to_owned(), |ask| shared.sanitize(&ask.title));
            let place = pane.and_then(|pane| self.workspace_name_of(pane, cx));
            names.push(listed(title, "waiting in", place));
        }
        names
    }

    fn open_workspace_close(
        &mut self,
        target: CloseTarget,
        seen: AtStake,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tabs = match target {
            CloseTarget::Workspace(project) => self
                .tree(cx)
                .projects()
                .iter()
                .find(|candidate| candidate.id == project)
                .map_or(0, |project| project.tabs.len()),
            _ => 0,
        };
        let summary = seen.summary(tabs);
        let mut body = if summary.is_empty() {
            String::new()
        } else {
            format!("{summary}. ")
        };
        body.push_str(target.consequence());
        if !seen.approvals.is_empty() {
            body.push_str(" No waiting approval is approved.");
        }
        let names = self.names_at_stake(target, &seen, cx);
        let dialog = CloseDialog {
            target,
            seen,
            stays: None,
            body,
            names,
            confirm_focused: false,
            presses: PressGuard::new(Instant::now()),
        };
        self.show_close_dialog(dialog, window, cx);
    }

    /// Drops the confirmation, and the read behind it, of something that is gone.
    pub(super) fn prune_workspace_close(&mut self, cx: &App) {
        let tree = self.tree(cx);
        let projects = tree.projects();
        let tabs = || projects.iter().flat_map(|project| project.tabs.iter());
        let gone = |target| match target {
            CloseTarget::Pane(pane) | CloseTarget::Restart(pane) => {
                !tabs().any(|tab| tab.root.contains_pane(pane))
            }
            CloseTarget::Tab(id) => !tabs().any(|tab| tab.id == id),
            CloseTarget::Workspace(id) => !projects.iter().any(|project| project.id == id),
            CloseTarget::Window | CloseTarget::Quit => false,
        };
        if self
            .win
            .workspace_close
            .as_ref()
            .is_some_and(|dialog| gone(dialog.target))
        {
            self.win.workspace_close = None;
        }
        if self
            .win
            .workspace_close_check
            .as_ref()
            .is_some_and(|check| gone(check.target))
        {
            self.win.workspace_close_check = None;
        }
    }

    /// Whether the processes of this workspace are being read.
    pub(super) fn is_checking_workspace(&self, project: ProjectId) -> bool {
        self.win
            .workspace_close_check
            .as_ref()
            .is_some_and(|check| check.target == CloseTarget::Workspace(project))
    }

    /// Whether a quit goes on without the person: confirmed, or no question on screen.
    pub(super) fn is_quit_under_way(&self) -> bool {
        self.win
            .workspace_close_check
            .as_ref()
            .is_some_and(|check| check.target == CloseTarget::Quit)
    }

    /// Whether closing this window is being looked at or asked about.
    pub(super) fn is_asking_to_close_window(&self) -> bool {
        let dialog = self.win.workspace_close.as_ref().map(|d| d.target);
        let check = self.win.workspace_close_check.as_ref().map(|c| c.target);
        dialog == Some(CloseTarget::Window) || check == Some(CloseTarget::Window)
    }

    /// Ends the terminals of this window, drops it from the layout and closes it. The other
    /// windows stay. The last one is the quit.
    fn close_this_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.model.read(cx).windows().len() <= 1 {
            return self.quit_from_window(window, cx);
        }
        let tree = self.tree(cx);
        for project in tree.projects() {
            self.close_workspace(project.id, window, cx);
        }
        let key = self.win.key;
        self.app
            .model
            .update(cx, |model, _| model.close_window(key));
        self.schedule_ui_state_save(cx);
        window.remove_window();
    }

    /// Whether a quit is being looked at or asked about.
    pub(super) fn is_quit_pending(&self) -> bool {
        let dialog = self
            .win
            .workspace_close
            .as_ref()
            .map(|dialog| dialog.target);
        let check = self
            .win
            .workspace_close_check
            .as_ref()
            .map(|check| check.target);
        dialog == Some(CloseTarget::Quit) || check == Some(CloseTarget::Quit)
    }

    pub(super) fn cancel_workspace_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.win.workspace_close = None;
        self.win.workspace_close_check = None;
        self.sync_focus(window, cx);
    }

    /// The dialog stays while the terminals are read again.
    pub(super) fn confirm_workspace_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self
            .win
            .workspace_close
            .as_ref()
            .map(|dialog| dialog.target)
        else {
            return;
        };
        if self.win.workspace_close_check.is_none() {
            self.check_close(target, window, cx);
        }
    }

    pub(super) fn render_workspace_close(
        &self,
        theme: &TermothTheme,
        view: WeakEntity<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.win.workspace_close.as_ref()?;
        let text = ConfirmationText {
            id: "workspace-close",
            title: dialog.target.title().into(),
            body: dialog.body.clone().into(),
            names: dialog.names.clone(),
            after: None,
            confirm: dialog.target.confirm().into(),
            confirm_enabled: true,
            destructive: dialog.stays.is_none(),
            roomy: false,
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
            &self.win.confirmation_scroll,
            &actions,
            None,
        ))
    }
}
