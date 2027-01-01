//! Brings back the agent sessions terminals were running before their daemon went away.

use std::collections::{HashSet, VecDeque};
use std::time::Instant;

use gpui::{Context, Window};
use termoth_protocol::{
    MthopResumeOutcome, MthopResumeRefusal, MthopResumeRequest, PaneId, PaneStatus, PaneSummary,
    is_shell_or_wrapper,
};
use termoth_ui::SessionBadgeKind;
use termoth_ui::layout::{ProjectId, SplitAxis, TabId};

use super::{PendingResume, Selection, WorkspaceView, add_tab_behind};
use crate::chrome::agent_view::resume_refusal_text;
use crate::chrome::resume_header::{ResumeButton, ResumeHeader};
use crate::runtime::{ResumedPane, SpawnPurpose};
use crate::session_memory::{Offer, RememberedSession, SessionMemory, offer};
use crate::state_persist::{PersistedTab, PersistedUiState};

/// How many pane id polls pass between two peer lists asked only to remember sessions.
const PEER_POLL_EVERY: u32 = 5;

/// A saved tab whose terminals are still to be opened.
struct PendingTab {
    project: ProjectId,
    /// Holds only the terminals not opened yet.
    tab: PersistedTab,
    /// The tab made for it and its last terminal.
    built: Option<(TabId, PaneId)>,
}

#[derive(Default)]
pub(super) struct ResumeState {
    pub(super) memory: SessionMemory,
    pending: VecDeque<PendingTab>,
    /// A shell of `pending` was asked for and has not arrived.
    spawning: bool,
    /// Empty shells opened here for a remembered session, which resuming may replace.
    fresh: HashSet<PaneId>,
    /// Terminals "Resume all" has still to go through.
    queue: VecDeque<PaneId>,
    polls: u32,
}

impl ResumeState {
    /// `true` every few polls, when the sessions should be looked at again.
    pub(super) fn poll_is_due(&mut self) -> bool {
        self.polls = self.polls.wrapping_add(1);
        self.polls.is_multiple_of(PEER_POLL_EVERY)
    }

    pub(super) fn connection_lost(&mut self) {
        self.memory.connection_lost();
        self.queue.clear();
    }

    /// Everything here is tied to one daemon's terminal ids.
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Takes the records of the live terminals of a restored tab.
    pub(super) fn adopt_tab(&mut self, tab: &PersistedTab, live: &[PaneId]) {
        for (&pane, session) in &tab.sessions {
            if live.contains(&PaneId(pane)) {
                self.memory.adopt(PaneId(pane), session.clone());
            }
        }
    }

    pub(super) fn queue_recall(&mut self, project: ProjectId, tabs: Vec<PersistedTab>) {
        self.pending.extend(
            tabs.into_iter()
                .filter(|tab| !tab.pane_ids.is_empty())
                .map(|tab| PendingTab {
                    project,
                    tab,
                    built: None,
                }),
        );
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
    /// Adds the records, and the tabs still to be opened, to a snapshot of the tree.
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
                }
            }
            saved.recall = self
                .resume
                .pending
                .iter()
                .filter(|pending| pending.project == project.id)
                .map(|pending| pending.tab.clone())
                .collect();
        }
    }

    /// Asks for the next empty shell of the tabs being reopened, one at a time.
    pub(super) fn spawn_next_recall(&mut self, cx: &mut Context<Self>) {
        if self.resume.spawning {
            return;
        }
        while let Some(pending) = self.resume.pending.front() {
            let root = self
                .workspace
                .projects()
                .iter()
                .find(|project| project.id == pending.project)
                .map(|project| project.root_path.clone());
            let Some(root) = root else {
                // Its workspace was closed.
                self.resume.pending.pop_front();
                continue;
            };
            self.resume.spawning = true;
            self.spawn_pane_request(root, None, SpawnPurpose::Recall, cx);
            return;
        }
    }

    /// Puts a reopened shell in its saved place without moving the person's selection.
    pub(super) fn place_recalled(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        self.resume.spawning = false;
        let Some(mut pending) = self.resume.pending.pop_front() else {
            return;
        };
        match pending.built {
            None => {
                let tab_id = self.alloc_tab_id();
                let root = self
                    .workspace
                    .projects()
                    .iter()
                    .find(|project| project.id == pending.project)
                    .map_or_else(|| self.default_cwd.clone(), |p| p.root_path.clone());
                let title = self.sanitized_tab_fallback_title(&root);
                add_tab_behind(&mut self.workspace, pending.project, tab_id, title, pane_id);
                if let Some(custom) = pending.tab.custom_title.clone() {
                    let _ = self.workspace.rename_tab(tab_id, Some(custom));
                }
                if pending.tab.pinned {
                    let _ = self.workspace.toggle_pin_tab(tab_id);
                }
                pending.built = Some((tab_id, pane_id));
            }
            Some((tab_id, previous)) => {
                let held = Selection::held(&self.workspace);
                let _ = self
                    .workspace
                    .split_pane(previous, SplitAxis::Horizontal, pane_id);
                if let Some(held) = held {
                    held.restore(&mut self.workspace);
                }
                pending.built = Some((tab_id, pane_id));
            }
        }
        if !pending.tab.pane_ids.is_empty() {
            let old = pending.tab.pane_ids.remove(0);
            if let Some(title) = pending.tab.pane_titles.remove(&old) {
                let _ = self.workspace.rename_pane(pane_id, Some(title));
            }
            if let Some(session) = pending.tab.sessions.remove(&old) {
                self.resume.memory.adopt(pane_id, session);
            }
        }
        self.resume.fresh.insert(pane_id);
        if !pending.tab.pane_ids.is_empty() {
            self.resume.pending.push_front(pending);
        }
        self.spawn_next_recall(cx);
        if !self.resume.spawning {
            self.daemon.list_mthop_peers();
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
            Offer::Blocked(_) | Offer::Forgotten => None,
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
