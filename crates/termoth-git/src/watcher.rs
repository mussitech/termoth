use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tracing::warn;

use crate::inspector::{RepoInspector, discover_repo};
use crate::types::{DEFAULT_DEBOUNCE_WINDOW, GitError, InspectOptions, RepoSnapshot};

/// Maximum number of background git-inspection worker threads.
pub const MAX_WORKER_THREADS: usize = 4;

/// Maximum number of repositories concurrently registered in a single [`RepoWatcher`].
pub const MAX_WATCHED_REPOS: usize = 64;

/// Default upper bound before flushing continuous filesystem churn.
pub const DEFAULT_MAX_COALESCE_DELAY: Duration = Duration::from_millis(600);

/// Bounded capacity of the internal control channel feeding the debouncer thread.
const CONTROL_CHANNEL_CAPACITY: usize = 512;

/// Bounded capacity of the outbound [`WatchEvent`] channel delivered to callers.
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Hard upper bound on queued repository refresh requests inside [`WorkerPool`].
const MAX_WORKER_QUEUE_LEN: usize = 256;

/// Poll interval used in the debouncer so out-of-band shutdown/rescan flags are observed promptly.
const DEBOUNCE_POLL_SLICE: Duration = Duration::from_millis(50);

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
/// `watch_root` (such as `target/`, `node_modules/`, `.git/objects/`,
/// descendants of `.worktrees/`, `.claude/worktrees/`, or `.git/worktrees/`).
///
/// Changes to the `.worktrees` entry itself (without any child component) are
/// intentionally **not** ignored so symlink mount/unmount transitions refresh
/// [`crate::WorktreeHealth`].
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

    let mut components = rel.components().peekable();
    let mut prev_component: Option<&str> = None;
    while let Some(component) = components.next() {
        if let Component::Normal(seg) = component {
            let Some(name) = seg.to_str() else {
                prev_component = None;
                continue;
            };
            let has_descendant = components.peek().is_some();
            if name == ".worktrees" {
                if has_descendant && ignored_dirs.iter().any(|ignored| ignored == ".worktrees") {
                    return true;
                }
            } else if ignored_dirs.iter().any(|ignored| ignored == name) {
                return true;
            }
            if prev_component == Some(".claude") && name == "worktrees" {
                return true;
            }
            if prev_component == Some(".git") && matches!(name, "worktrees" | "objects") {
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
    /// repository roots using `inspector` and emits results to bounded `event_tx`.
    pub fn new(
        worker_threads: usize,
        inspector: RepoInspector,
        event_tx: SyncSender<WatchEvent>,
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
            match thread::Builder::new()
                .name(format!("termoth-git-worker-{idx}"))
                .spawn(move || {
                    worker_loop(&shared_clone, &inspector_clone, &tx_clone);
                }) {
                Ok(handle) => handles.push(handle),
                Err(err) => {
                    {
                        let mut state = lock_unpoisoned(&shared.state);
                        state.shutdown = true;
                        shared.condvar.notify_all();
                    }
                    for handle in handles.drain(..) {
                        let _ = handle.join();
                    }
                    return Err(GitError::WorkerSpawn(err.to_string()));
                }
            }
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
    /// scheduled once the in-flight pass completes. Excess submissions beyond
    /// the bounded queue ceiling are dropped safely.
    pub fn submit(&self, repo_root: PathBuf) {
        let mut state = lock_unpoisoned(&self.shared.state);
        if state.shutdown {
            return;
        }
        if state.in_flight.contains(&repo_root) {
            if state.requeue.len() < MAX_WORKER_QUEUE_LEN {
                state.requeue.insert(repo_root);
            }
            return;
        }
        if state.queued.contains(&repo_root) {
            return;
        }
        if state.queue.len() >= MAX_WORKER_QUEUE_LEN {
            warn!(
                queue_limit = MAX_WORKER_QUEUE_LEN,
                "worker pool queue full; dropping refresh submission"
            );
            return;
        }
        state.queued.insert(repo_root.clone());
        state.queue.push_back(repo_root);
        self.shared.condvar.notify_one();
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

fn worker_loop(shared: &PoolShared, inspector: &RepoInspector, event_tx: &SyncSender<WatchEvent>) {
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

        let receiver_disconnected = match event_tx.try_send(event) {
            Ok(()) => false,
            Err(TrySendError::Full(_)) => {
                warn!("watch event channel full; dropping stale repository event");
                false
            }
            Err(TrySendError::Disconnected(_)) => true,
        };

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
        if state.requeue.remove(&repo_root)
            && state.queue.len() < MAX_WORKER_QUEUE_LEN
            && state.queued.insert(repo_root.clone())
        {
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
    DirtyRoots(Vec<PathBuf>),
    WatchError(notify::Error),
    Trigger(PathBuf),
    Shutdown,
}

/// Coalesced filesystem watcher backed by `notify`, bounded channels, and a bounded [`WorkerPool`].
///
/// Events inside `target/`, `node_modules/`, `.git/objects/`, descendants of
/// `.worktrees/`, `.claude/worktrees/`, and `.git/worktrees/` beneath each
/// watched root are filtered directly in the OS watcher callback before
/// enqueuing so nested builds and worktrees never trigger event storms.
pub struct RepoWatcher {
    watcher: Option<RecommendedWatcher>,
    registry: Arc<Mutex<Vec<WatchedRepo>>>,
    control_tx: Option<SyncSender<ControlMsg>>,
    shutdown: Arc<AtomicBool>,
    rescan_needed: Arc<AtomicBool>,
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
    /// Creates a new coalesced repository watcher and returns the bounded receiver
    /// for background [`WatchEvent`] updates.
    pub fn new(config: WatchConfig) -> Result<(Self, Receiver<WatchEvent>), GitError> {
        let (event_tx, event_rx) = mpsc::sync_channel(EVENT_CHANNEL_CAPACITY);
        let inspector = RepoInspector::with_options(config.inspect_options.clone());
        let pool = WorkerPool::new(config.worker_threads, inspector, event_tx.clone())?;
        let worker_count = pool.worker_count();
        let workers = Arc::new(Mutex::new(Some(pool)));
        let registry: Arc<Mutex<Vec<WatchedRepo>>> = Arc::new(Mutex::new(Vec::new()));
        let ignored_dirs = Arc::new(config.ignored_dirs);
        let shutdown = Arc::new(AtomicBool::new(false));
        let rescan_needed = Arc::new(AtomicBool::new(false));

        let (control_tx, control_rx) = mpsc::sync_channel(CONTROL_CHANNEL_CAPACITY);
        let notify_tx = control_tx.clone();
        let cb_registry = Arc::clone(&registry);
        let cb_ignored_dirs = Arc::clone(&ignored_dirs);
        let cb_shutdown = Arc::clone(&shutdown);
        let cb_rescan = Arc::clone(&rescan_needed);

        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if cb_shutdown.load(Ordering::Acquire) {
                return;
            }
            let msg = match res {
                Ok(event) => {
                    if matches!(event.kind, EventKind::Access(_)) {
                        return;
                    }
                    let dirty_roots =
                        resolve_relevant_roots(&event, &cb_registry, &cb_ignored_dirs);
                    if dirty_roots.is_empty() {
                        return;
                    }
                    ControlMsg::DirtyRoots(dirty_roots)
                }
                Err(err) => ControlMsg::WatchError(err),
            };
            if matches!(notify_tx.try_send(msg), Err(TrySendError::Full(_))) {
                cb_rescan.store(true, Ordering::Release);
            }
        })?;

        let max_supported_delay = Duration::from_secs(3_600);
        let debounce_window = config.debounce_window.min(max_supported_delay);
        let max_coalesce_delay = config
            .max_coalesce_delay
            .min(max_supported_delay)
            .max(debounce_window);

        let ctx = DebounceContext {
            control_rx,
            registry: Arc::clone(&registry),
            workers: Arc::clone(&workers),
            event_tx,
            shutdown: Arc::clone(&shutdown),
            rescan_needed: Arc::clone(&rescan_needed),
            debounce_window,
            max_coalesce_delay,
        };

        let debounce_handle = match thread::Builder::new()
            .name("termoth-git-debouncer".to_owned())
            .spawn(move || {
                debounce_loop(ctx);
            }) {
            Ok(handle) => handle,
            Err(err) => {
                shutdown.store(true, Ordering::Release);
                drop(watcher);
                drop(control_tx);
                if let Some(mut pool) = lock_unpoisoned(&workers).take() {
                    pool.shutdown();
                }
                return Err(GitError::WorkerSpawn(err.to_string()));
            }
        };

        Ok((
            Self {
                watcher: Some(watcher),
                registry,
                control_tx: Some(control_tx),
                shutdown,
                rescan_needed,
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
            if registry.len() >= MAX_WATCHED_REPOS {
                return Err(GitError::Repository {
                    context: "watch_limit",
                    detail: format!(
                        "maximum watched repository limit ({MAX_WATCHED_REPOS}) reached"
                    ),
                });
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
            registry
                .iter()
                .position(|item| {
                    item.worktree_root == target
                        || (canonical_target.is_some()
                            && item.canonical_worktree_root == canonical_target)
                })
                .map(|pos| registry.remove(pos))
        };

        if let Some(entry) = removed
            && let Some(watcher) = self.watcher.as_mut()
        {
            let worktree_res = watcher.unwatch(&entry.worktree_root);
            let git_dir_res = entry
                .extra_git_dir
                .as_deref()
                .map(|git_dir| watcher.unwatch(git_dir));
            worktree_res?;
            if let Some(Err(err)) = git_dir_res {
                return Err(GitError::Watch(err));
            }
        }

        Ok(())
    }

    /// Triggers an immediate coalesced refresh for a registered watched repository
    /// matching `repo_path` on the worker pool. Unwatched paths are ignored.
    pub fn trigger_refresh(&self, repo_path: impl AsRef<Path>) {
        if self.shutdown.load(Ordering::Acquire) {
            return;
        }
        let Some(matched_root) = self.find_registered_root(repo_path.as_ref()) else {
            return;
        };
        if let Some(tx) = self.control_tx.as_ref()
            && matches!(
                tx.try_send(ControlMsg::Trigger(matched_root)),
                Err(TrySendError::Full(_))
            )
        {
            self.rescan_needed.store(true, Ordering::Release);
        }
    }

    fn find_registered_root(&self, target: &Path) -> Option<PathBuf> {
        let canonical_target = fs::canonicalize(target).ok();
        let registry = lock_unpoisoned(&self.registry);

        if let Some(exact) = registry.iter().find(|item| {
            item.worktree_root == target
                || canonical_target
                    .as_deref()
                    .is_some_and(|canon| item.canonical_worktree_root.as_deref() == Some(canon))
        }) {
            return Some(exact.worktree_root.clone());
        }

        let canon = canonical_target.as_deref()?;
        registry
            .iter()
            .filter_map(|item| {
                let root = item.canonical_worktree_root.as_deref()?;
                canon
                    .starts_with(root)
                    .then_some((item, root.as_os_str().len()))
            })
            .max_by_key(|&(_, len)| len)
            .map(|(item, _)| item.worktree_root.clone())
    }
}

impl Drop for RepoWatcher {
    fn drop(&mut self) {
        // 1. Signal out-of-band shutdown immediately so nothing blocks behind a backlog.
        self.shutdown.store(true, Ordering::Release);

        // 2. Stop OS watch callbacks and release the callback's channel sender clone.
        self.watcher.take();

        // 3. Best-effort non-blocking wakeup, then drop the final control sender to disconnect immediately.
        if let Some(tx) = self.control_tx.take() {
            let _ = tx.try_send(ControlMsg::Shutdown);
        }

        // 4. Join the debouncer thread.
        if let Some(handle) = self.debounce_handle.take() {
            let _ = handle.join();
        }

        // 5. Shut down and join all worker pool threads.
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

struct DebounceContext {
    control_rx: Receiver<ControlMsg>,
    registry: Arc<Mutex<Vec<WatchedRepo>>>,
    workers: Arc<Mutex<Option<WorkerPool>>>,
    event_tx: SyncSender<WatchEvent>,
    shutdown: Arc<AtomicBool>,
    rescan_needed: Arc<AtomicBool>,
    debounce_window: Duration,
    max_coalesce_delay: Duration,
}

fn debounce_loop(ctx: DebounceContext) {
    let mut pending: HashMap<PathBuf, PendingDirty> = HashMap::new();

    loop {
        if ctx.shutdown.load(Ordering::Acquire) {
            return;
        }

        if ctx.rescan_needed.swap(false, Ordering::AcqRel) {
            let now = Instant::now();
            let watched = lock_unpoisoned(&ctx.registry).clone();
            for repo in &watched {
                mark_dirty(&mut pending, &repo.worktree_root, now);
            }
        }

        let next_deadline = pending
            .values()
            .map(|entry| {
                let quiet_deadline = entry.last_seen + ctx.debounce_window;
                let hard_deadline = entry.first_seen + ctx.max_coalesce_delay;
                quiet_deadline.min(hard_deadline)
            })
            .min();

        let wait = match next_deadline {
            None => DEBOUNCE_POLL_SLICE,
            Some(deadline) => deadline
                .saturating_duration_since(Instant::now())
                .min(DEBOUNCE_POLL_SLICE),
        };

        let msg = if wait.is_zero() {
            None
        } else {
            match ctx.control_rx.recv_timeout(wait) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };

        if ctx.shutdown.load(Ordering::Acquire) {
            return;
        }

        if let Some(msg) = msg {
            match msg {
                ControlMsg::Shutdown => return,
                ControlMsg::Trigger(path) => {
                    submit_to_pool(&ctx.workers, path);
                }
                ControlMsg::DirtyRoots(roots) => {
                    let now = Instant::now();
                    for root in roots {
                        mark_dirty(&mut pending, &root, now);
                    }
                }
                ControlMsg::WatchError(err) => {
                    let (error_kind, io_kind) = loggable_watch_error(&err.kind);
                    warn!(error_kind, ?io_kind, "filesystem watcher reported error");
                    let path = err
                        .paths
                        .first()
                        .cloned()
                        .unwrap_or_else(|| PathBuf::from("."));
                    let _ = ctx.event_tx.try_send(WatchEvent::Error {
                        path,
                        message: err.to_string(),
                    });
                }
            }
        }

        if ctx.rescan_needed.swap(false, Ordering::AcqRel) {
            let now = Instant::now();
            let watched = lock_unpoisoned(&ctx.registry).clone();
            for repo in &watched {
                mark_dirty(&mut pending, &repo.worktree_root, now);
            }
        }

        let now = Instant::now();
        let mut ready = Vec::new();
        pending.retain(|root, entry| {
            let quiet_elapsed =
                now.saturating_duration_since(entry.last_seen) >= ctx.debounce_window;
            let hard_elapsed =
                now.saturating_duration_since(entry.first_seen) >= ctx.max_coalesce_delay;
            if quiet_elapsed || hard_elapsed {
                ready.push(root.clone());
                false
            } else {
                true
            }
        });

        for root in ready {
            submit_to_pool(&ctx.workers, root);
        }
    }
}

fn resolve_relevant_roots(
    event: &Event,
    registry: &Mutex<Vec<WatchedRepo>>,
    ignored_dirs: &[String],
) -> Vec<PathBuf> {
    let registry_guard = lock_unpoisoned(registry);
    if registry_guard.is_empty() {
        return Vec::new();
    }

    // Empty path list can indicate a backend rescan event; refresh all watched roots.
    if event.paths.is_empty() {
        return registry_guard
            .iter()
            .map(|repo| repo.worktree_root.clone())
            .collect();
    }

    let mut dirty = Vec::new();
    for event_path in &event.paths {
        for repo in registry_guard.iter() {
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
                ) && !dirty.contains(&repo.worktree_root)
                {
                    dirty.push(repo.worktree_root.clone());
                }
                continue;
            }

            if let Some(extra_git_dir) = repo.extra_git_dir.as_deref()
                && path_matches_root(
                    event_path,
                    extra_git_dir,
                    repo.canonical_extra_git_dir.as_deref(),
                )
                && !dirty.contains(&repo.worktree_root)
            {
                dirty.push(repo.worktree_root.clone());
            }
        }
    }

    dirty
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

/// A watcher error as logged: its kind, never its message or paths.
fn loggable_watch_error(kind: &notify::ErrorKind) -> (&'static str, Option<std::io::ErrorKind>) {
    match kind {
        notify::ErrorKind::Io(err) => ("io error", Some(err.kind())),
        notify::ErrorKind::PathNotFound => ("path not found", None),
        notify::ErrorKind::WatchNotFound => ("watch not found", None),
        notify::ErrorKind::InvalidConfig(_) => ("invalid watcher configuration", None),
        notify::ErrorKind::MaxFilesWatch => ("OS file watch limit reached", None),
        notify::ErrorKind::WatchStartFailed => ("failed to start watching", None),
        notify::ErrorKind::Generic(_) => ("generic watcher error", None),
        _ => ("unknown watcher error", None),
    }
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
