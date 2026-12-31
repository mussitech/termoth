use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tracing::warn;

use crate::inspector::{RepoInspector, discover_repo};
use crate::types::{DEFAULT_DEBOUNCE_WINDOW, GitError, InspectOptions, RepoSnapshot};

/// Maximum number of background git-inspection worker threads.
pub const MAX_WORKER_THREADS: usize = 4;

/// Default upper bound before flushing continuous filesystem churn.
pub const DEFAULT_MAX_COALESCE_DELAY: Duration = Duration::from_millis(600);

/// Returns the bounded default worker thread count:
/// `min(4, available_parallelism / 2).max(1)`.
pub fn default_worker_threads() -> usize {
    let cpus = thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(1);
    (cpus / 2).clamp(1, MAX_WORKER_THREADS)
}

/// Configuration for [`RepoWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchConfig {
    /// Quiet window used to coalesce bursts of filesystem events (default: 150 ms).
    pub debounce_window: Duration,
    /// Maximum delay before dispatching a refresh under continuous writes (default: 600 ms).
    pub max_coalesce_delay: Duration,
    /// Number of background inspection worker threads (clamped to `1..=4`).
    pub worker_threads: usize,
    /// Repository inspection options applied by worker threads.
    pub inspect_options: InspectOptions,
    /// Directory component names beneath a watched root ignored to prevent event storms.
    pub ignored_dirs: Vec<String>,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            debounce_window: DEFAULT_DEBOUNCE_WINDOW,
            max_coalesce_delay: DEFAULT_MAX_COALESCE_DELAY,
            worker_threads: default_worker_threads(),
            inspect_options: InspectOptions::default(),
            ignored_dirs: vec![
                "target".to_owned(),
                "node_modules".to_owned(),
                ".worktrees".to_owned(),
            ],
        }
    }
}

/// Events emitted asynchronously by [`RepoWatcher`] after coalescing and inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// Fresh repository snapshot computed on a background worker thread.
    Snapshot(RepoSnapshot),
    /// Non-fatal inspection or watch error for a watched repository root.
    Error { path: PathBuf, message: String },
}

/// Returns `true` when `event_path` falls inside an ignored subtree beneath
/// `watch_root` (such as `target/`, `node_modules/`, `.worktrees/`,
/// `.claude/worktrees/`, or `.git/worktrees/`).
///
/// Relative path extraction strips `watch_root` (or `canonical_root` when
/// provided) first, so watching a repository that itself lives inside a parent
/// `.worktrees/<name>` directory still receives events for its own files.
pub fn should_ignore_path(
    watch_root: &Path,
    canonical_root: Option<&Path>,
    event_path: &Path,
    ignored_dirs: &[String],
) -> bool {
    let relative = event_path
        .strip_prefix(watch_root)
        .ok()
        .or_else(|| canonical_root.and_then(|canon| event_path.strip_prefix(canon).ok()));

    let Some(rel) = relative else {
        return false;
    };

    let mut prev_component: Option<&str> = None;
    for component in rel.components() {
        if let Component::Normal(seg) = component {
            let Some(name) = seg.to_str() else {
                prev_component = None;
                continue;
            };
            if ignored_dirs.iter().any(|ignored| ignored == name) {
                return true;
            }
            if matches!(prev_component, Some(".claude" | ".git")) && name == "worktrees" {
                return true;
            }
            prev_component = Some(name);
        } else {
            prev_component = None;
        }
    }

    false
}

/// Bounded, deduplicated background worker pool for repository snapshot refreshes.
pub struct WorkerPool {
    shared: Arc<PoolShared>,
    handles: Vec<JoinHandle<()>>,
}

impl fmt::Debug for WorkerPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerPool")
            .field("worker_count", &self.handles.len())
            .finish_non_exhaustive()
    }
}

struct PoolShared {
    state: Mutex<PoolState>,
    condvar: Condvar,
}

struct PoolState {
    queue: VecDeque<PathBuf>,
    queued: HashSet<PathBuf>,
    in_flight: HashSet<PathBuf>,
    requeue: HashSet<PathBuf>,
    shutdown: bool,
}

impl WorkerPool {
    /// Spawns a bounded worker pool (`1..=4` threads) that inspects submitted
    /// repository roots using `inspector` and emits results to `event_tx`.
    pub fn new(
        worker_threads: usize,
        inspector: RepoInspector,
        event_tx: Sender<WatchEvent>,
    ) -> Result<Self, GitError> {
        let count = if worker_threads == 0 {
            default_worker_threads()
        } else {
            worker_threads.clamp(1, MAX_WORKER_THREADS)
        };

        let shared = Arc::new(PoolShared {
            state: Mutex::new(PoolState {
                queue: VecDeque::new(),
                queued: HashSet::new(),
                in_flight: HashSet::new(),
                requeue: HashSet::new(),
                shutdown: false,
            }),
            condvar: Condvar::new(),
        });

        let mut handles = Vec::with_capacity(count);
        for idx in 0..count {
            let shared_clone = Arc::clone(&shared);
            let inspector_clone = inspector.clone();
            let tx_clone = event_tx.clone();
            let handle = thread::Builder::new()
                .name(format!("termoth-git-worker-{idx}"))
                .spawn(move || {
                    worker_loop(&shared_clone, &inspector_clone, &tx_clone);
                })
                .map_err(|err| GitError::WorkerSpawn(err.to_string()))?;
            handles.push(handle);
        }

        Ok(Self { shared, handles })
    }

    /// Returns the number of live worker threads in this pool.
    pub fn worker_count(&self) -> usize {
        self.handles.len()
    }

    /// Schedules a coalesced inspection for `repo_root`.
    ///
    /// If `repo_root` is already queued, the duplicate submission is dropped.
    /// If `repo_root` is currently being inspected, a single trailing re-run is
    /// scheduled once the in-flight pass completes.
    pub fn submit(&self, repo_root: PathBuf) {
        let mut state = lock_unpoisoned(&self.shared.state);
        if state.shutdown {
            return;
        }
        if state.in_flight.contains(&repo_root) {
            state.requeue.insert(repo_root);
            return;
        }
        if state.queued.insert(repo_root.clone()) {
            state.queue.push_back(repo_root);
            self.shared.condvar.notify_one();
        }
    }

    /// Stops accepting work, wakes all workers, and joins every thread.
    pub fn shutdown(&mut self) {
        {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.shutdown = true;
            state.queue.clear();
            state.queued.clear();
            state.requeue.clear();
            self.shared.condvar.notify_all();
        }

        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(shared: &PoolShared, inspector: &RepoInspector, event_tx: &Sender<WatchEvent>) {
    loop {
        let repo_root = {
            let mut state = lock_unpoisoned(&shared.state);
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(root) = state.queue.pop_front() {
                    state.queued.remove(&root);
                    state.in_flight.insert(root.clone());
                    break root;
                }
                state = wait_unpoisoned(&shared.condvar, state);
            }
        };

        let event = match inspector.inspect(&repo_root) {
            Ok(snapshot) => WatchEvent::Snapshot(snapshot),
            Err(err) => WatchEvent::Error {
                path: repo_root.clone(),
                message: err.to_string(),
            },
        };

        let receiver_disconnected = event_tx.send(event).is_err();

        let mut state = lock_unpoisoned(&shared.state);
        state.in_flight.remove(&repo_root);
        if receiver_disconnected || state.shutdown {
            state.requeue.remove(&repo_root);
            if receiver_disconnected {
                state.shutdown = true;
                shared.condvar.notify_all();
                return;
            }
            continue;
        }
        if state.requeue.remove(&repo_root) && state.queued.insert(repo_root.clone()) {
            state.queue.push_back(repo_root);
            shared.condvar.notify_one();
        }
    }
}

#[derive(Debug, Clone)]
struct WatchedRepo {
    worktree_root: PathBuf,
    canonical_worktree_root: Option<PathBuf>,
    extra_git_dir: Option<PathBuf>,
    canonical_extra_git_dir: Option<PathBuf>,
}

enum ControlMsg {
    FsEvent(notify::Result<Event>),
    Trigger(PathBuf),
    Shutdown,
}

/// Coalesced filesystem watcher backed by `notify` and a bounded [`WorkerPool`].
///
/// Events inside `target/`, `node_modules/`, `.worktrees/`, `.claude/worktrees/`,
/// and `.git/worktrees/` beneath each watched root are ignored before debouncing
/// so nested builds and worktrees never trigger event storms.
pub struct RepoWatcher {
    watcher: Option<RecommendedWatcher>,
    registry: Arc<Mutex<Vec<WatchedRepo>>>,
    control_tx: Sender<ControlMsg>,
    debounce_handle: Option<JoinHandle<()>>,
    workers: Arc<Mutex<Option<WorkerPool>>>,
    worker_count: usize,
}

impl fmt::Debug for RepoWatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let watched_count = lock_unpoisoned(&self.registry).len();
        f.debug_struct("RepoWatcher")
            .field("watched_repos", &watched_count)
            .field("worker_count", &self.worker_count)
            .finish_non_exhaustive()
    }
}

impl RepoWatcher {
    /// Creates a new coalesced repository watcher and returns the receiver for
    /// background [`WatchEvent`] updates.
    pub fn new(config: WatchConfig) -> Result<(Self, Receiver<WatchEvent>), GitError> {
        let (event_tx, event_rx) = mpsc::channel();
        let inspector = RepoInspector::with_options(config.inspect_options.clone());
        let pool = WorkerPool::new(config.worker_threads, inspector, event_tx.clone())?;
        let worker_count = pool.worker_count();
        let workers = Arc::new(Mutex::new(Some(pool)));
        let registry: Arc<Mutex<Vec<WatchedRepo>>> = Arc::new(Mutex::new(Vec::new()));

        let (control_tx, control_rx) = mpsc::channel();
        let notify_tx = control_tx.clone();
        let watcher = notify::recommended_watcher(move |res| {
            let _ = notify_tx.send(ControlMsg::FsEvent(res));
        })?;

        let registry_clone = Arc::clone(&registry);
        let workers_clone = Arc::clone(&workers);
        let max_supported_delay = Duration::from_secs(3_600);
        let debounce_window = config.debounce_window.min(max_supported_delay);
        let max_coalesce_delay = config
            .max_coalesce_delay
            .min(max_supported_delay)
            .max(debounce_window);
        let ignored_dirs = config.ignored_dirs;

        let debounce_handle = thread::Builder::new()
            .name("termoth-git-debouncer".to_owned())
            .spawn(move || {
                debounce_loop(
                    control_rx,
                    &registry_clone,
                    &workers_clone,
                    &event_tx,
                    debounce_window,
                    max_coalesce_delay,
                    &ignored_dirs,
                );
            })
            .map_err(|err| GitError::WorkerSpawn(err.to_string()))?;

        Ok((
            Self {
                watcher: Some(watcher),
                registry,
                control_tx,
                debounce_handle: Some(debounce_handle),
                workers,
                worker_count,
            },
            event_rx,
        ))
    }

    /// Returns the number of background worker threads handling inspections.
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Starts watching the git repository containing `repo_path`.
    ///
    /// For linked worktrees whose private git metadata directory lives outside
    /// the worktree directory, the private git directory is also watched
    /// non-recursively so `HEAD` and index updates trigger coalesced refreshes.
    pub fn watch(&mut self, repo_path: impl AsRef<Path>) -> Result<(), GitError> {
        let repo = discover_repo(repo_path.as_ref())?;
        let Some(worktree_root) = repo.workdir().map(Path::to_path_buf) else {
            return Err(GitError::BareRepository {
                path: repo.git_dir().to_path_buf(),
            });
        };
        let canonical_worktree_root = fs::canonicalize(&worktree_root).ok();

        let git_dir = repo.git_dir().to_path_buf();
        let canonical_git_dir = fs::canonicalize(&git_dir).ok();
        let git_dir_inside_worktree = git_dir.starts_with(&worktree_root)
            || canonical_git_dir
                .as_deref()
                .zip(canonical_worktree_root.as_deref())
                .is_some_and(|(cg, cw)| cg.starts_with(cw));
        let (extra_git_dir, canonical_extra_git_dir) = if git_dir_inside_worktree {
            (None, None)
        } else {
            (Some(git_dir), canonical_git_dir)
        };

        {
            let registry = lock_unpoisoned(&self.registry);
            if registry.iter().any(|item| {
                item.worktree_root == worktree_root
                    || (canonical_worktree_root.is_some()
                        && item.canonical_worktree_root == canonical_worktree_root)
            }) {
                return Ok(());
            }
        }

        if let Some(watcher) = self.watcher.as_mut() {
            watcher.watch(&worktree_root, RecursiveMode::Recursive)?;
            if let Some(git_dir) = extra_git_dir.as_deref()
                && let Err(err) = watcher.watch(git_dir, RecursiveMode::NonRecursive)
            {
                let _ = watcher.unwatch(&worktree_root);
                return Err(GitError::Watch(err));
            }
        }

        lock_unpoisoned(&self.registry).push(WatchedRepo {
            worktree_root,
            canonical_worktree_root,
            extra_git_dir,
            canonical_extra_git_dir,
        });

        Ok(())
    }

    /// Stops watching the repository rooted at `repo_path`.
    pub fn unwatch(&mut self, repo_path: impl AsRef<Path>) -> Result<(), GitError> {
        let target = repo_path.as_ref();
        let canonical_target = fs::canonicalize(target).ok();

        let removed = {
            let mut registry = lock_unpoisoned(&self.registry);
            if let Some(pos) = registry.iter().position(|item| {
                item.worktree_root == target
                    || (canonical_target.is_some()
                        && item.canonical_worktree_root == canonical_target)
            }) {
                Some(registry.remove(pos))
            } else {
                None
            }
        };

        if let Some(entry) = removed
            && let Some(watcher) = self.watcher.as_mut()
        {
            watcher.unwatch(&entry.worktree_root)?;
            if let Some(git_dir) = entry.extra_git_dir.as_deref() {
                let _ = watcher.unwatch(git_dir);
            }
        }

        Ok(())
    }

    /// Triggers an immediate coalesced refresh for `repo_path` on the worker pool.
    pub fn trigger_refresh(&self, repo_path: impl AsRef<Path>) {
        let _ = self
            .control_tx
            .send(ControlMsg::Trigger(repo_path.as_ref().to_path_buf()));
    }
}

impl Drop for RepoWatcher {
    fn drop(&mut self) {
        // 1. Stop OS watch callbacks first.
        self.watcher.take();

        // 2. Wake and join the debouncer thread.
        let _ = self.control_tx.send(ControlMsg::Shutdown);
        if let Some(handle) = self.debounce_handle.take() {
            let _ = handle.join();
        }

        // 3. Shut down and join all worker pool threads.
        if let Some(mut pool) = lock_unpoisoned(&self.workers).take() {
            pool.shutdown();
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingDirty {
    first_seen: Instant,
    last_seen: Instant,
}

fn debounce_loop(
    control_rx: Receiver<ControlMsg>,
    registry: &Mutex<Vec<WatchedRepo>>,
    workers: &Mutex<Option<WorkerPool>>,
    event_tx: &Sender<WatchEvent>,
    debounce_window: Duration,
    max_coalesce_delay: Duration,
    ignored_dirs: &[String],
) {
    let mut pending: HashMap<PathBuf, PendingDirty> = HashMap::new();

    loop {
        let next_deadline = pending
            .values()
            .map(|entry| {
                let quiet_deadline = entry.last_seen + debounce_window;
                let hard_deadline = entry.first_seen + max_coalesce_delay;
                quiet_deadline.min(hard_deadline)
            })
            .min();

        let msg = match next_deadline {
            None => match control_rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => return,
            },
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    None
                } else {
                    match control_rx.recv_timeout(wait) {
                        Ok(msg) => Some(msg),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        };

        if let Some(msg) = msg {
            match msg {
                ControlMsg::Shutdown => return,
                ControlMsg::Trigger(path) => {
                    submit_to_pool(workers, path);
                }
                ControlMsg::FsEvent(Ok(event)) => {
                    handle_fs_event(event, registry, ignored_dirs, &mut pending);
                }
                ControlMsg::FsEvent(Err(err)) => {
                    warn!(error = %err, "filesystem watcher reported error");
                    let path = err
                        .paths
                        .first()
                        .cloned()
                        .unwrap_or_else(|| PathBuf::from("."));
                    let _ = event_tx.send(WatchEvent::Error {
                        path,
                        message: err.to_string(),
                    });
                }
            }
        }

        let now = Instant::now();
        let mut ready = Vec::new();
        pending.retain(|root, entry| {
            let quiet_elapsed = now.saturating_duration_since(entry.last_seen) >= debounce_window;
            let hard_elapsed =
                now.saturating_duration_since(entry.first_seen) >= max_coalesce_delay;
            if quiet_elapsed || hard_elapsed {
                ready.push(root.clone());
                false
            } else {
                true
            }
        });

        for root in ready {
            submit_to_pool(workers, root);
        }
    }
}

fn handle_fs_event(
    event: Event,
    registry: &Mutex<Vec<WatchedRepo>>,
    ignored_dirs: &[String],
    pending: &mut HashMap<PathBuf, PendingDirty>,
) {
    // Ignore read-only access events so inspections never trigger self-feedback loops.
    if matches!(event.kind, EventKind::Access(_)) {
        return;
    }

    let watched = lock_unpoisoned(registry).clone();
    if watched.is_empty() {
        return;
    }

    let now = Instant::now();

    // Empty path list can indicate a backend rescan event; refresh all watched roots.
    if event.paths.is_empty() {
        for repo in &watched {
            mark_dirty(pending, &repo.worktree_root, now);
        }
        return;
    }

    for event_path in &event.paths {
        for repo in &watched {
            let in_worktree = path_matches_root(
                event_path,
                &repo.worktree_root,
                repo.canonical_worktree_root.as_deref(),
            );
            if in_worktree {
                if !should_ignore_path(
                    &repo.worktree_root,
                    repo.canonical_worktree_root.as_deref(),
                    event_path,
                    ignored_dirs,
                ) {
                    mark_dirty(pending, &repo.worktree_root, now);
                }
                continue;
            }

            if let Some(extra_git_dir) = repo.extra_git_dir.as_deref()
                && path_matches_root(
                    event_path,
                    extra_git_dir,
                    repo.canonical_extra_git_dir.as_deref(),
                )
            {
                mark_dirty(pending, &repo.worktree_root, now);
            }
        }
    }
}

fn path_matches_root(event_path: &Path, root: &Path, canonical_root: Option<&Path>) -> bool {
    event_path.starts_with(root)
        || canonical_root.is_some_and(|canon| event_path.starts_with(canon))
}

fn mark_dirty(pending: &mut HashMap<PathBuf, PendingDirty>, root: &Path, now: Instant) {
    pending
        .entry(root.to_path_buf())
        .and_modify(|entry| entry.last_seen = now)
        .or_insert(PendingDirty {
            first_seen: now,
            last_seen: now,
        });
}

fn submit_to_pool(workers: &Mutex<Option<WorkerPool>>, root: PathBuf) {
    if let Some(pool) = lock_unpoisoned(workers).as_ref() {
        pool.submit(root);
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wait_unpoisoned<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condvar.wait(guard).unwrap_or_else(PoisonError::into_inner)
}
