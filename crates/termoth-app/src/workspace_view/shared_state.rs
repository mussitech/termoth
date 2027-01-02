//! What the whole process shares: the daemon connection and its event pump, the control plane, the
//! pane runtimes, what hangs on a pane id and kept answers.
//!
//! It is one entity, which a window reads with `read(cx)` and changes with `update(cx, ..)`.
//! Inside an update nothing reads or updates the same entity, a view or the model again, as GPUI
//! panics on it: what a window must do is returned as a
//! [`WindowEffect`](super::window_effects::WindowEffect). Nobody notifies the entity, as every
//! window that read it in a frame would be drawn again.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::Task;
use termoth_protocol::{PaneId, PanePidInfo, TerminalSize};
use termoth_redact::Redactor;

use super::agent_bar::AgentBar;
use super::dismiss::DismissRequests;
use super::notifications::Notifications;
use super::resume::ResumeState;
use super::{PaneEntry, PendingResume, QuestionText, quota};
use crate::app_model::WindowKey;
use crate::chrome::footer::DaemonConnectionState;
use crate::chrome::peer_actions::ForgetPlan;
use crate::control_plane_state::ControlPlaneState;
use crate::git_bridge::GitBridge;
use crate::monitor_bridge::MonitorBridge;
use crate::mthop_notice::QuestionNotices;
use crate::runtime::{DaemonBridge, DaemonBuild, DaemonStamp};
use crate::state_persist::PersistedUiState;

/// One per process once there are several windows; the view holds it until then.
pub(super) struct SharedState {
    /// Handles to what `AppModel` holds, for what runs with no window.
    pub(super) redactor: Option<Rc<Redactor>>,
    pub(super) git: Option<Rc<GitBridge>>,
    pub(super) monitor: Option<Rc<MonitorBridge>>,
    pub(super) panes: HashMap<PaneId, PaneEntry>,
    pub(super) daemon: DaemonBridge,
    pub(super) daemon_state: DaemonConnectionState,
    pub(super) daemon_embedded: bool,
    pub(super) daemon_error: Option<String>,
    pub(super) daemon_build: DaemonBuild,
    /// Daemon the pane ids in `workspace` and `persisted_ui` belong to.
    pub(super) layout_daemon: DaemonStamp,
    /// A connection must not write the layout, so its automatic first terminal is not saved.
    pub(super) hold_spawn_save: bool,
    /// The file may hold a newer layout than this window: only a change the person makes is
    /// worth writing over it.
    pub(super) hold_autosave: Cell<bool>,
    pub(super) control_plane: ControlPlaneState,
    pub(super) truncated_ask_ids: HashSet<String>,
    /// By ask id, made once per refresh: redacting on every draw is too slow.
    pub(super) question_texts: HashMap<String, QuestionText>,
    pub(super) mthop_questions: QuestionNotices,
    /// The daemon's process id and each terminal's shell, as last listed.
    pub(super) pane_pids: (Option<u32>, Vec<PanePidInfo>),
    /// No other resume is asked for while one is pending.
    pub(super) peer_resume: Option<PendingResume>,
    pub(super) quota: quota::QuotaState,
    /// A resume lost its connection: the next one looks for its pane.
    pub(super) resume_unheard: bool,
    pub(super) dismiss: DismissRequests,
    /// What the running request to forget sessions sent.
    pub(super) forgetting: Option<(WindowKey, ForgetPlan)>,
    /// When each waiting pane was seen to start waiting.
    pub(super) waiting_seen_ms: HashMap<PaneId, u64>,
    pub(super) agent_bar: AgentBar,
    pub(super) persisted_ui: PersistedUiState,
    pub(super) persisted_hydrated: bool,
    /// A quit was confirmed and is under way.
    pub(super) leaving: bool,
    pub(super) notifications: Notifications,
    pub(super) default_cwd: PathBuf,
    pub(super) home_dir: Option<String>,
    pub(super) last_reported_sizes: HashMap<PaneId, TerminalSize>,
    pub(super) _daemon_pump: Task<()>,
    pub(super) resume: ResumeState,
}

impl SharedState {
    /// Gives a terminal not yet told where it is the folder it was asked to open in.
    pub(super) fn fill_cwd(&mut self, pane_id: PaneId, cwd: Option<&Path>) {
        if let Some(entry) = self.panes.get_mut(&pane_id)
            && entry.cwd.is_none()
        {
            entry.cwd = cwd.map(|cwd| cwd.to_string_lossy().into_owned());
        }
    }
}

impl fmt::Debug for SharedState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedState")
            .field("daemon_state", &self.daemon_state)
            .field("daemon_embedded", &self.daemon_embedded)
            .field("control_plane", &self.control_plane)
            .field("pane_count", &self.panes.len())
            .finish_non_exhaustive()
    }
}
