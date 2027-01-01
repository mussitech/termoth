//! Brings back the agent sessions terminals were running before their daemon went away.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::Instant;

use gpui::{Context, Subscription, Window};
use termoth_protocol::{
    MthopResumeOutcome, MthopResumeRefusal, MthopResumeRequest, PaneId, PaneStatus, PaneSummary,
    SpawnPaneRequest, TerminalSize, is_shell_or_wrapper,
};
use termoth_ui::SessionBadgeKind;
use termoth_ui::layout::{ProjectId, TabId};

use super::{
    ATTACH_WITHOUT_RESIZE, JumpTrigger, PendingResume, Selection, WorkspaceView, sanitize_local_cwd,
};
use crate::chrome::agent_view::resume_refusal_text;
use crate::chrome::resume_header::{ResumeButton, ResumeHeader};
use crate::runtime::{ResumedPane, SpawnPurpose};
use crate::session_memory::{Offer, RememberedSession, SessionMemory, offer};
use crate::state_persist::{PersistedTab, PersistedUiState, RecallClaim};
use crate::tab_recall::{add_split_tab, split_of};

/// Pane id polls between two peer lists asked only to remember sessions: `10s`.
const PEER_POLL_EVERY: u32 = 5;
/// The same while the window is not on screen: `60s`. Not never, because the restart the record
/// is for often happens while nobody looks.
const HIDDEN_PEER_POLL_EVERY: u32 = 30;

/// A saved tab whose terminals are still to be opened.
struct PendingTab {
    project: ProjectId,
    tab: PersistedTab,
    /// Shells opened so far, one per saved terminal in order. The tab appears with the last.
    started: Vec<(PaneId, TerminalSize, Option<PathBuf>)>,
}

#[derive(Default)]
pub(super) struct ResumeState {
    pub(super) memory: SessionMemory,
    pending: VecDeque<PendingTab>,
    /// Tabs whose shell did not start, kept in the file for the next connection.
    failed: Vec<PendingTab>,
    /// A shell of the first of `pending` was asked for and has not arrived.
    spawning: bool,
    /// Held while this window has tabs to open.
    claim: Option<RecallClaim>,
    /// Empty shells opened here for a saved terminal, which resuming may replace.
    fresh: HashSet<PaneId>,
    /// Terminals "Resume all" has still to go through.
    queue: VecDeque<PaneId>,
    polls: u32,
    hidden: bool,
    /// Selection and folders as last seen, to save when they change.
    seen: Option<u64>,
    _visibility: Option<Subscription>,
}

impl ResumeState {
    pub(super) fn watch(window: &mut Window, cx: &mut Context<WorkspaceView>) -> Self {
        let view = cx.weak_entity();
        let visibility = window.observe_window_visibility(move |visibility, _, cx| {
            let _ = view.update(cx, |this, _| {
                this.resume.hidden = !visibility.is_visible();
                if !this.resume.hidden {
                    this.daemon.list_mthop_peers();
                }
            });
        });
        Self {
            hidden: !window.is_visible(),
            _visibility: Some(visibility),
            ..Self::default()
        }
    }

    /// `true` every few polls, when the sessions should be looked at again. `unsaved` keeps the
    /// claim until what this window opened is in the file.
    pub(super) fn poll_is_due(&mut self, unsaved: bool) -> bool {
        if self.pending.is_empty() && !unsaved {
            self.claim = None;
        }
        self.polls = self.polls.wrapping_add(1);
        self.polls.is_multiple_of(if self.hidden {
            HIDDEN_PEER_POLL_EVERY
        } else {
            PEER_POLL_EVERY
        })
    }

    pub(super) fn connection_lost(&mut self) {
        self.memory.connection_lost();
        self.queue.clear();
    }

    /// Everything here is tied to one daemon's terminal ids.
    pub(super) fn reset(&mut self) {
        self.memory.clear();
        self.pending.clear();
        self.failed.clear();
        self.spawning = false;
        self.fresh.clear();
        self.queue.clear();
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

    pub(super) fn is_spawning(&self) -> bool {
        self.spawning
    }

    pub(super) fn has_recall(&self, project: ProjectId) -> bool {
        self.pending
            .iter()
            .any(|pending| pending.project == project)
    }
}

impl WorkspaceView {
    /// Adds the records, folders and the tabs still to be opened to a snapshot of the tree.
    pub(super) fn write_sessions(&self, snapshot: &mut PersistedUiState) {
        // The snapshot lists workspaces and tabs in the tree's order.
        for (saved, project) in snapshot
            .workspaces
            .iter_mut()
            .zip(self.workspace.projects())
        {
            for tab in &mut saved.tabs {
                for &pane in &tab.pane_ids {
                    if let Some(session) = self.resume.memory.record(PaneId(pane)) {
                        tab.sessions.insert(pane, session.clone());
                    }
                    if let Some(dir) = self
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
            saved.recall = self
                .resume
                .pending
                .iter()
                .chain(&self.resume.failed)
                .filter(|pending| pending.project == project.id)
                .map(|pending| pending.tab.clone())
                .collect();
        }
    }

    /// Saves the layout when the shown tab or a folder changed: neither has an event of its own.
    fn save_moved_layout(&mut self) {
        let mut hasher = DefaultHasher::new();
        self.workspace.active_project_id().hash(&mut hasher);
        for project in self.workspace.projects() {
            project.active_tab.hash(&mut hasher);
            for pane in project.tabs.iter().flat_map(|tab| tab.root.pane_ids()) {
                let cwd = self.panes.get(&pane).and_then(|entry| entry.cwd.as_deref());
                cwd.hash(&mut hasher);
            }
        }
        let now = hasher.finish();
        if self.resume.seen.replace(now).is_some_and(|was| was != now) {
            self.schedule_ui_state_save();
        }
    }

    /// Takes the saved tabs of a workspace to open, unless another window is doing it.
    pub(super) fn queue_recall(&mut self, project: ProjectId, tabs: Vec<PersistedTab>) {
        if tabs.is_empty() {
            return;
        }
        if self.resume.claim.is_none() {
            self.resume.claim = match self.ui_state_saver.as_ref() {
                Some(saver) => saver.claim_recall(),
                None => return,
            };
        }
        if self.resume.claim.is_none() {
            return;
        }
        for mut tab in tabs {
            let mut once = BTreeSet::new();
            tab.pane_ids.retain(|&pane| once.insert(pane));
            if !tab.pane_ids.is_empty() {
                self.resume.pending.push_back(PendingTab {
                    project,
                    tab,
                    started: Vec::new(),
                });
            }
        }
    }

    /// Goes on opening the saved tabs on a new connection, failed ones included.
    pub(super) fn resume_recall(&mut self, cx: &mut Context<Self>) {
        self.resume.spawning = false;
        self.resume.pending.extend(self.resume.failed.drain(..));
        self.spawn_next_recall(cx);
    }

    /// Puts the tab to open next first: what the person is looking at before the rest.
    fn pick_next_recall(&mut self) {
        // A tab half open is finished first.
        if self
            .resume
            .pending
            .front()
            .is_some_and(|pending| !pending.started.is_empty())
        {
            return;
        }
        let active = self.workspace.active_project_id();
        let next = self
            .resume
            .pending
            .iter()
            .enumerate()
            .min_by_key(|(_, pending)| (!pending.tab.selected, Some(pending.project) != active))
            .map(|(index, _)| index);
        if let Some(tab) = next.and_then(|index| self.resume.pending.remove(index)) {
            self.resume.pending.push_front(tab);
        }
    }

    /// Asks for the next empty shell of the tabs being reopened. One at a time, so that many
    /// tabs neither start at once nor hold the first back.
    pub(super) fn spawn_next_recall(&mut self, cx: &mut Context<Self>) {
        if self.resume.spawning {
            return;
        }
        loop {
            self.pick_next_recall();
            let Some(pending) = self.resume.pending.front() else {
                return;
            };
            let root = self
                .workspace
                .projects()
                .iter()
                .find(|project| project.id == pending.project)
                .map(|project| project.root_path.clone());
            let Some(root) = root else {
                // Its workspace was closed.
                self.drop_first_recall();
                continue;
            };
            let dir = pending
                .tab
                .pane_ids
                .get(pending.started.len())
                .and_then(|pane| pending.tab.pane_dirs.get(pane))
                .and_then(|dir| sanitize_local_cwd(dir))
                .unwrap_or_else(|| root.clone());
            let request = SpawnPaneRequest {
                cwd: Some(dir.to_string_lossy().into_owned()),
                shell: None,
                args: Vec::new(),
                env: Vec::new(),
                size: self.default_terminal_size(cx),
            };
            self.resume.spawning = true;
            self.daemon
                .spawn_pane(request, None, SpawnPurpose::Recall { fallback: root });
            return;
        }
    }

    /// Takes the first pending tab out, closing the shells opened for it.
    fn drop_first_recall(&mut self) -> Option<PendingTab> {
        let mut pending = self.resume.pending.pop_front()?;
        for (pane, ..) in pending.started.drain(..) {
            self.daemon.close_pane(pane, false);
        }
        Some(pending)
    }

    /// A shell did not start: its tab waits for the next connection and the others go on.
    pub(super) fn recall_failed(&mut self, cx: &mut Context<Self>) {
        self.resume.spawning = false;
        if let Some(pending) = self.drop_first_recall() {
            self.resume.failed.push(pending);
        }
        self.spawn_next_recall(cx);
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
        self.resume.spawning = false;
        let Some(pending) = self.resume.pending.front_mut() else {
            self.daemon.close_pane(pane_id, false);
            return;
        };
        pending.started.push((pane_id, size, cwd));
        if pending.started.len() >= pending.tab.pane_ids.len()
            && let Some(pending) = self.resume.pending.pop_front()
        {
            self.show_recalled(pending, window, cx);
        }
        self.spawn_next_recall(cx);
        if self.resume.pending.is_empty() {
            self.daemon.list_mthop_peers();
        }
    }

    /// Adds a reopened tab in its saved place without moving the person's selection.
    fn show_recalled(&mut self, pending: PendingTab, window: &mut Window, cx: &mut Context<Self>) {
        let PendingTab {
            project,
            tab,
            started,
        } = pending;
        let mut ids = BTreeMap::new();
        for (&old, (pane, size, cwd)) in tab.pane_ids.iter().zip(&started) {
            ids.insert(old, *pane);
            if let Some(entry) =
                self.ensure_pane_entry(*pane, size.cols.max(1), size.rows.max(1), window, cx)
            {
                entry.cwd = cwd.as_ref().map(|cwd| cwd.to_string_lossy().into_owned());
            }
            if let Some(cwd) = cwd {
                self.watch_path(cwd);
            }
        }
        let Some(root) = split_of(&tab, &ids) else {
            return;
        };
        let folder = started
            .first()
            .and_then(|(_, _, cwd)| cwd.clone())
            .unwrap_or_else(|| self.default_cwd.clone());
        let tab_id: TabId = self.alloc_tab_id();
        let title = self.sanitized_tab_fallback_title(&folder);
        let held = Selection::held(&self.workspace);
        if add_split_tab(&mut self.workspace, project, tab_id, title, &root).is_err() {
            for &pane in ids.values() {
                if !self.workspace.contains_pane(pane) {
                    self.panes.remove(&pane);
                    self.daemon.close_pane(pane, false);
                }
            }
            self.resume.failed.push(PendingTab {
                project,
                tab,
                started: Vec::new(),
            });
            return;
        }
        if let Some(custom) = tab.custom_title.clone() {
            let _ = self.workspace.rename_tab(tab_id, Some(custom));
        }
        if tab.pinned {
            let _ = self.workspace.toggle_pin_tab(tab_id);
        }
        if let Some(position) = tab.position {
            // Saved places count the tabs still to be opened, which are not there yet.
            let missing = self
                .resume
                .pending
                .iter()
                .chain(&self.resume.failed)
                .filter(|other| other.project == project)
                .filter(|other| other.tab.position.is_some_and(|other| other < position))
                .count();
            let _ = self
                .workspace
                .reorder_tab(tab_id, project, position - missing.min(position));
        }
        if let Some(held) = held {
            held.restore(&mut self.workspace);
        }
        for (old, &pane) in &ids {
            if let Some(title) = tab.pane_titles.get(old) {
                let _ = self.workspace.rename_pane(pane, Some(title.clone()));
            }
            if let Some(session) = tab.sessions.get(old) {
                self.resume.memory.adopt(pane, session.clone());
            }
            self.resume.fresh.insert(pane);
            self.refresh_tab_metadata_for_pane(pane);
            self.daemon.attach_pane(pane, ATTACH_WITHOUT_RESIZE);
        }
        if self
            .workspace
            .active_tab()
            .is_some_and(|tab| tab.id == tab_id)
        {
            self.sync_focus(window, cx);
        }
        self.daemon.list_pane_pids();
        if !std::mem::take(&mut self.hold_spawn_save) {
            self.schedule_ui_state_save();
        }
    }

    /// Learns from the latest peer list which terminal runs which session.
    pub(super) fn observe_sessions(&mut self) {
        let live: HashSet<PaneId> = self
            .panes
            .iter()
            .filter(|(_, entry)| !matches!(entry.status, PaneStatus::Exited { .. }))
            .map(|(pane, _)| *pane)
            .collect();
        let changed = self.resume.memory.observe(
            &self.control_plane.mthop_peers,
            &self.control_plane.mthop_places,
            &live,
            Instant::now(),
        );
        if changed {
            self.schedule_ui_state_save();
        }
    }

    fn offer_for(&self, pane_id: PaneId) -> Option<(&RememberedSession, Option<Offer>)> {
        let session = self.resume.memory.strip(pane_id)?;
        let offer = offer(
            &session.name,
            &self.control_plane.mthop_peers,
            &self.control_plane.mthop_places,
        );
        Some((session, offer))
    }

    fn request_for(&self, pane_id: PaneId) -> Option<MthopResumeRequest> {
        match self.offer_for(pane_id)?.1? {
            Offer::Resume(request) => Some(request),
            Offer::Blocked(_) | Offer::Forgotten | Offer::Elsewhere(_) => None,
        }
    }

    /// Terminals whose session can be resumed, in the order the sidebar shows them.
    pub(super) fn resumable_panes(&self) -> Vec<PaneId> {
        self.workspace
            .projects()
            .iter()
            .flat_map(|project| &project.tabs)
            .flat_map(|tab| tab.root.pane_ids())
            .filter(|&pane| self.request_for(pane).is_some())
            .collect()
    }

    /// The header state of a terminal, if it has something to say.
    pub(super) fn resume_header(
        &self,
        pane_id: PaneId,
        resumable: &[PaneId],
    ) -> Option<ResumeHeader> {
        let (session, offer) = self.offer_for(pane_id)?;
        let name = &session.name;
        let was_running = || format!("{name} was running here");
        let (text, button) = match offer {
            Some(Offer::Resume(_)) => {
                let text = match self.resume.memory.error(pane_id) {
                    Some(error) => format!("{name}: {error}"),
                    None => was_running(),
                };
                let resuming = self
                    .peer_resume
                    .is_some_and(|pending| pending.slot == Some(pane_id));
                let button = if resuming {
                    ResumeButton::Resuming
                } else {
                    ResumeButton::Resume
                };
                (text, button)
            }
            Some(Offer::Blocked(why)) => (
                format!("{name}: {}", resume_refusal_text(why)),
                ResumeButton::None,
            ),
            Some(Offer::Forgotten) => (format!("mthop no longer knows {name}"), ResumeButton::None),
            Some(Offer::Elsewhere(there))
                if there != pane_id && self.workspace.contains_pane(there) =>
            {
                (
                    format!("{name} is open in another terminal"),
                    ResumeButton::GoThere,
                )
            }
            Some(Offer::Elsewhere(_)) => return None,
            None if !self.daemon.accepts_pane_ops() => (was_running(), ResumeButton::Offline),
            None => return None,
        };
        Some(ResumeHeader {
            text: text.into(),
            badge: match session.tool.as_deref() {
                Some("claude") => SessionBadgeKind::Claude,
                Some("agy") => SessionBadgeKind::Antigravity,
                Some("codex") => SessionBadgeKind::Codex,
                _ => SessionBadgeKind::Mthop,
            },
            button,
            resume_all: resumable.len() >= 2
                && resumable.first() == Some(&pane_id)
                && self.resume.queue.is_empty(),
        })
    }

    /// The header's button: to where the session is open, or else resume it here.
    pub(super) fn resume_or_go(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.offer_for(pane_id).and_then(|(_, offer)| offer) {
            Some(Offer::Elsewhere(there)) => {
                self.open_peer_pane(there, JumpTrigger::Pointer, window, cx);
            }
            _ => self.resume_here(pane_id, cx),
        }
    }

    /// Resumes the session a terminal was running, into that terminal's place.
    pub(super) fn resume_here(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        let Some(request) = self.request_for(pane_id) else {
            return;
        };
        if self.peer_resume.is_some() || self.refuse_while_disconnected(cx) {
            return;
        }
        self.resume.memory.clear_error(pane_id);
        let size = self.default_terminal_size(cx);
        if self.daemon.resume_mthop_session(request, size) {
            self.peer_resume = Some(PendingResume {
                key: request.key,
                asked: self.person_at(),
                slot: Some(pane_id),
            });
        }
        cx.notify();
    }

    pub(super) fn resume_all(&mut self, cx: &mut Context<Self>) {
        self.resume.queue = self.resumable_panes().into();
        self.resume_next(cx);
    }

    /// Starts the next session of "Resume all" once no resume is pending.
    pub(super) fn resume_next(&mut self, cx: &mut Context<Self>) {
        while self.peer_resume.is_none() {
            let Some(pane) = self.resume.queue.pop_front() else {
                return;
            };
            self.resume_here(pane, cx);
        }
    }

    /// Lists the palette commands that apply right now.
    pub(super) fn sync_resume_commands(&mut self) {
        self.save_moved_layout();
        let resumable = self.resumable_panes();
        let active = self.workspace.active_pane();
        self.palette.offer_resume_here = active.is_some_and(|pane| resumable.contains(&pane));
        self.palette.offer_resume_all = resumable.len() >= 2;
        self.palette.offer_dismiss_resume =
            active.is_some_and(|pane| self.offer_for(pane).is_some());
    }

    pub(super) fn dismiss_resume(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        self.resume.memory.forget(pane_id);
        self.resume.queue.retain(|&pane| pane != pane_id);
        self.schedule_ui_state_save();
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
                self.resume.memory.set_error(slot, text);
                self.daemon.list_mthop_peers();
            }
            Ok(MthopResumeOutcome::Failed(reason)) | Err(reason) => {
                // The request may have gone through all the same.
                self.daemon.list_panes();
                self.resume_unheard |= matches!(pane, ResumedPane::Lost);
                let reason = self.sanitize(&reason);
                self.resume.memory.set_error(slot, reason);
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
            .resume
            .memory
            .record(slot)
            .cloned()
            .map(|session| RememberedSession {
                offered: false,
                ..session
            });
        let untouched = self.resume.fresh.contains(&slot)
            && !self.resume.memory.was_typed_in(slot)
            && self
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
        let replaced = match summary {
            Some(summary) if untouched && self.workspace.replace_pane(slot, new_pane).is_ok() => {
                self.cleanup_closed_pane_control_plane(slot);
                if let Some(removed) = self.panes.remove(&slot) {
                    removed
                        .canvas
                        .update(cx, |canvas, cx| canvas.evict_images_with_window(window, cx));
                }
                self.last_reported_sizes.remove(&slot);
                self.daemon.close_pane(slot, false);
                let keep = Selection::held(&self.workspace);
                self.sync_panes(vec![summary], keep, window, cx);
                self.daemon.list_pane_pids();
                true
            }
            _ => false,
        };
        if !replaced {
            self.show_resumed(pending.asked, new_pane, pane, window, cx);
        }
        if self.workspace.contains_pane(new_pane) {
            self.resume.memory.forget(slot);
            if let Some(session) = session {
                self.resume.memory.adopt(new_pane, session);
            }
            self.schedule_ui_state_save();
        }
    }
}
