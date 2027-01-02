//! Brings back the tabs, and the agent sessions in them, of a daemon that went away.
//!
//! The layout file always holds every tab: the open ones in the tree's order, and in `recall`
//! each one that waits, is starting or failed, with the terminals already opened for it. A live
//! terminal belongs to a waiting tab only by that record, or by this window's own request; any
//! other one gets a tab of its own. Before the first request the record holds a tag for every
//! terminal to open. The daemon keeps the tag with the terminal, so one whose answer was lost, or
//! came to an app already killed, is known all the same.
//!
//! One window at a time has the turn to open tabs (a lock file). The others, and one that let its
//! turn go with tabs left, *follow*: they neither open tabs nor write the file before they have
//! the turn and have read there what was opened meanwhile.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{App, Context, Subscription, Window};
use termoth_daemon::DEFAULT_MAX_PANES;
use termoth_protocol::{
    MthopResumeOutcome, MthopResumeRefusal, MthopResumeRequest, PaneId, PaneStatus, PaneSummary,
    SpawnPaneRequest, TerminalSize, is_shell_or_wrapper,
};
use termoth_ui::SessionBadgeKind;
use termoth_ui::layout::{ProjectId, TabId, WorkspaceTree};

use super::shared_state::SharedState;
use super::{
    ATTACH_WITHOUT_RESIZE, DaemonNotice, JumpTrigger, PendingResume, Selection, WorkspaceView,
    resume_takes_focus, sanitize_local_cwd,
};
use crate::agent_panes::agent_of;
use crate::app_model::{ModelEvent, WindowKey};
use crate::chrome::UNKNOWN_EXIT;
use crate::chrome::agent_view::resume_refusal_text;
use crate::chrome::resume_header::{ResumeButton, ResumeHeader};
use crate::runtime::{ResumedPane, SpawnPurpose, same_daemon};
use crate::session_memory::{Offer, RememberedSession, SessionMemory, offer};
use crate::state_persist::{
    LayoutWrite, PersistedTab, PersistedUiState, PersistedWorkspace, RecallClaim, UiStateSaver,
    random_tag,
};
use crate::tab_recall::{
    add_split_tab, folder_of, keep_recorded, match_workspaces, split_of, tabs_to_follow,
};

/// Pane id polls between two peer lists asked only to remember sessions: `10s`.
const PEER_POLL_EVERY: u32 = 5;
/// The same while the window is not on screen: `60s`. Not never, because the restart the record
/// is for often happens while nobody looks.
const HIDDEN_PEER_POLL_EVERY: u32 = 30;

/// Terminals that opening saved tabs leaves for the person to open, out of the daemon's limit.
const PANES_LEFT_FREE: usize = 8;

/// A saved tab whose terminals are still to be opened. It appears once `tab.opened` has them all.
struct PendingTab {
    /// Tells it from the others: saved pane ids of two daemons can be equal.
    serial: u64,
    project: ProjectId,
    tab: PersistedTab,
    /// A terminal opened for it ended before it appeared. That is made good once.
    lost_one: bool,
}

impl PendingTab {
    /// All its terminals are open; a split also needs a list, `listed`, that showed them alive.
    fn is_ready(&self, listed: bool) -> bool {
        self.missing() == 0 && (listed || self.tab.pane_ids.len() == 1)
    }

    fn missing(&self) -> usize {
        self.tab
            .pane_ids
            .len()
            .saturating_sub(self.tab.opened.len())
    }

    /// Lets go of its terminals: each gets a tab of its own, and this one starts over.
    fn release(&mut self) {
        self.tab.opened.clear();
        self.tab.asked.clear();
    }
}

/// A terminal opened for a tab that has not appeared.
struct HiddenShell {
    size: TerminalSize,
    cwd: Option<PathBuf>,
    /// Opened by this window, so nothing ran in it yet.
    ours: bool,
}

#[derive(Default)]
pub(super) struct ResumeState {
    pub(super) memory: SessionMemory,
    pending: VecDeque<PendingTab>,
    /// Tabs whose shell did not start, kept in the file for the next connection.
    failed: Vec<PendingTab>,
    next_serial: u64,
    shells: HashMap<PaneId, HiddenShell>,
    /// Tags of the live terminals that have one, as last listed.
    tags: Vec<(PaneId, u64)>,
    /// The write of the newest tags asked for. No shell is asked for before it.
    tags_written: Option<LayoutWrite>,
    /// The tab and saved terminal a shell was asked for, until it arrives.
    spawning: Option<(u64, u64)>,
    /// The tab each workspace, of any window, shows while its saved one waits.
    pub(super) standing_in: HashMap<ProjectId, TabId>,
    /// Held while this window has tabs to open.
    claim: Option<RecallClaim>,
    /// The file may say more than this window knows: see the module's text.
    follows: bool,
    /// A save is waiting for this window's turn.
    save_due: Cell<bool>,
    /// Terminals the file did not know at the last look, while another window had the turn.
    unrecorded: HashSet<PaneId>,
    /// The daemon may have terminals this window does not know, or lack some it counts on: list
    /// them before opening more.
    relist: bool,
    /// Lists asked for up to here may lack a shell of a waiting tab: when the last one arrived
    /// here, or when this window got the turn from another one.
    lists_after: Option<Instant>,
    /// Empty shells opened here for a saved terminal, which resuming may replace.
    fresh: HashSet<PaneId>,
    /// Tags of the saved terminals already in a tab here. A file read again may still say they wait.
    placed: HashSet<u64>,
    /// Shells that took the place of one that ended before it could be shown.
    reopened: HashSet<PaneId>,
    /// Terminals attached to here at least once. Outlives a lost connection.
    shown: HashSet<PaneId>,
    /// Terminals whose tab was closed here, which the file of another window may still have.
    closed: HashSet<PaneId>,
    /// Terminals "Resume all" has still to go through.
    queue: VecDeque<PaneId>,
    polls: u32,
    /// Selection and folders as last seen, to save when they change.
    seen: Option<u64>,
}

/// What one window holds of the saved tabs and their sessions.
#[derive(Default)]
pub(super) struct ResumeView {
    hidden: bool,
    /// The presses when a tab of this window last started to stand in for a saved one.
    presses: u64,
    _visibility: Option<Subscription>,
}

impl ResumeView {
    pub(super) const fn is_hidden(&self) -> bool {
        self.hidden
    }

    pub(super) fn watch(window: &mut Window, cx: &mut Context<WorkspaceView>) -> Self {
        let view = cx.weak_entity();
        let visibility = window.observe_window_visibility(move |visibility, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.unsee_mthop_notice(window, cx);
                cx.notify();
                this.win.resume.hidden = !visibility.is_visible();
                if !this.win.resume.hidden {
                    this.shared.read(cx).daemon.list_mthop_peers();
                }
            });
        });
        Self {
            hidden: !window.is_visible(),
            _visibility: Some(visibility),
            ..Self::default()
        }
    }
}

impl ResumeState {
    /// `true` every few polls, when the sessions should be looked at again; `hidden` while no
    /// window is on screen.
    pub(super) fn poll_is_due(&mut self, hidden: bool) -> bool {
        self.polls = self.polls.wrapping_add(1);
        self.polls.is_multiple_of(if hidden {
            HIDDEN_PEER_POLL_EVERY
        } else {
            PEER_POLL_EVERY
        })
    }

    pub(super) fn connection_lost(&mut self) {
        self.memory.connection_lost();
        self.queue.clear();
    }

    /// The shell asked for will get no tab: the next one may be asked for.
    pub(super) fn shell_abandoned(&mut self) {
        self.spawning = None;
    }

    pub(super) fn pane_shown(&mut self, pane_id: PaneId) {
        self.shown.insert(pane_id);
    }

    /// Only a terminal never shown here may get a new shell in its place: the others have a
    /// last screen to keep.
    fn may_replace(&self, pane_id: PaneId) -> bool {
        !self.shown.contains(&pane_id)
    }

    /// Everything here is tied to one daemon's terminal ids. `has_turn` says whether the layout
    /// that follows was read with the claim held.
    pub(super) fn reset(&mut self, has_turn: bool) {
        self.memory.clear();
        self.pending.clear();
        self.failed.clear();
        self.shells.clear();
        self.tags_written = None;
        self.reopened.clear();
        self.shown.clear();
        self.closed.clear();
        self.spawning = None;
        self.follows = !has_turn;
        self.placed.clear();
        self.unrecorded.clear();
        self.relist = false;
        self.fresh.clear();
        self.queue.clear();
        self.standing_in.clear();
        self.seen = None;
    }

    /// Takes the records of the live terminals of a restored tab.
    pub(super) fn adopt_tab(&mut self, tab: &PersistedTab, live: &[PaneId]) {
        for (&pane, session) in &tab.sessions {
            if live.contains(&PaneId(pane)) {
                self.memory.adopt(PaneId(pane), session.clone());
            }
        }
    }

    pub(super) fn set_tags(&mut self, tags: Vec<(PaneId, u64)>) {
        self.tags = tags;
    }

    /// A new connection tries the tabs again that did not start on the last one. Before the
    /// terminals are looked at, so that theirs are not let go.
    pub(super) fn retry_failed(&mut self) {
        self.pending.extend(self.failed.drain(..));
    }

    /// Gives a tag to every terminal still to be opened. `true` if one had none.
    fn tag_missing(&mut self) -> bool {
        let mut added = false;
        for PendingTab { tab, .. } in &mut self.pending {
            for &old in &tab.pane_ids {
                if !tab.opened.contains_key(&old) && !tab.asked.contains_key(&old) {
                    tab.asked.insert(old, random_tag());
                    added = true;
                }
            }
        }
        added
    }

    /// Settles which of the `free` terminals (live and without a tab) belong to waiting tabs, by
    /// the record only, and returns them. A tab that lost one gets another; the second time it
    /// waits for the next connection, and what it still had is let go.
    fn settle(&mut self, free: impl Fn(PaneId) -> bool) -> BTreeSet<PaneId> {
        let before: Vec<usize> = self.waiting().map(PendingTab::missing).collect();
        let waiting = self.pending.iter_mut().chain(&mut self.failed);
        let waiting = waiting.map(|own| &mut own.tab);
        let mut recorded = keep_recorded(waiting, &self.tags, free);
        let pending = std::mem::take(&mut self.pending).into_iter();
        let failed = std::mem::take(&mut self.failed).into_iter();
        let all = pending
            .map(|own| (own, false))
            .chain(failed.map(|own| (own, true)));
        for ((mut own, had_failed), before) in all.zip(before) {
            let missing = own.missing();
            let waits = if had_failed {
                // One found by its tag had started after all.
                missing > 0 && missing >= before
            } else {
                missing > before && std::mem::replace(&mut own.lost_one, true)
            };
            if !waits {
                self.pending.push_back(own);
                continue;
            }
            // While following, they may be on their way to the window that has the turn.
            if !self.follows {
                for &pane in own.tab.opened.values() {
                    recorded.remove(&PaneId(pane));
                }
                own.release();
            }
            self.failed.push(own);
        }
        self.shells.retain(|pane, _| recorded.contains(pane));
        recorded
    }

    /// The tabs to wait for out of a workspace as another window saved it. A terminal closed here
    /// is not waited for, even while the file still has its tab, and neither is a tab placed here.
    fn tabs_from(
        &self,
        workspace: PersistedWorkspace,
        is_live: impl Fn(PaneId) -> bool,
        in_tree: impl Fn(PaneId) -> bool,
    ) -> Vec<PersistedTab> {
        let mut tabs = tabs_to_follow(workspace, is_live, |pane| {
            in_tree(pane) || self.closed.contains(&pane)
        });
        tabs.retain(|tab| !tab.asked.values().any(|tag| self.placed.contains(tag)));
        tabs
    }

    /// The daemon answered for the saved terminal `old` with `pane`, which has a tab already: the
    /// waiting tab no longer asks for it, and what was saved of it goes to that terminal. Returns
    /// its title.
    fn already_in_a_tab(&mut self, serial: u64, old: u64, pane: PaneId) -> Option<String> {
        let index = self.pending.iter().position(|own| own.serial == serial)?;
        let tab = &mut self.pending.get_mut(index)?.tab;
        tab.pane_ids.retain(|&saved| saved != old);
        let session = tab.sessions.remove(&old);
        let title = tab.pane_titles.remove(&old);
        if tab.pane_ids.is_empty() {
            self.placed.extend(tab.asked.values());
            self.pending.remove(index);
        }
        if let Some(session) = session
            && self.memory.record(pane).is_none()
        {
            self.memory.adopt(pane, session);
        }
        title
    }

    fn waiting(&self) -> impl Iterator<Item = &PendingTab> {
        self.pending.iter().chain(&self.failed)
    }

    fn waiting_mut(&mut self) -> impl Iterator<Item = &mut PendingTab> {
        self.pending.iter_mut().chain(&mut self.failed)
    }

    /// Whether this window has the turn and tabs left to open.
    pub(super) fn opens_tabs(&self) -> bool {
        !self.follows && !self.pending.is_empty()
    }

    /// `true` while the file may hold what this window does not know. The save then waits.
    pub(super) fn hold_save(&self) -> bool {
        if self.follows {
            self.save_due.set(true);
        }
        self.follows
    }

    /// While another window opens tabs, a terminal the file does not know may be one it has just
    /// opened: takes the ones not seen before out of `panes`, until the next look at the file.
    pub(super) fn hold_unrecorded(
        &mut self,
        panes: &mut Vec<PaneId>,
        has_tab: impl Fn(PaneId) -> bool,
    ) {
        let before = std::mem::take(&mut self.unrecorded);
        if !self.follows {
            return;
        }
        panes.retain(|&pane| {
            let wait = !has_tab(pane) && !before.contains(&pane);
            if wait {
                self.unrecorded.insert(pane);
            }
            !wait
        });
    }

    pub(super) fn has_recall(&self, project: ProjectId) -> bool {
        self.pending.iter().any(|tab| tab.project == project)
    }

    /// What the file keeps of a workspace's tabs that are not in the tree.
    fn recall_of(&self, project: ProjectId) -> Vec<PersistedTab> {
        self.waiting()
            .filter(|pending| pending.project == project)
            .map(|pending| pending.tab.clone())
            .collect()
    }

    fn queue(&mut self, project: ProjectId, tabs: Vec<PersistedTab>) {
        for mut tab in tabs {
            let mut once = BTreeSet::new();
            tab.pane_ids.retain(|&pane| once.insert(pane));
            if !tab.pane_ids.is_empty() {
                self.next_serial += 1;
                self.pending.push_back(PendingTab {
                    serial: self.next_serial,
                    project,
                    tab,
                    lost_one: false,
                });
            }
        }
    }

    /// Takes the right to open the waiting tabs. Without it they stay waiting, and so in the file.
    pub(super) fn take_claim(&mut self, saver: Option<&UiStateSaver>) -> bool {
        if self.claim.is_none() {
            // Without a file no other window has these tabs.
            self.claim =
                saver.map_or_else(|| Some(RecallClaim::default()), UiStateSaver::claim_recall);
            if self.claim.is_some() {
                self.lists_after = Some(Instant::now());
            }
        }
        self.claim.is_some()
    }

    /// Whether a list of terminals asked for at `asked_at` would catch a shell on its way to a
    /// waiting tab, or may lack one. It is then asked for again.
    pub(super) fn defer_pane_list(&mut self, asked_at: Instant) -> bool {
        self.relist =
            self.spawning.is_some() || self.lists_after.is_some_and(|after| asked_at <= after);
        self.relist
    }

    /// A shell did not start: its tab waits for the next connection and the others go on.
    pub(super) fn recall_failed(&mut self) {
        if let Some((serial, _)) = self.spawning.take()
            && let Some(index) = self
                .pending
                .iter()
                .position(|pending| pending.serial == serial)
            && let Some(pending) = self.pending.remove(index)
        {
            self.failed.push(pending);
        }
        // Only the answer may have been lost.
        self.relist = true;
    }

    pub(super) fn pane_closed(&mut self, closed: PaneId) {
        self.memory.forget(closed);
        if self.shells.remove(&closed).is_some() {
            for waiting in self.waiting_mut() {
                waiting.tab.opened.retain(|_, pane| *pane != closed.0);
            }
        } else {
            self.closed.insert(closed);
        }
    }

    pub(super) fn has_shells(&self, project: ProjectId) -> bool {
        self.waiting()
            .any(|pending| pending.project == project && !pending.tab.opened.is_empty())
    }

    /// The terminals of a workspace's waiting tabs, each with whether this window opened it, so
    /// that nothing ran in it.
    pub(super) fn shells_of(&self, project: ProjectId) -> Vec<(PaneId, bool)> {
        self.waiting()
            .filter(|pending| pending.project == project)
            .flat_map(|pending| pending.tab.opened.values())
            .map(|&pane| PaneId(pane))
            .map(|pane| (pane, self.shells.get(&pane).is_some_and(|shell| shell.ours)))
            .collect()
    }

    /// For a window that went without closing its workspaces: gives up the terminals opened
    /// for its waiting tabs that nothing ran in, and returns them. The tabs stay waiting.
    pub(super) fn release_shells(&mut self, projects: &[ProjectId]) -> Vec<PaneId> {
        let mut unused = Vec::new();
        let shells = &mut self.shells;
        for waiting in self.pending.iter_mut().chain(&mut self.failed) {
            if projects.contains(&waiting.project) {
                waiting.tab.opened.retain(|_, pane| {
                    let ours = shells.get(&PaneId(*pane)).is_some_and(|shell| shell.ours);
                    if ours {
                        shells.remove(&PaneId(*pane));
                        unused.push(PaneId(*pane));
                    }
                    !ours
                });
            }
        }
        unused
    }

    /// Keeps the terminal opened for the place `asked`. `false` when its tab waits no longer.
    fn keep_shell(
        &mut self,
        asked: Option<(u64, u64)>,
        pane_id: PaneId,
        size: TerminalSize,
        cwd: Option<PathBuf>,
    ) -> bool {
        let Some((serial, old)) = asked else {
            return false;
        };
        let mut waiting = self.pending.iter_mut();
        let Some(pending) = waiting.find(|pending| pending.serial == serial) else {
            return false;
        };
        pending.tab.opened.insert(old, pane_id.0);
        // One shell of a split may have ended while the others started: nobody was told.
        self.relist |= pending.missing() == 0 && pending.tab.pane_ids.len() > 1;
        let ours = true;
        self.shells.insert(pane_id, HiddenShell { size, cwd, ours });
        true
    }

    /// Drops the waiting tabs of a workspace the person closed. Returns their terminals, without
    /// any that has a tab in `tree`.
    pub(super) fn drop_workspace(
        &mut self,
        project: ProjectId,
        tree: &WorkspaceTree,
    ) -> Vec<PaneId> {
        let panes: Vec<PaneId> = self
            .waiting()
            .filter(|pending| pending.project == project)
            .flat_map(|pending| pending.tab.opened.values())
            .map(|&pane| PaneId(pane))
            .filter(|&pane| !tree.contains_pane(pane))
            .collect();
        self.pending.retain(|pending| pending.project != project);
        self.failed.retain(|pending| pending.project != project);
        self.standing_in.remove(&project);
        for pane in &panes {
            self.shells.remove(pane);
        }
        panes
    }
}

/// Takes a workspace out of its window. Returns the terminals that end with it.
pub(super) fn take_workspace(
    tree: &mut WorkspaceTree,
    resume: &mut ResumeState,
    project: ProjectId,
) -> Option<Vec<PaneId>> {
    let mut panes = tree.close_project(project).ok()?;
    panes.extend(resume.drop_workspace(project, tree));
    Some(panes)
}

impl WorkspaceView {
    /// Adds the records, folders and the tabs still to be opened to a snapshot of `tree`.
    pub(super) fn write_sessions(
        &self,
        snapshot: &mut PersistedUiState,
        tree: &WorkspaceTree,
        cx: &App,
    ) {
        let shared = self.shared.read(cx);
        // The snapshot lists workspaces and tabs in the tree's order.
        for (saved, project) in snapshot.workspaces.iter_mut().zip(tree.projects()) {
            for tab in &mut saved.tabs {
                for &pane in &tab.pane_ids {
                    if let Some(session) = shared.resume.memory.record(PaneId(pane)) {
                        tab.sessions.insert(pane, session.clone());
                    }
                    if let Some(dir) = shared
                        .panes
                        .get(&PaneId(pane))
                        .and_then(|entry| entry.cwd.as_deref())
                        .and_then(sanitize_local_cwd)
                    {
                        tab.pane_dirs
                            .insert(pane, dir.to_string_lossy().into_owned());
                    }
                }
            }
            saved.recall = shared.resume.recall_of(project.id);
            // One selected tab: the waiting one, until the person leaves the tab standing in.
            if saved.recall.iter().any(|tab| tab.selected) {
                let stands_in =
                    shared.resume.standing_in.get(&project.id) == Some(&project.active_tab);
                let losing = if stands_in {
                    &mut saved.tabs
                } else {
                    &mut saved.recall
                };
                for tab in losing {
                    tab.selected = false;
                }
            }
        }
    }

    /// Saves the layout when the shown tab or a folder changed: neither has an event of its own.
    fn save_moved_layout(&mut self, cx: &mut App) {
        let mut hasher = DefaultHasher::new();
        // Every window's, or two windows would find a change in turn.
        for (_, tree) in self.app.model.read(cx).windows().layout_trees() {
            tree.active_project_id().hash(&mut hasher);
            for project in tree.projects() {
                project.active_tab.hash(&mut hasher);
                for pane in project.tabs.iter().flat_map(|tab| tab.root.pane_ids()) {
                    let panes = &self.shared.read(cx).panes;
                    let cwd = panes.get(&pane).and_then(|entry| entry.cwd.as_deref());
                    cwd.hash(&mut hasher);
                }
            }
        }
        let now = hasher.finish();
        if self.shared.update(cx, |shared, _| {
            shared
                .resume
                .seen
                .replace(now)
                .is_some_and(|was| was != now)
        }) {
            self.autosave_layout(cx);
        }
    }

    /// Takes the saved tabs of a workspace to open.
    pub(super) fn queue_recall(
        &mut self,
        project: ProjectId,
        tabs: Vec<PersistedTab>,
        cx: &mut App,
    ) {
        let windows = self.app.model.read(cx).windows();
        let shown = windows
            .projects()
            .find(|p| p.id == project)
            .map(|p| p.active_tab);
        let own = windows.window_of(project) == Some(self.win.key);
        if tabs.iter().any(|tab| tab.selected)
            && let Some(shown) = shown
        {
            self.shared.update(cx, |shared, _| {
                shared.resume.standing_in.insert(project, shown)
            });
            if own {
                self.win.resume.presses = self.win.presses;
            }
        }
        self.shared
            .update(cx, |shared, _| shared.resume.queue(project, tabs));
        self.keep_waiting_workspaces(cx);
    }

    /// A workspace with tabs still to appear stays when its last open tab closes.
    fn keep_waiting_workspaces(&mut self, cx: &mut App) {
        let waiting: HashSet<ProjectId> = self
            .shared
            .read(cx)
            .resume
            .waiting()
            .map(|tab| tab.project)
            .collect();
        let windows = self.app.model.read(cx).windows();
        let keys: Vec<WindowKey> = windows.iter().map(|(key, _)| key).collect();
        for key in keys {
            self.edit_tree_of(key, cx, |tree| {
                tree.keep_when_empty(|project| waiting.contains(&project))
            });
        }
    }

    /// For a window that follows: asks for the turn and then for the terminals. The answer comes
    /// to [`Self::follow_file`], so with the turn nothing is opened after what both say.
    fn ask_for_turn(&mut self, cx: &mut App) {
        self.shared.update(cx, |shared, _| {
            shared.resume.take_claim(self.ui_state_saver.as_deref());
            shared.daemon.list_panes();
        });
    }

    /// For a window that follows: takes from the file the waiting tabs with what was opened for
    /// them, and the tabs opened meanwhile. It stops following if it has the turn.
    pub(super) fn follow_file(&mut self, is_live: impl Fn(PaneId) -> bool, cx: &mut App) {
        if !self.shared.read(cx).resume.follows {
            return;
        }
        let has_turn = self.shared.read(cx).resume.claim.is_some();
        let latest = self.ui_state_saver.as_deref().map(UiStateSaver::latest);
        let file = match latest.transpose() {
            Ok(latest) => latest,
            Err(err) => {
                tracing::warn!(kind = err.kind(), "could not follow workspace-ui.json");
                self.shared
                    .update(cx, |shared, _| shared.resume.claim = None);
                return;
            }
        };
        if file.as_ref().is_some_and(|latest| latest.superseded) {
            self.shared.read(cx).resume.save_due.set(true);
        }
        // A file of an earlier daemon says nothing new: no window has opened anything yet.
        if let Some(file) = file.and_then(|latest| latest.state).filter(|file| {
            same_daemon(
                file.daemon_stamp(),
                self.shared.read(cx).layout_daemon,
                false,
            )
        }) {
            self.take_waiting_from(file, is_live, cx);
        }
        if has_turn {
            self.shared.update(cx, |shared, _| {
                shared.resume.follows = false;
                // The file was just read, and it must say what is opened from now on.
                shared.hold_autosave.set(false);
            });
        }
    }

    fn take_waiting_from(
        &mut self,
        file: PersistedUiState,
        is_live: impl Fn(PaneId) -> bool,
        cx: &mut App,
    ) {
        let mut saved = file.workspaces;
        let trees = self.app.model.read(cx).windows().layout_trees();
        let projects = || trees.iter().flat_map(|(_, tree)| tree.projects());
        let own: Vec<(&str, &Path)> = projects()
            .map(|project| (project.name.as_str(), project.root_path.as_path()))
            .collect();
        let mut followed = Vec::new();
        for (project, at) in projects().zip(match_workspaces(&own, &saved)) {
            // One not in the file keeps the tabs this window has for it.
            let Some(workspace) = at.and_then(|at| saved.get_mut(at)).map(std::mem::take) else {
                continue;
            };
            let model = self.app.model.read(cx);
            let in_tree = |pane| model.windows().is_placed(pane);
            let tabs = self
                .shared
                .read(cx)
                .resume
                .tabs_from(workspace, &is_live, in_tree);
            followed.push((project.id, tabs));
        }
        self.shared.update(cx, |shared, _| {
            let resume = &mut shared.resume;
            for (project, tabs) in followed {
                resume.pending.retain(|own| own.project != project);
                let (failed, others) = std::mem::take(&mut resume.failed)
                    .into_iter()
                    .partition::<Vec<_>, _>(|own| own.project == project);
                resume.failed = others;
                resume.queue(project, tabs);
                // What did not start here still waits for the next connection.
                let (again, pending) = std::mem::take(&mut resume.pending)
                    .into_iter()
                    .partition::<Vec<_>, _>(|tab| {
                        tab.project == project
                            && tab.missing() > 0
                            && failed
                                .iter()
                                .any(|own| own.tab.pane_ids == tab.tab.pane_ids)
                    });
                resume.pending = pending.into();
                resume.failed.extend(again);
            }
        });
        self.keep_waiting_workspaces(cx);
    }

    /// Saves what had to wait for this window's turn, if it has it now.
    pub(super) fn save_if_due(&mut self, cx: &App) {
        let shared = self.shared.read(cx);
        if !shared.resume.follows && shared.resume.save_due.take() {
            self.schedule_ui_state_save(cx);
        }
    }

    /// The saver's last write, when the app quits: after it nothing more reaches the file.
    pub(super) fn save_before_quit(&mut self, cx: &mut App) {
        self.save_waiting(cx);
        if let Some(saver) = self.ui_state_saver.as_deref() {
            saver.finish();
        }
    }

    /// The last chance of a save that waits. Without the turn it is given up: the file then
    /// belongs to the process opening tabs.
    pub(super) fn save_waiting(&mut self, cx: &mut App) {
        self.record_highlighted_font();
        if self.shared.read(cx).resume.save_due.get() {
            self.shared.update(cx, |shared, _| {
                shared.resume.take_claim(self.ui_state_saver.as_deref())
            });
            // No time to ask which are live: only the ones closed here are known to be gone. The
            // next start drops the others.
            self.follow_file(|_| true, cx);
            self.save_if_due(cx);
        }
    }

    /// Goes on opening the saved tabs on a new connection.
    pub(super) fn resume_recall(&mut self, cx: &mut Context<Self>) {
        self.shared
            .update(cx, |shared, _| shared.resume.spawning = None);
        if !self.shared.read(cx).resume.pending.is_empty() {
            // Known in time, the offers appear with their tabs.
            self.shared.read(cx).daemon.list_mthop_peers();
            if self.shared.read(cx).resume.follows {
                self.ask_for_turn(cx);
            }
        }
        self.spawn_next_recall(cx);
    }

    /// Goes on with what waited for another window, for a list of terminals or for room, and lets
    /// other windows have their turn once nothing is left. `unsaved` keeps the claim until what
    /// this window opened is in the file.
    pub(super) fn poll_recall(&mut self, unsaved: bool, cx: &mut Context<Self>) {
        let has_next = self.next_recall(cx).is_some();
        let resume = &self.shared.read(cx).resume;
        if resume.follows {
            if has_next || resume.relist || resume.save_due.get() || !resume.unrecorded.is_empty() {
                self.ask_for_turn(cx);
            }
        } else if resume.relist || has_next {
            self.spawn_next_recall(cx);
        } else if resume.spawning.is_none() && !unsaved {
            self.shared.update(cx, |shared, _| {
                shared.resume.claim = None;
                // Another window may open them from now on.
                let waits = shared.resume.waiting().next().is_some();
                shared.resume.follows = waits;
            });
        }
    }

    /// The waiting tab to open next: a half open one, then what the person is looking at.
    fn next_recall(&self, cx: &App) -> Option<usize> {
        let shared = self.shared.read(cx);
        let windows = self.app.model.read(cx).windows();
        let shown: usize = windows
            .projects()
            .flat_map(|project| &project.tabs)
            .map(|tab| tab.pane_count())
            .sum();
        let open = shown + shared.resume.shells.len();
        let room = DEFAULT_MAX_PANES.saturating_sub(PANES_LEFT_FREE + open);
        let active = self.tree(cx).active_project_id();
        shared
            .resume
            .pending
            .iter()
            .enumerate()
            .filter(|(_, pending)| pending.missing() > 0)
            .filter(|(_, pending)| windows.window_of(pending.project).is_some())
            .filter(|(_, pending)| pending.missing() <= room || open == 0)
            .min_by_key(|(_, pending)| {
                (
                    pending.tab.opened.is_empty(),
                    !pending.tab.selected,
                    Some(pending.project) != active,
                )
            })
            .map(|(index, _)| index)
    }

    /// Asks for the next empty shell of the tabs being reopened. One at a time, so that many
    /// tabs neither start at once nor hold the first back.
    pub(super) fn spawn_next_recall(&mut self, cx: &mut Context<Self>) {
        if self.shared.read(cx).resume.spawning.is_some() || self.shared.read(cx).resume.follows {
            return;
        }
        if self.shared.read(cx).resume.relist {
            self.shared.read(cx).daemon.list_panes();
            return;
        }
        let Some(index) = self.next_recall(cx) else {
            return;
        };
        if self
            .shared
            .update(cx, |shared, _| shared.resume.tag_missing())
        {
            self.autosave_layout(cx);
            // One write for all, and the shells wait for it where nothing else does.
            self.shared.update(cx, |shared, _| {
                shared.resume.tags_written = self.ui_state_saver.as_deref().map(UiStateSaver::hurry)
            });
        }
        let Some(pending) = self.shared.read(cx).resume.pending.get(index) else {
            return;
        };
        let Some(&old) = pending
            .tab
            .pane_ids
            .iter()
            .find(|old| !pending.tab.opened.contains_key(old))
        else {
            return;
        };
        let Some(&tag) = pending.tab.asked.get(&old) else {
            return;
        };
        let root = self
            .app
            .model
            .read(cx)
            .windows()
            .projects()
            .find(|project| project.id == pending.project)
            .and_then(|project| sanitize_local_cwd(project.root_path.to_str()?))
            .unwrap_or_else(|| self.shared.read(cx).default_cwd.clone());
        let request = SpawnPaneRequest {
            cwd: Some(
                folder_of(&pending.tab, old, &root)
                    .to_string_lossy()
                    .into_owned(),
            ),
            shell: self.shell_for_new_terminal(),
            args: Vec::new(),
            env: Vec::new(),
            size: self.default_terminal_size(cx),
        };
        let purpose = SpawnPurpose::Recall {
            fallback: root,
            tag,
        };
        let (asked, asker) = ((pending.serial, old), self.win.key);
        self.shared.update(cx, |shared, _| {
            shared.resume.spawning = Some(asked);
            let written = shared.resume.tags_written.clone();
            shared
                .daemon
                .spawn_pane_after(request, None, purpose, written, asker);
        });
    }

    /// Keeps an opened shell and, once its tab has them all, shows the tab.
    pub(super) fn place_recalled(
        &mut self,
        pane_id: PaneId,
        size: TerminalSize,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asked = self.shared.update(cx, |shared, _| {
            shared.resume.lists_after = Some(Instant::now());
            shared.resume.spawning.take()
        });
        let windows = self.app.model.read(cx).windows();
        let (holder, placed) = (windows.holder(pane_id), windows.is_placed(pane_id));
        if placed {
            // The same tag was asked for before: this terminal got its tab meanwhile.
            if let Some((serial, old)) = asked {
                if let Some(title) = self.shared.update(cx, |shared, _| {
                    shared.resume.already_in_a_tab(serial, old, pane_id)
                }) && let Some(holder) = holder
                {
                    let _ = self
                        .edit_tree_of(holder, cx, |tree| tree.rename_pane(pane_id, Some(title)));
                }
                self.shared.update(cx, |shared, _| {
                    shared.show_offers();
                    // A split left with terminals all open is checked against a list first.
                    shared.resume.relist |= shared
                        .resume
                        .pending
                        .iter()
                        .any(|own| own.missing() == 0 && own.tab.pane_ids.len() > 1);
                });
                self.keep_waiting_workspaces(cx);
                self.autosave_layout(cx);
            }
        } else if self.shared.update(cx, |shared, _| {
            shared.resume.keep_shell(asked, pane_id, size, cwd)
        }) {
            self.autosave_layout(cx);
            // A daemon that keeps no tags has only this to tell whose it is after a crash.
            if let Some(saver) = self.ui_state_saver.as_deref() {
                saver.hurry();
            }
        } else if asked.is_some() {
            // The person closed its workspace meanwhile.
            self.shared.read(cx).daemon.close_pane(pane_id, false);
        } else {
            self.shared
                .update(cx, |shared, _| shared.resume.relist = true);
        }
        self.show_ready_recalls(false, window, cx);
        self.spawn_next_recall(cx);
        if self.shared.read(cx).resume.pending.is_empty() {
            self.shared.read(cx).daemon.list_mthop_peers();
        }
    }

    /// Settles which of the `live` terminals belong to waiting tabs, and returns them.
    pub(super) fn adopt_recorded(
        &mut self,
        live: &HashMap<PaneId, PaneSummary>,
        cx: &mut App,
    ) -> BTreeSet<PaneId> {
        let model = self.app.model.read(cx);
        let placed: HashSet<PaneId> = live
            .keys()
            .copied()
            .filter(|pane| model.windows().is_placed(*pane))
            .collect();
        let free = |pane: PaneId| {
            live.get(&pane)
                .is_some_and(|pane| !matches!(pane.status, PaneStatus::Exited { .. }))
                && !placed.contains(&pane)
        };
        self.shared.update(cx, |shared, _| {
            let recorded = shared.resume.settle(free);
            for pane in recorded.iter().filter_map(|pane| live.get(pane)) {
                shared
                    .resume
                    .shells
                    .entry(pane.pane_id)
                    .or_insert_with(|| HiddenShell {
                        size: pane.size,
                        cwd: pane.cwd.as_deref().and_then(sanitize_local_cwd),
                        ours: false,
                    });
            }
            recorded
        })
    }

    /// [`Self::show_own_recalls`], and has each other window show its own.
    pub(super) fn show_ready_recalls(
        &mut self,
        listed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_own_recalls(listed, window, cx);
        let windows = self.app.model.read(cx).windows();
        let others: BTreeSet<WindowKey> = self
            .shared
            .read(cx)
            .resume
            .pending
            .iter()
            .filter(|pending| pending.is_ready(listed))
            .filter_map(|pending| windows.window_of(pending.project))
            .filter(|key| *key != self.win.key)
            .collect();
        for window in others {
            self.tell_other_windows(ModelEvent::Recalls { window, listed }, cx);
        }
    }

    /// Shows every waiting tab of this window whose terminals are all open. A split waits until
    /// a list of terminals, `listed`, has shown them all alive.
    pub(super) fn show_own_recalls(
        &mut self,
        listed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        while let Some(index) = {
            let windows = self.app.model.read(cx).windows();
            let pending = &self.shared.read(cx).resume.pending;
            pending.iter().position(|pending| {
                pending.is_ready(listed) && windows.window_of(pending.project) == Some(self.win.key)
            })
        } {
            if let Some(pending) = self
                .shared
                .update(cx, |shared, _| shared.resume.pending.remove(index))
            {
                self.show_recalled(pending, window, cx);
                self.keep_waiting_workspaces(cx);
            }
        }
    }

    /// Adds a reopened tab in its saved place. The person's selection moves only from a tab that
    /// stood in for this one, with nothing done since.
    fn show_recalled(
        &mut self,
        mut pending: PendingTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = pending.project;
        let mut ids = BTreeMap::new();
        let mut folder = None;
        for old in &pending.tab.pane_ids {
            let Some(&pane) = pending.tab.opened.get(old) else {
                continue;
            };
            let pane = PaneId(pane);
            if self.is_placed(pane, cx) {
                continue;
            }
            ids.insert(*old, pane);
            let Some(shell) = self
                .shared
                .update(cx, |shared, _| shared.resume.shells.remove(&pane))
            else {
                continue;
            };
            let (cols, rows) = (shell.size.cols.max(1), shell.size.rows.max(1));
            self.ensure_pane_entry(pane, cols, rows, window, cx);
            self.shared.update(cx, |shared, _| {
                shared.fill_cwd(pane, shell.cwd.as_deref());
                if shell.ours {
                    shared.resume.fresh.insert(pane);
                }
            });
            if let Some(cwd) = &shell.cwd {
                self.watch_path(cwd);
            }
            folder = folder.or(shell.cwd);
        }
        let tab_id: TabId = self.alloc_tab_id();
        let title = self.sanitized_tab_fallback_title(
            folder
                .as_deref()
                .unwrap_or(&self.shared.read(cx).default_cwd),
            cx,
        );
        let stood_in = self
            .tree(cx)
            .projects()
            .iter()
            .find(|p| p.id == project)
            .map(|p| p.active_tab)
            .filter(|shown| self.shared.read(cx).resume.standing_in.get(&project) == Some(shown));
        let held = Selection::held(&self.tree(cx));
        let prev_pane = self.tree(cx).active_pane();
        let added = split_of(&pending.tab, &ids).is_some_and(|root| {
            self.edit_tree(cx, |tree| {
                add_split_tab(tree, project, tab_id, title, &root)
            })
            .is_ok()
        });
        if !added {
            // Nothing is closed: the next list gives each of them a tab of its own.
            pending.release();
            for pane in ids.values() {
                let _ = self.edit_tree(cx, |tree| tree.close_pane(*pane));
            }
            self.shared.update(cx, |shared, _| {
                for pane in ids.values() {
                    shared.panes.remove(pane);
                    shared.resume.fresh.remove(pane);
                }
                shared.resume.relist = true;
                shared.resume.failed.push(pending);
            });
            for pane in ids.values() {
                self.win.canvases.remove(pane);
            }
            return;
        }
        let tab = pending.tab;
        self.shared.update(cx, |shared, _| {
            shared.resume.placed.extend(tab.asked.values())
        });
        if let Some(custom) = tab.custom_title.clone() {
            let _ = self.edit_tree(cx, |tree| tree.rename_tab(tab_id, Some(custom)));
        }
        if tab.pinned {
            let _ = self.edit_tree(cx, |tree| tree.toggle_pin_tab(tab_id));
        }
        if let Some(position) = tab.position {
            // Saved places count the tabs still to be opened, which are not there yet.
            let missing = self
                .shared
                .read(cx)
                .resume
                .waiting()
                .filter(|other| other.project == project)
                .filter(|other| other.tab.position.is_some_and(|other| other < position))
                .count();
            let _ = self.edit_tree(cx, |tree| {
                tree.reorder_tab(tab_id, project, position - missing.min(position))
            });
        }
        if let Some(held) = held {
            self.edit_tree(cx, |tree| held.restore(tree));
        }
        let active = self.tree(cx).active_project_id();
        if let Some(shown) = stood_in {
            if tab.selected {
                self.shared
                    .update(cx, |shared, _| shared.resume.standing_in.remove(&project));
                if active != Some(project) || self.win.presses == self.win.resume.presses {
                    let _ = self.edit_tree(cx, |tree| tree.select_tab(project, tab_id));
                }
                if let Some(active) = active {
                    let _ = self.edit_tree(cx, |tree| tree.select_project(active));
                }
            } else if shown == TabId(0) {
                // The first tab of a workspace that had none.
                self.shared.update(cx, |shared, _| {
                    shared.resume.standing_in.insert(project, tab_id)
                });
            }
        }
        for (old, &pane) in &ids {
            if let Some(title) = tab.pane_titles.get(old) {
                let _ = self.edit_tree(cx, |tree| tree.rename_pane(pane, Some(title.clone())));
            }
            if let Some(session) = tab.sessions.get(old) {
                self.shared.update(cx, |shared, _| {
                    shared.resume.memory.adopt(pane, session.clone())
                });
            }
            self.refresh_tab_metadata_for_pane(pane, cx);
            self.shared
                .read(cx)
                .daemon
                .attach_pane(pane, ATTACH_WITHOUT_RESIZE);
        }
        self.shared.update(cx, |shared, _| shared.show_offers());
        if self
            .tree(cx)
            .active_tab()
            .is_some_and(|tab| tab.id == tab_id)
        {
            self.evict_hidden_tab_images(Some(window), cx);
            self.sync_find_after_pane_switch(prev_pane, cx);
            self.sync_focus(window, cx);
        }
        self.shared.read(cx).daemon.list_pane_pids();
        self.autosave_layout(cx);
    }

    /// A terminal to attach to has ended, so nobody told how. One already shown here stays as
    /// ended. For one never shown a fresh shell takes its place, once: if that one ends the same
    /// way, the place stays as ended.
    pub(super) fn replace_gone(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        let tree = self.tree(cx);
        let Some(project) = tree
            .projects()
            .iter()
            .find(|p| p.tabs.iter().any(|tab| tab.root.contains_pane(pane_id)))
        else {
            return;
        };
        let root = project
            .root_path
            .to_str()
            .and_then(sanitize_local_cwd)
            .unwrap_or_else(|| self.shared.read(cx).default_cwd.clone());
        let ended = PaneStatus::Exited { code: UNKNOWN_EXIT };
        let cwd = self.shared.update(cx, |shared, _| {
            let entry = shared.panes.get_mut(&pane_id)?;
            // An exit already heard keeps its code.
            if !matches!(entry.status, PaneStatus::Exited { .. }) {
                entry.status = ended;
            }
            entry.cwd.as_deref().and_then(sanitize_local_cwd)
        });
        self.sync_pane_attention(pane_id, cx);
        if !self.shared.read(cx).resume.may_replace(pane_id) {
            return;
        }
        if self.shared.read(cx).resume.reopened.contains(&pane_id) {
            self.win.notices.daemon_failed(DaemonNotice {
                text: "A terminal ended right after it was opened".to_owned(),
                important: false,
            });
            return;
        }
        let request = SpawnPaneRequest {
            cwd: Some(
                cwd.as_deref()
                    .unwrap_or(&root)
                    .to_string_lossy()
                    .into_owned(),
            ),
            shell: self.shell_for_new_terminal(),
            args: Vec::new(),
            env: Vec::new(),
            size: self.default_terminal_size(cx),
        };
        let purpose = SpawnPurpose::Reopen {
            dead: pane_id,
            fallback: root,
        };
        self.shared
            .read(cx)
            .daemon
            .spawn_pane(request, None, purpose, self.win.key);
    }

    /// Puts the shell of [`Self::replace_gone`] where the ended terminal is.
    pub(super) fn place_reopened(
        &mut self,
        dead: PaneId,
        pane_id: PaneId,
        size: TerminalSize,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tree(cx).contains_pane(dead) {
            // The person closed it meanwhile.
            self.shared.read(cx).daemon.close_pane(pane_id, false);
            return;
        }
        // A list of terminals may have been faster and given it a tab.
        let _ = self.edit_tree(cx, |tree| tree.close_pane(pane_id));
        let prev_pane = self.tree(cx).active_pane();
        if self
            .edit_tree(cx, |tree| tree.replace_pane(dead, pane_id))
            .is_err()
        {
            self.shared.read(cx).daemon.list_panes();
            return;
        }
        if self.win.keyless_pane == Some(dead) {
            // Typing was not meant for the shell that takes its place either.
            self.win.keyless_pane = Some(pane_id);
        }
        let session = self.shared.read(cx).resume.memory.record(dead).cloned();
        self.forget_replaced(dead, window, cx);
        let (cols, rows) = (size.cols.max(1), size.rows.max(1));
        self.ensure_pane_entry(pane_id, cols, rows, window, cx);
        self.shared.update(cx, |shared, _| {
            shared.fill_cwd(pane_id, cwd.as_deref());
            shared.resume.fresh.insert(pane_id);
            shared.resume.reopened.insert(pane_id);
        });
        if let Some(cwd) = &cwd {
            self.watch_path(cwd);
        }
        if let Some(session) = session {
            let offered = true;
            let session = RememberedSession { offered, ..session };
            self.shared.update(cx, |shared, _| {
                shared.resume.memory.adopt(pane_id, session);
                shared.daemon.list_mthop_peers();
            });
        }
        self.refresh_tab_metadata_for_pane(pane_id, cx);
        self.prune_stale_overlays(cx);
        self.shared
            .read(cx)
            .daemon
            .attach_pane(pane_id, ATTACH_WITHOUT_RESIZE);
        self.sync_find_after_pane_switch(prev_pane, cx);
        self.sync_focus(window, cx);
        self.shared.read(cx).daemon.list_pane_pids();
        self.autosave_layout(cx);
    }

    /// Drops what this window keeps of a terminal whose place another one has taken.
    fn forget_replaced(&mut self, pane_id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        self.cleanup_closed_pane_control_plane(pane_id, cx);
        self.discard_pane(pane_id, window, cx);
    }

    /// Names the tabs after the sessions as now known.
    pub(super) fn show_sessions(&mut self, cx: &mut App) {
        let panes: Vec<PaneId> = self.shared.read(cx).panes.keys().copied().collect();
        for pane in panes {
            self.refresh_tab_metadata_for_pane(pane, cx);
        }
    }

    /// The session a terminal was resumed with, which names it while it runs.
    pub(super) fn resumed_name<'a>(&self, pane_id: PaneId, cx: &'a App) -> Option<&'a str> {
        self.shared
            .read(cx)
            .resume
            .memory
            .record(pane_id)
            .filter(|session| session.resumed && !session.offered)
            .map(|session| session.name.as_str())
    }

    fn offer_for<'a>(
        &self,
        pane_id: PaneId,
        cx: &'a App,
    ) -> Option<(&'a RememberedSession, Option<Offer>)> {
        let shared = self.shared.read(cx);
        let session = shared.resume.memory.strip(pane_id)?;
        let peers = &shared.control_plane;
        let offer = offer(session, &peers.mthop_peers, &peers.mthop_places);
        Some((session, offer))
    }

    fn request_for(&self, pane_id: PaneId, cx: &App) -> Option<MthopResumeRequest> {
        match self.offer_for(pane_id, cx)?.1? {
            Offer::Resume(request) | Offer::UsedSince(request) => Some(request),
            Offer::Blocked(_) | Offer::Forgotten | Offer::Elsewhere(_) => None,
        }
    }

    /// `true` for a session that is still what this terminal was running, as far as can be told.
    fn resumes_with_all(&self, pane_id: PaneId, cx: &App) -> bool {
        matches!(
            self.offer_for(pane_id, cx),
            Some((_, Some(Offer::Resume(_))))
        )
    }

    /// Terminals "Resume all" goes through, in the order the sidebar shows them.
    pub(super) fn resumable_panes(&self, cx: &App) -> Vec<PaneId> {
        self.tree(cx)
            .projects()
            .iter()
            .flat_map(|project| &project.tabs)
            .flat_map(|tab| tab.root.pane_ids())
            .filter(|&pane| self.resumes_with_all(pane, cx))
            .collect()
    }

    /// The header state of a terminal, if it has something to say.
    pub(super) fn resume_header(
        &self,
        pane_id: PaneId,
        resumable: &[PaneId],
        cx: &App,
    ) -> Option<ResumeHeader> {
        let shared = self.shared.read(cx);
        let (session, offer) = self.offer_for(pane_id, cx)?;
        const WAS_RUNNING: &str = "was running here";
        // The detail with whether it must be read, and the button.
        let (detail, matters, button) = match offer {
            Some(offer @ (Offer::Resume(_) | Offer::UsedSince(_))) => {
                let (detail, matters) = match shared.resume.memory.error(pane_id) {
                    Some(error) => (error.to_owned(), true),
                    None if matches!(offer, Offer::UsedSince(_)) => ("used since".to_owned(), true),
                    None => (WAS_RUNNING.to_owned(), false),
                };
                let resuming = shared
                    .peer_resume
                    .is_some_and(|pending| pending.slot == Some(pane_id));
                let button = if resuming {
                    ResumeButton::Resuming
                } else {
                    ResumeButton::Resume
                };
                (detail, matters, button)
            }
            Some(Offer::Blocked(why)) => (
                resume_refusal_text(why).to_owned(),
                true,
                ResumeButton::None,
            ),
            Some(Offer::Forgotten) => (
                "mthop no longer knows it".to_owned(),
                true,
                ResumeButton::None,
            ),
            Some(Offer::Elsewhere(there))
                if there != pane_id && self.tree(cx).contains_pane(there) =>
            {
                (
                    "is open in another terminal".to_owned(),
                    false,
                    ResumeButton::GoThere,
                )
            }
            Some(Offer::Elsewhere(_)) => return None,
            None if !shared.daemon.accepts_pane_ops() => {
                (WAS_RUNNING.to_owned(), false, ResumeButton::Offline)
            }
            None => return None,
        };
        let colon = if matters { ":" } else { "" };
        Some(ResumeHeader {
            name: format!("{}{colon}", session.name).into(),
            detail: detail.into(),
            detail_matters: matters,
            badge: match session.tool.as_deref() {
                Some("claude") => SessionBadgeKind::Claude,
                Some("agy") => SessionBadgeKind::Antigravity,
                Some("codex") => SessionBadgeKind::Codex,
                _ => SessionBadgeKind::Mthop,
            },
            button,
            resume_all: resumable.len() >= 2
                && resumable.first() == Some(&pane_id)
                && shared.resume.queue.is_empty(),
        })
    }

    /// The header's button: to where the session is open, or else resume it here.
    pub(super) fn resume_or_go(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.offer_for(pane_id, cx).and_then(|(_, offer)| offer) {
            Some(Offer::Elsewhere(there)) => {
                self.open_peer_pane(there, JumpTrigger::Pointer, window, cx);
            }
            _ => self.resume_here(pane_id, cx),
        }
    }

    /// Resumes the session a terminal was running, into that terminal's place.
    pub(super) fn resume_here(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        let Some(request) = self.request_for(pane_id, cx) else {
            return;
        };
        if self.shared.read(cx).peer_resume.is_some() || self.refuse_while_disconnected(cx) {
            return;
        }
        self.shared
            .update(cx, |shared, _| shared.resume.memory.clear_error(pane_id));
        let size = self.resumed_size(pane_id, cx);
        if self
            .shared
            .read(cx)
            .daemon
            .resume_mthop_session(request, size)
        {
            let asked = self.person_at(cx);
            self.shared.update(cx, |shared, _| {
                shared.peer_resume = Some(PendingResume {
                    key: request.key,
                    asked,
                    slot: Some(pane_id),
                })
            });
        }
        cx.notify();
    }

    /// The size a terminal taking this one's place has: it runs an agent, whose bar takes the
    /// header the offer had, so it is not resized again.
    fn resumed_size(&self, pane_id: PaneId, cx: &App) -> TerminalSize {
        self.shared
            .read(cx)
            .panes
            .get(&pane_id)
            .and_then(|entry| entry.canvas.read(cx).painted_size())
            .unwrap_or_else(|| self.default_terminal_size(cx))
    }

    pub(super) fn resume_all(&mut self, cx: &mut Context<Self>) {
        let panes = self.resumable_panes(cx).into();
        self.shared
            .update(cx, |shared, _| shared.resume.queue = panes);
        self.resume_next(cx);
    }

    /// Starts the next session of "Resume all" once no resume is pending.
    pub(super) fn resume_next(&mut self, cx: &mut Context<Self>) {
        while self.shared.read(cx).peer_resume.is_none() {
            let Some(pane) = self
                .shared
                .update(cx, |shared, _| shared.resume.queue.pop_front())
            else {
                return;
            };
            if self.resumes_with_all(pane, cx) {
                self.resume_here(pane, cx);
            }
        }
    }

    /// Lists the palette commands that apply right now.
    pub(super) fn sync_resume_commands(&mut self, cx: &mut App) {
        self.save_moved_layout(cx);
        let resumable = self.resumable_panes(cx);
        let active = self.tree(cx).active_pane();
        self.win.palette.offer_resume_here =
            active.is_some_and(|pane| self.request_for(pane, cx).is_some());
        self.win.palette.offer_resume_all = resumable.len() >= 2;
        self.win.palette.offer_dismiss_resume =
            active.is_some_and(|pane| self.offer_for(pane, cx).is_some());
    }

    pub(super) fn dismiss_resume(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        self.shared.update(cx, |shared, _| {
            shared.resume.memory.forget(pane_id);
            shared.resume.queue.retain(|&pane| pane != pane_id);
        });
        self.schedule_ui_state_save(cx);
        cx.notify();
    }

    /// The answer to a resume asked from a terminal's header.
    pub(super) fn finish_slot_resume(
        &mut self,
        pending: PendingResume,
        slot: PaneId,
        outcome: Result<MthopResumeOutcome, String>,
        pane: ResumedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok(MthopResumeOutcome::Started(new_pane))
            | Ok(MthopResumeOutcome::Refused(MthopResumeRefusal::AlreadyResuming(Some(
                new_pane,
            )))) => self.place_resumed(pending, slot, new_pane, pane, window, cx),
            Ok(MthopResumeOutcome::Refused(why)) => {
                let text = resume_refusal_text(why).to_owned();
                self.shared.update(cx, |shared, _| {
                    shared.resume.memory.set_error(slot, text);
                    shared.daemon.list_mthop_peers();
                });
            }
            Ok(MthopResumeOutcome::Failed(reason)) | Err(reason) => {
                // The request may have gone through all the same.
                self.shared.read(cx).daemon.list_panes();
                self.shared.update(cx, |shared, _| {
                    shared.resume_unheard |= matches!(pane, ResumedPane::Lost);
                    let reason = shared.sanitize(&reason);
                    shared.resume.memory.set_error(slot, reason);
                });
            }
        }
        self.resume_next(cx);
        cx.notify();
    }

    /// Gives the resumed terminal the place of the empty shell, or a tab of its own when that
    /// shell was used.
    fn place_resumed(
        &mut self,
        pending: PendingResume,
        slot: PaneId,
        new_pane: PaneId,
        pane: ResumedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self
            .shared
            .read(cx)
            .resume
            .memory
            .record(slot)
            .cloned()
            .map(|session| RememberedSession {
                offered: false,
                resumed: true,
                ..session
            });
        let untouched = self.shared.read(cx).resume.fresh.contains(&slot)
            && !self.shared.read(cx).resume.memory.was_typed_in(slot)
            && self
                .shared
                .read(cx)
                .panes
                .get(&slot)
                .is_some_and(|entry| entry.last_exit_code.is_none())
            && self
                .monitor_state
                .foreground_process(slot)
                .is_none_or(is_shell_or_wrapper);
        let summary: Option<PaneSummary> = match &pane {
            ResumedPane::Listed(summary) => Some(summary.clone()),
            _ => None,
        };
        let now = self.person_at(cx);
        let follow = resume_takes_focus(pending.asked, now, self.has_modal_or_inline_focus());
        // One another window holds stays there, and the shell here stays too.
        let elsewhere = self.is_held_elsewhere(new_pane, cx);
        if elsewhere && follow && window.is_window_active() {
            self.show_where_held(new_pane, cx);
        }
        // A list of terminals may have been faster and given it a tab. One the person has named,
        // pinned or split stays, and is gone to instead.
        let arranged = self
            .tree(cx)
            .projects()
            .iter()
            .flat_map(|project| &project.tabs)
            .find(|tab| tab.root.contains_pane(new_pane))
            .is_some_and(|tab| {
                tab.custom_title.is_some()
                    || tab.pinned
                    || !tab.pane_titles.is_empty()
                    || tab.pane_count() > 1
            });
        if untouched
            && !arranged
            && summary.is_some()
            && self.tree(cx).active_pane() != Some(new_pane)
        {
            let _ = self.edit_tree(cx, |tree| tree.close_pane(new_pane));
        }
        let replaced = match summary {
            Some(summary)
                if untouched
                    && !elsewhere
                    && self
                        .edit_tree(cx, |tree| tree.replace_pane(slot, new_pane))
                        .is_ok() =>
            {
                self.forget_replaced(slot, window, cx);
                self.shared.read(cx).daemon.close_pane(slot, false);
                if !follow && self.tree(cx).active_pane() == Some(new_pane) {
                    // What the person types next was not meant for the agent.
                    self.win.keyless_pane = Some(new_pane);
                }
                let keep = Selection::held(&self.tree(cx));
                self.sync_panes(vec![summary], keep, false, window, cx);
                self.shared.read(cx).daemon.list_pane_pids();
                true
            }
            _ => false,
        };
        if !replaced && !elsewhere {
            self.show_resumed(pending.asked, new_pane, pane, window, cx);
        }
        if self.is_placed(new_pane, cx) {
            self.shared
                .update(cx, |shared, _| shared.resume.memory.forget(slot));
            if let Some(session) = session {
                if let Some(kind) = session.tool.as_deref().and_then(agent_of) {
                    self.shared.update(cx, |shared, _| {
                        shared
                            .agent_bar
                            .panes
                            .expect(new_pane, kind, Instant::now())
                    });
                }
                self.shared.update(cx, |shared, _| {
                    shared.resume.memory.adopt(new_pane, session)
                });
                self.refresh_tab_metadata_for_pane(new_pane, cx);
            }
            self.schedule_ui_state_save(cx);
        }
    }
}

impl SharedState {
    /// Settles the offers against the sessions as now known.
    pub(super) fn show_offers(&mut self) {
        let peers = &self.control_plane;
        self.resume
            .memory
            .show_offers(&peers.mthop_peers, &peers.mthop_places);
    }

    /// Learns from the latest peer list which terminal runs which session. `true` when that
    /// changed, for [`Self::show_sessions`].
    pub(super) fn observe_sessions(&mut self) -> bool {
        let live: HashSet<PaneId> = self
            .panes
            .iter()
            .filter(|(_, entry)| !matches!(entry.status, PaneStatus::Exited { .. }))
            .map(|(pane, _)| *pane)
            .collect();
        self.resume.memory.observe(
            &self.control_plane.mthop_peers,
            &self.control_plane.mthop_places,
            &live,
            Instant::now(),
        )
    }
}

#[cfg(test)]
mod tests {
    use termoth_ui::layout::LayoutError;

    use super::*;
    use crate::app_model::Windows;
    use crate::state_persist::{StatePersistError, load_ui_state, save_ui_state};

    fn tab(panes: &[u64]) -> PersistedTab {
        PersistedTab {
            pane_ids: panes.to_vec(),
            ..PersistedTab::default()
        }
    }

    #[test]
    fn only_a_terminal_never_shown_here_may_be_replaced() {
        let mut state = ResumeState::default();
        state.pane_shown(PaneId(11));
        // The connection drops, and comes back to the same daemon.
        state.connection_lost();
        assert!(!state.may_replace(PaneId(11)));
        assert!(state.may_replace(PaneId(12)));
    }

    /// One shell of a split keeps ending while the other lives.
    #[test]
    fn a_split_given_up_lets_its_live_terminals_have_their_own_tabs() {
        let mut state = ResumeState::default();
        let mut split = tab(&[1, 2]);
        split.opened = BTreeMap::from([(1, 11), (2, 12)]);
        state.queue(ProjectId(1), vec![split]);
        let only_first = |pane| pane == PaneId(11);
        let kept = state.settle(only_first);
        assert_eq!(kept, BTreeSet::from([PaneId(11)]));
        assert!(state.has_recall(ProjectId(1)));

        for own in &mut state.pending {
            own.tab.opened.insert(2, 13);
        }
        assert!(state.settle(only_first).is_empty());
        assert!(!state.has_recall(ProjectId(1)));
        // The tab itself still waits, whole.
        assert_eq!(state.recall_of(ProjectId(1)), [tab(&[1, 2])]);
    }

    /// What closing one window of two ends: its terminals and those opened for its waiting
    /// tabs, and none of the other window's.
    #[test]
    fn closing_one_window_of_two_ends_only_its_terminals() -> Result<(), LayoutError> {
        let mut windows = Windows::default();
        let (kept, closed) = (windows.open(()), windows.open(()));
        windows.edit_tree(kept, |tree| {
            tree.add_project(ProjectId(1), "api", "/api", TabId(1), "sh", PaneId(1))
        })?;
        windows.edit_tree(closed, |tree| {
            tree.add_project(ProjectId(2), "web", "/web", TabId(2), "sh", PaneId(2))?;
            tree.add_tab(ProjectId(2), TabId(3), "sh", PaneId(3))?;
            tree.add_project(ProjectId(3), "db", "/db", TabId(4), "sh", PaneId(4))
        })?;
        let mut resume = ResumeState::default();
        for (project, old, opened) in [(1, 90, 10), (3, 91, 30), (3, 92, 31)] {
            let mut waiting = tab(&[old, old + 10]);
            waiting.opened = BTreeMap::from([(old, opened)]);
            resume.queue(ProjectId(project), vec![waiting]);
            let shell = HiddenShell {
                size: TerminalSize {
                    cols: 80,
                    rows: 24,
                    pixel_width: 0,
                    pixel_height: 0,
                },
                cwd: None,
                // Something already ran in the last one.
                ours: opened != 31,
            };
            resume.shells.insert(PaneId(opened), shell);
        }

        // Released without being closed: only what nobody has seen or used ends.
        assert_eq!(
            resume.release_shells(&[ProjectId(2), ProjectId(3)]),
            [PaneId(30)]
        );

        let mut ended = Vec::new();
        for project in [ProjectId(2), ProjectId(3)] {
            let panes =
                windows.edit_tree(closed, |tree| take_workspace(tree, &mut resume, project));
            ended.extend(panes.into_iter().flatten());
        }
        assert_eq!(ended, [PaneId(2), PaneId(3), PaneId(4), PaneId(31)]);
        assert!(windows.tree(kept).contains_pane(PaneId(1)));
        assert_eq!(resume.shells_of(ProjectId(1)), [(PaneId(10), true)]);
        Ok(())
    }

    #[test]
    fn a_tab_closed_here_does_not_come_back_from_another_windows_file() {
        let mut state = ResumeState::default();
        state.pane_closed(PaneId(11));
        let mut waiting = tab(&[1]);
        waiting.opened = BTreeMap::from([(1, 11)]);
        let file = PersistedWorkspace {
            tabs: vec![tab(&[11]), tab(&[12])],
            recall: vec![waiting],
            ..PersistedWorkspace::default()
        };
        let tabs = state.tabs_from(file, |_| true, |_| false);
        let left: Vec<_> = tabs.iter().map(|tab| tab.pane_ids.as_slice()).collect();
        assert_eq!(left, [[12].as_slice()]);
    }

    /// The app was killed after a tab's shells were asked for and before the file could say so.
    #[test]
    fn a_tab_placed_here_does_not_come_back_from_the_file() {
        let mut state = ResumeState::default();
        let mut saved = tab(&[1]);
        saved.asked = BTreeMap::from([(1, 71)]);
        state.placed.extend(saved.asked.values());
        let file = PersistedWorkspace {
            recall: vec![saved],
            ..PersistedWorkspace::default()
        };
        assert!(state.tabs_from(file, |_| true, |_| false).is_empty());
    }

    /// Two windows start after a restart: the one that may not open the tabs still saves the file.
    #[test]
    fn a_window_refused_the_claim_keeps_the_saved_tabs_in_the_file() -> Result<(), StatePersistError>
    {
        let dir = std::env::temp_dir().join(format!("termoth-ui-refused-{}", std::process::id()));
        let path = dir.join("workspace-ui.json");
        let tab = |pane: u64| PersistedTab {
            pane_ids: vec![pane],
            custom_title: Some(format!("tab {pane}")),
            ..PersistedTab::default()
        };
        let mut layout = PersistedUiState {
            workspaces: vec![PersistedWorkspace {
                recall: vec![tab(1), tab(2)],
                ..PersistedWorkspace::default()
            }],
            ..PersistedUiState::default()
        };
        save_ui_state(&path, &layout)?;
        let before = load_ui_state(&path)?;
        let open = || {
            UiStateSaver::spawn(path.clone()).map_err(|source| StatePersistError::Io {
                path: path.clone(),
                source,
            })
        };
        let (first, second) = (open()?, open()?);
        let claim = first.claim_recall();
        assert!(claim.is_some());

        let mut refused = ResumeState::default();
        refused.queue(ProjectId(1), vec![tab(1), tab(2)]);
        assert!(!refused.take_claim(Some(&second)));
        layout.workspaces[0].recall = refused.recall_of(ProjectId(1));
        save_ui_state(&path, &layout)?;
        assert_eq!(load_ui_state(&path)?, before);

        drop(claim);
        assert!(refused.take_claim(Some(&second)));
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }
}
