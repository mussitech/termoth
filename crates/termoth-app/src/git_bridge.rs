use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

use termoth_git::{
    GitError, HeadRef, RepoInspector, RepoSnapshot, RepoWatcher, WatchConfig, WatchEvent,
    WorktreeHealth,
};

const GIT_CMD_QUEUE_CAPACITY: usize = 64;
const GIT_UI_EVENT_CAPACITY: usize = 128;

/// Live repository update bridged from `termoth-git` background threads into GPUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitUiEvent {
    /// Fresh repository status and worktree health snapshot.
    Snapshot {
        watch_key: PathBuf,
        snapshot: Box<RepoSnapshot>,
    },
    /// Non-fatal git watch or inspection error for a watched root.
    Error { path: PathBuf, message: String },
}

enum GitCommand {
    WatchDir(PathBuf),
    UnwatchDir(PathBuf),
    RefreshDir(PathBuf),
    Shutdown,
}

/// Non-blocking bridge owning [`RepoWatcher`] and [`RepoInspector`] on dedicated std threads
/// so repository discovery, status inspection, and filesystem watching never touch the UI thread.
pub struct GitBridge {
    cmd_tx: Option<SyncSender<GitCommand>>,
    shutdown: Arc<AtomicBool>,
    cmd_thread: Option<JoinHandle<()>>,
    pump_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for GitBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitBridge")
            .field("active", &!self.shutdown.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl GitBridge {
    /// Spawns the `termoth-git` background command and event-pump threads and returns the bounded
    /// [`async_channel::Receiver`] for GPUI's foreground executor to drain.
    pub fn start() -> Result<(Self, async_channel::Receiver<GitUiEvent>), GitError> {
        let (watcher, watch_rx) = RepoWatcher::new(WatchConfig::default())?;
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<GitCommand>(GIT_CMD_QUEUE_CAPACITY);
        let (event_tx, event_rx) = async_channel::bounded::<GitUiEvent>(GIT_UI_EVENT_CAPACITY);
        let shutdown = Arc::new(AtomicBool::new(false));

        let cmd_event_tx = event_tx.clone();
        let cmd_shutdown = Arc::clone(&shutdown);
        let cmd_thread = thread::Builder::new()
            .name("termoth-git-bridge-cmd".to_owned())
            .spawn(move || {
                run_command_loop(watcher, cmd_rx, cmd_event_tx, &cmd_shutdown);
            })
            .map_err(|err| GitError::WorkerSpawn(err.to_string()))?;

        let pump_shutdown = Arc::clone(&shutdown);
        let pump_thread = match thread::Builder::new()
            .name("termoth-git-bridge-pump".to_owned())
            .spawn(move || {
                run_pump_loop(watch_rx, event_tx, &pump_shutdown);
            }) {
            Ok(handle) => handle,
            Err(err) => {
                shutdown.store(true, Ordering::Release);
                let _ = cmd_tx.try_send(GitCommand::Shutdown);
                drop(cmd_tx);
                let _ = cmd_thread.join();
                return Err(GitError::WorkerSpawn(err.to_string()));
            }
        };

        Ok((
            Self {
                cmd_tx: Some(cmd_tx),
                shutdown,
                cmd_thread: Some(cmd_thread),
                pump_thread: Some(pump_thread),
            },
            event_rx,
        ))
    }

    /// Registers `dir` for coalesced live git watching and triggers an immediate background snapshot.
    pub fn watch_dir(&self, dir: PathBuf) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.try_send(GitCommand::WatchDir(dir));
        }
    }

    /// Stops watching a previously registered directory.
    pub fn unwatch_dir(&self, dir: PathBuf) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.try_send(GitCommand::UnwatchDir(dir));
        }
    }

    /// Requests an immediate background refresh for `dir`.
    pub fn refresh_dir(&self, dir: PathBuf) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.try_send(GitCommand::RefreshDir(dir));
        }
    }
}

impl Drop for GitBridge {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.try_send(GitCommand::Shutdown);
        }
        if let Some(handle) = self.cmd_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.pump_thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_command_loop(
    mut watcher: RepoWatcher,
    cmd_rx: mpsc::Receiver<GitCommand>,
    event_tx: async_channel::Sender<GitUiEvent>,
    shutdown: &AtomicBool,
) {
    let inspector = RepoInspector::new();
    let mut watched_dirs: HashSet<PathBuf> = HashSet::new();

    while let Ok(cmd) = cmd_rx.recv() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        match cmd {
            GitCommand::Shutdown => break,
            GitCommand::WatchDir(dir) => {
                if !watched_dirs.insert(dir.clone()) {
                    watcher.trigger_refresh(&dir);
                    continue;
                }
                match inspector.inspect(&dir) {
                    Ok(snapshot) => {
                        let watch_root = snapshot.worktree_root.clone();
                        let _ = event_tx.try_send(GitUiEvent::Snapshot {
                            watch_key: dir.clone(),
                            snapshot: Box::new(snapshot),
                        });
                        if let Err(err) = watcher.watch(&watch_root) {
                            tracing::debug!(
                                path = %watch_root.display(),
                                error = %err,
                                "failed to attach filesystem watcher to git worktree"
                            );
                        }
                    }
                    Err(err) => {
                        watched_dirs.remove(&dir);
                        tracing::debug!(
                            path = %dir.display(),
                            error = %err,
                            "directory is not a git repository or could not be inspected"
                        );
                    }
                }
            }
            GitCommand::UnwatchDir(dir) => {
                watched_dirs.remove(&dir);
                if let Err(err) = watcher.unwatch(&dir) {
                    tracing::debug!(path = %dir.display(), error = %err, "unwatch failed");
                }
            }
            GitCommand::RefreshDir(dir) => {
                watcher.trigger_refresh(&dir);
            }
        }
    }

    drop(watcher);
}

fn run_pump_loop(
    watch_rx: mpsc::Receiver<WatchEvent>,
    event_tx: async_channel::Sender<GitUiEvent>,
    shutdown: &AtomicBool,
) {
    while let Ok(event) = watch_rx.recv() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let ui_event = match event {
            WatchEvent::Snapshot(snapshot) => GitUiEvent::Snapshot {
                watch_key: snapshot.worktree_root.clone(),
                snapshot: Box::new(snapshot),
            },
            WatchEvent::Error { path, message } => GitUiEvent::Error { path, message },
        };
        if event_tx.try_send(ui_event).is_err() && event_tx.is_closed() {
            break;
        }
    }
}

/// Formats a [`HeadRef`] into a concise pill label for sidebar and footer display.
#[must_use]
pub fn format_head_ref(head: &HeadRef) -> String {
    match head {
        HeadRef::Branch(name) => name.clone(),
        HeadRef::Detached(oid) => {
            let short: String = oid.chars().take(7).collect();
            format!("@{short}")
        }
        HeadRef::Unborn(Some(name)) => format!("{name} (unborn)"),
        HeadRef::Unborn(None) => "unborn".to_owned(),
    }
}

/// Returns `true` when `.worktrees` points to an unmounted volume or broken symlink.
#[must_use]
pub const fn is_broken_worktree(snapshot: &RepoSnapshot) -> bool {
    matches!(
        snapshot.worktree_health,
        WorktreeHealth::UnmountedOrBroken { .. }
    )
}
