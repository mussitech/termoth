//! Git information and the resource monitor: one watcher and one sampler for the process. A
//! window holds handles to them and shows what belongs to its own panes.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{Context, Task, WeakEntity};

use super::{AppModel, ModelEvent};
use crate::chrome::{
    DEFAULT_MAX_DISPLAY_CHARS, current_home_dir, format_display_path, sanitize_display_text_opt,
};
use crate::git_bridge::{GitBridge, GitSnapshotCache, GitUiEvent};
use crate::monitor_bridge::{MonitorBridge, MonitorState};

const MAX_GIT_EVENT_BATCH: usize = 16;

#[derive(Default)]
pub(super) struct Live {
    git: Option<Rc<GitBridge>>,
    git_snapshots: Rc<RefCell<GitSnapshotCache>>,
    monitor: Option<Rc<MonitorBridge>>,
    /// Replaced whole by each sample.
    monitor_state: Rc<MonitorState>,
    _git_pump: Option<Task<()>>,
    _monitor_pump: Option<Task<()>>,
}

impl AppModel {
    /// Starts the watcher and the sampler. Called once, for the process's model.
    pub(super) fn start_live(&mut self, cx: &mut Context<Self>) {
        match GitBridge::start() {
            Ok((git, git_rx)) => {
                self.live.git = Some(Rc::new(git));
                self.live._git_pump = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
                    while let Ok(first) = git_rx.recv().await {
                        let mut batch = Vec::with_capacity(MAX_GIT_EVENT_BATCH);
                        batch.push(first);
                        while batch.len() < MAX_GIT_EVENT_BATCH {
                            match git_rx.try_recv() {
                                Ok(ev) => batch.push(ev),
                                Err(_) => break,
                            }
                        }
                        let updated = this.update(cx, |model, cx| {
                            for ev in batch {
                                model.handle_git_event(ev);
                            }
                            cx.emit(ModelEvent::Git);
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                }));
            }
            Err(err) => tracing::warn!(error = %err, "failed to start git watcher bridge"),
        }
        match MonitorBridge::start() {
            Ok((monitor, monitor_rx)) => {
                self.live.monitor = Some(Rc::new(monitor));
                self.live._monitor_pump =
                    Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
                        while let Ok(mut latest) = monitor_rx.recv().await {
                            while let Ok(newer) = monitor_rx.try_recv() {
                                latest = newer;
                            }
                            let updated = this.update(cx, |model, cx| {
                                let mut state = MonitorState::default();
                                state.apply_snapshot(latest);
                                model.live.monitor_state = Rc::new(state);
                                cx.emit(ModelEvent::Monitor);
                            });
                            if updated.is_err() {
                                break;
                            }
                        }
                    }));
            }
            Err(err) => tracing::warn!(error = %err, "failed to start system monitor bridge"),
        }
    }

    fn handle_git_event(&mut self, event: GitUiEvent) {
        match event {
            GitUiEvent::Snapshot {
                watch_keys,
                canonical_worktree_root,
                snapshot,
            } => {
                self.live.git_snapshots.borrow_mut().insert(
                    watch_keys,
                    canonical_worktree_root,
                    *snapshot,
                );
            }
            GitUiEvent::Error { path, message } => {
                let redactor = self.redactor.as_deref();
                let safe_path = format_display_path(
                    redactor,
                    &path.to_string_lossy(),
                    current_home_dir().as_deref(),
                    DEFAULT_MAX_DISPLAY_CHARS,
                );
                let safe_message =
                    sanitize_display_text_opt(redactor, &message, DEFAULT_MAX_DISPLAY_CHARS);
                tracing::debug!(
                    path = %safe_path,
                    error = %safe_message,
                    "git bridge watch notice"
                );
            }
        }
    }

    pub(crate) fn git(&self) -> Option<Rc<GitBridge>> {
        self.live.git.clone()
    }

    pub(crate) fn git_snapshots(&self) -> Rc<RefCell<GitSnapshotCache>> {
        Rc::clone(&self.live.git_snapshots)
    }

    pub(crate) fn monitor(&self) -> Option<Rc<MonitorBridge>> {
        self.live.monitor.clone()
    }

    /// The latest sample.
    pub(crate) fn monitor_state(&self) -> Rc<MonitorState> {
        Rc::clone(&self.live.monitor_state)
    }
}
