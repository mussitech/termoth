use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex as StdMutex};
use std::thread;

use termoth_git::{
    GitError, HeadRef, MAX_WATCHED_REPOS, RepoInspector, RepoSnapshot, RepoWatcher, WatchConfig,
    WatchEvent, WorktreeHealth,
};
use termoth_redact::Redactor;

use crate::chrome::{DEFAULT_MAX_DISPLAY_CHARS, sanitize_display_text_opt};

const GIT_CMD_QUEUE_CAPACITY: usize = 64;
const GIT_UI_EVENT_CAPACITY: usize = 128;
const MAX_ALIASES_PER_REPO: usize = 16;

/// Live repository update bridged from `termoth-git` background threads into GPUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitUiEvent {
    /// Fresh repository status and worktree health snapshot with background-resolved keys.
    Snapshot {
        /// Watched paths (original subdirectories, symlinks, and worktree root) mapped to this repo.
        watch_keys: Vec<PathBuf>,
        /// Canonicalized worktree root resolved on the background git thread (never on the UI thread).
        canonical_worktree_root: Option<PathBuf>,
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

#[derive(Debug, Clone)]
struct WatchedRepoEntry {
    worktree_root: PathBuf,
    canonical_worktree_root: Option<PathBuf>,
    alias_keys: VecDeque<PathBuf>,
}

impl WatchedRepoEntry {
    fn new(worktree_root: PathBuf, canonical_worktree_root: Option<PathBuf>) -> Self {
        Self {
            worktree_root,
            canonical_worktree_root,
            alias_keys: VecDeque::new(),
        }
    }

    fn matches_root(&self, root: &Path, canonical_root: Option<&Path>) -> bool {
        self.worktree_root == root
            || self.canonical_worktree_root.as_deref() == Some(root)
            || canonical_root.is_some_and(|canon| {
                self.worktree_root == canon
                    || self.canonical_worktree_root.as_deref() == Some(canon)
            })
    }

    fn owns_path(&self, path: &Path, canonical_path: Option<&Path>) -> bool {
        if self.matches_root(path, canonical_path)
            || self.alias_keys.iter().any(|alias| alias == path)
            || path.starts_with(&self.worktree_root)
            || self
                .canonical_worktree_root
                .as_deref()
                .is_some_and(|canon_root| path.starts_with(canon_root))
        {
            return true;
        }
        canonical_path.is_some_and(|canon| {
            canon.starts_with(&self.worktree_root)
                || self
                    .canonical_worktree_root
                    .as_deref()
                    .is_some_and(|canon_root| canon.starts_with(canon_root))
                || self.alias_keys.iter().any(|alias| alias == canon)
        })
    }

    fn record_alias(&mut self, alias: PathBuf) {
        if alias == self.worktree_root
            || self.canonical_worktree_root.as_deref() == Some(alias.as_path())
        {
            return;
        }
        if let Some(pos) = self
            .alias_keys
            .iter()
            .position(|existing| existing == &alias)
        {
            self.alias_keys.remove(pos);
        } else if self.alias_keys.len() >= MAX_ALIASES_PER_REPO {
            self.alias_keys.pop_front();
        }
        self.alias_keys.push_back(alias);
    }

    fn collect_watch_keys(&self) -> Vec<PathBuf> {
        let mut keys = Vec::with_capacity(self.alias_keys.len() + 2);
        keys.push(self.worktree_root.clone());
        if let Some(canon) = self.canonical_worktree_root.as_ref()
            && canon != &self.worktree_root
        {
            keys.push(canon.clone());
        }
        for alias in &self.alias_keys {
            if !keys.contains(alias) {
                keys.push(alias.clone());
            }
        }
        keys
    }
}

#[derive(Debug, Default)]
struct WatchRegistry {
    entries: VecDeque<WatchedRepoEntry>,
}

impl WatchRegistry {
    fn find_owner_index(&self, path: &Path, canonical_path: Option<&Path>) -> Option<usize> {
        // Prefer the deepest/longest matching worktree root so nested linked worktrees
        // (e.g. `<repo>/.worktrees/<name>`) bind to themselves rather than the parent repo.
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.owns_path(path, canonical_path))
            .max_by_key(|(_, entry)| entry.worktree_root.as_os_str().len())
            .map(|(idx, _)| idx)
    }

    fn find_root_index(&self, root: &Path, canonical_root: Option<&Path>) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.matches_root(root, canonical_root))
    }

    fn touch(&mut self, index: usize) -> Option<&mut WatchedRepoEntry> {
        let entry = self.entries.remove(index)?;
        self.entries.push_back(entry);
        self.entries.back_mut()
    }

    fn evict_to_capacity(&mut self, max_entries: usize) -> Vec<PathBuf> {
        let mut evicted = Vec::new();
        while self.entries.len() >= max_entries {
            if let Some(oldest) = self.entries.pop_front() {
                evicted.push(oldest.worktree_root);
            } else {
                break;
            }
        }
        evicted
    }
}

/// Bounded in-memory UI cache mapping watched directories and worktree roots to their latest
/// [`RepoSnapshot`] without ever performing filesystem I/O on the GPUI render thread.
#[derive(Debug, Default)]
pub struct GitSnapshotCache {
    entries: VecDeque<CachedGitEntry>,
}

#[derive(Debug, Clone)]
struct CachedGitEntry {
    worktree_root: PathBuf,
    canonical_worktree_root: Option<PathBuf>,
    watch_keys: VecDeque<PathBuf>,
    snapshot: RepoSnapshot,
}

impl GitSnapshotCache {
    /// Inserts or updates a repository snapshot, evicting the oldest repository once
    /// [`MAX_WATCHED_REPOS`] is reached.
    pub fn insert(
        &mut self,
        watch_keys: Vec<PathBuf>,
        canonical_worktree_root: Option<PathBuf>,
        snapshot: RepoSnapshot,
    ) {
        let worktree_root = snapshot.worktree_root.clone();
        if let Some(pos) = self.entries.iter().position(|entry| {
            entry.worktree_root == worktree_root
                || (canonical_worktree_root.is_some()
                    && entry.canonical_worktree_root == canonical_worktree_root)
        }) && let Some(mut existing) = self.entries.remove(pos)
        {
            existing.worktree_root = worktree_root;
            if canonical_worktree_root.is_some() {
                existing.canonical_worktree_root = canonical_worktree_root;
            }
            for key in watch_keys {
                push_bounded_key(&mut existing.watch_keys, key);
            }
            existing.snapshot = snapshot;
            self.entries.push_back(existing);
            return;
        }

        while self.entries.len() >= MAX_WATCHED_REPOS {
            self.entries.pop_front();
        }
        let mut keys = VecDeque::new();
        for key in watch_keys {
            push_bounded_key(&mut keys, key);
        }
        self.entries.push_back(CachedGitEntry {
            worktree_root,
            canonical_worktree_root,
            watch_keys: keys,
            snapshot,
        });
    }

    /// Looks up the best matching cached [`RepoSnapshot`] for `path` using pure in-memory path
    /// comparisons (never calls `std::fs::canonicalize`).
    #[must_use]
    pub fn lookup(&self, path: &Path) -> Option<&RepoSnapshot> {
        // 1. Exact match against any known worktree root, canonical root, repo root, or watch alias.
        for entry in self.entries.iter().rev() {
            if entry.worktree_root == path
                || entry.canonical_worktree_root.as_deref() == Some(path)
                || entry.snapshot.repo_root == path
                || entry.watch_keys.iter().any(|key| key == path)
            {
                return Some(&entry.snapshot);
            }
        }

        // 2. Longest prefix match across known roots and watch aliases.
        self.entries
            .iter()
            .filter_map(|entry| {
                let mut best_len: Option<usize> = None;
                for candidate in [
                    Some(entry.worktree_root.as_path()),
                    entry.canonical_worktree_root.as_deref(),
                ]
                .into_iter()
                .flatten()
                .chain(entry.watch_keys.iter().map(PathBuf::as_path))
                {
                    if path.starts_with(candidate) {
                        let len = candidate.as_os_str().len();
                        best_len = Some(best_len.map_or(len, |cur| cur.max(len)));
                    }
                }
                best_len.map(|len| (len, &entry.snapshot))
            })
            .max_by_key(|&(len, _)| len)
            .map(|(_, snapshot)| snapshot)
    }

    /// Returns the number of cached repositories (always `<= MAX_WATCHED_REPOS`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no repository snapshots are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn push_bounded_key(keys: &mut VecDeque<PathBuf>, key: PathBuf) {
    if let Some(pos) = keys.iter().position(|existing| existing == &key) {
        keys.remove(pos);
    } else if keys.len() >= MAX_ALIASES_PER_REPO + 2 {
        keys.pop_front();
    }
    keys.push_back(key);
}

/// Non-blocking bridge owning [`RepoWatcher`] and [`RepoInspector`] on dedicated std threads
/// so repository discovery, status inspection, and filesystem watching never touch the UI thread.
pub struct GitBridge {
    cmd_tx: Option<SyncSender<GitCommand>>,
    shutdown: Arc<AtomicBool>,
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
        let registry = Arc::new(StdMutex::new(WatchRegistry::default()));

        let cmd_event_tx = event_tx.clone();
        let cmd_shutdown = Arc::clone(&shutdown);
        let cmd_registry = Arc::clone(&registry);
        thread::Builder::new()
            .name("termoth-git-bridge-cmd".to_owned())
            .spawn(move || {
                run_command_loop(watcher, cmd_rx, cmd_event_tx, &cmd_registry, &cmd_shutdown);
            })
            .map_err(|err| GitError::WorkerSpawn(err.to_string()))?;

        let pump_shutdown = Arc::clone(&shutdown);
        let pump_registry = Arc::clone(&registry);
        if let Err(err) = thread::Builder::new()
            .name("termoth-git-bridge-pump".to_owned())
            .spawn(move || {
                run_pump_loop(watch_rx, event_tx, &pump_registry, &pump_shutdown);
            })
        {
            shutdown.store(true, Ordering::Release);
            let _ = cmd_tx.try_send(GitCommand::Shutdown);
            drop(cmd_tx);
            return Err(GitError::WorkerSpawn(err.to_string()));
        }

        Ok((
            Self {
                cmd_tx: Some(cmd_tx),
                shutdown,
            },
            event_rx,
        ))
    }

    /// Registers `dir` for coalesced live git watching and triggers an immediate background snapshot.
    ///
    /// Rejects non-local, relative, UNC/SMB/device, control/Bidi, or redacted paths before any
    /// filesystem inspection occurs.
    pub fn watch_dir(&self, dir: PathBuf) {
        let Some(validated) = dir
            .to_str()
            .and_then(termoth_daemon::normalize_local_cwd)
            .map(PathBuf::from)
        else {
            return;
        };
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.try_send(GitCommand::WatchDir(validated));
        }
    }

    /// Stops watching a previously registered directory.
    pub fn unwatch_dir(&self, dir: PathBuf) {
        let Some(validated) = dir
            .to_str()
            .and_then(termoth_daemon::normalize_local_cwd)
            .map(PathBuf::from)
        else {
            return;
        };
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.try_send(GitCommand::UnwatchDir(validated));
        }
    }

    /// Requests an immediate background refresh for `dir`.
    pub fn refresh_dir(&self, dir: PathBuf) {
        let Some(validated) = dir
            .to_str()
            .and_then(termoth_daemon::normalize_local_cwd)
            .map(PathBuf::from)
        else {
            return;
        };
        if let Some(tx) = self.cmd_tx.as_ref() {
            let _ = tx.try_send(GitCommand::RefreshDir(validated));
        }
    }
}

impl Drop for GitBridge {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.try_send(GitCommand::Shutdown);
        }
        // Detach worker threads so dropping `GitBridge` never blocks the GPUI UI thread.
        // Closing `cmd_tx` wakes `cmd_thread`, which drops `RepoWatcher` and closes `watch_rx`,
        // causing `pump_thread` to exit promptly.
    }
}

fn sanitize_log_path(redactor: Option<&Redactor>, path: &Path) -> String {
    sanitize_display_text_opt(redactor, &path.to_string_lossy(), DEFAULT_MAX_DISPLAY_CHARS)
}

fn sanitize_log_error(redactor: Option<&Redactor>, err: &GitError) -> String {
    sanitize_display_text_opt(redactor, &err.to_string(), DEFAULT_MAX_DISPLAY_CHARS)
}

fn run_command_loop(
    mut watcher: RepoWatcher,
    cmd_rx: mpsc::Receiver<GitCommand>,
    event_tx: async_channel::Sender<GitUiEvent>,
    registry: &StdMutex<WatchRegistry>,
    shutdown: &AtomicBool,
) {
    let inspector = RepoInspector::new();
    let redactor = match Redactor::new() {
        Ok(redactor) => Some(redactor),
        Err(err) => {
            tracing::error!(
                error = %err,
                "failed to initialize git bridge log redactor; git debug logs will fail closed"
            );
            None
        }
    };

    while let Ok(cmd) = cmd_rx.recv() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        match cmd {
            GitCommand::Shutdown => break,
            GitCommand::WatchDir(dir) => {
                if dir
                    .to_str()
                    .and_then(termoth_daemon::normalize_local_cwd)
                    .is_none()
                    || !std::fs::metadata(&dir).is_ok_and(|meta| meta.is_dir())
                {
                    continue;
                }
                let canonical_dir = std::fs::canonicalize(&dir).ok();

                let existing_root = {
                    let mut reg = registry
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(idx) = reg.find_owner_index(&dir, canonical_dir.as_deref()) {
                        reg.touch(idx).map(|entry| {
                            entry.record_alias(dir.clone());
                            if let Some(canon) = canonical_dir.as_ref() {
                                entry.record_alias(canon.clone());
                            }
                            entry.worktree_root.clone()
                        })
                    } else {
                        None
                    }
                };
                if let Some(root) = existing_root {
                    watcher.trigger_refresh(&root);
                    continue;
                }

                match inspector.inspect(&dir) {
                    Ok(snapshot) => {
                        let worktree_root = snapshot.worktree_root.clone();
                        let canonical_worktree_root = std::fs::canonicalize(&worktree_root).ok();

                        let existing_keys = {
                            let mut reg = registry
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if let Some(idx) = reg
                                .find_root_index(&worktree_root, canonical_worktree_root.as_deref())
                            {
                                reg.touch(idx).map(|entry| {
                                    entry.record_alias(dir.clone());
                                    if let Some(canon) = canonical_dir.as_ref() {
                                        entry.record_alias(canon.clone());
                                    }
                                    entry.collect_watch_keys()
                                })
                            } else {
                                None
                            }
                        };

                        if let Some(watch_keys) = existing_keys {
                            let _ = event_tx.try_send(GitUiEvent::Snapshot {
                                watch_keys,
                                canonical_worktree_root,
                                snapshot: Box::new(snapshot),
                            });
                            continue;
                        }

                        // Evict oldest watched repositories before attaching a new OS watch so we
                        // stay strictly within `MAX_WATCHED_REPOS`.
                        let evicted_roots = {
                            let mut reg = registry
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            reg.evict_to_capacity(MAX_WATCHED_REPOS)
                        };
                        for old_root in evicted_roots {
                            if let Err(err) = watcher.unwatch(&old_root) {
                                let safe_path = sanitize_log_path(redactor.as_ref(), &old_root);
                                let safe_err = sanitize_log_error(redactor.as_ref(), &err);
                                tracing::debug!(
                                    path = %safe_path,
                                    error = %safe_err,
                                    "failed to unwatch evicted git worktree"
                                );
                            }
                        }

                        // Only register in `WatchRegistry` and emit the initial snapshot when
                        // `watcher.watch()` succeeds.
                        match watcher.watch(&worktree_root) {
                            Ok(()) => {
                                let mut entry = WatchedRepoEntry::new(
                                    worktree_root,
                                    canonical_worktree_root.clone(),
                                );
                                entry.record_alias(dir);
                                if let Some(canon) = canonical_dir {
                                    entry.record_alias(canon);
                                }
                                let watch_keys = entry.collect_watch_keys();
                                {
                                    let mut reg = registry
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    reg.entries.push_back(entry);
                                }
                                let _ = event_tx.try_send(GitUiEvent::Snapshot {
                                    watch_keys,
                                    canonical_worktree_root,
                                    snapshot: Box::new(snapshot),
                                });
                            }
                            Err(err) => {
                                let safe_path =
                                    sanitize_log_path(redactor.as_ref(), &worktree_root);
                                let safe_err = sanitize_log_error(redactor.as_ref(), &err);
                                tracing::debug!(
                                    path = %safe_path,
                                    error = %safe_err,
                                    "failed to attach filesystem watcher to git worktree"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        let safe_path = sanitize_log_path(redactor.as_ref(), &dir);
                        let safe_err = sanitize_log_error(redactor.as_ref(), &err);
                        tracing::debug!(
                            path = %safe_path,
                            error = %safe_err,
                            "directory is not a git repository or could not be inspected"
                        );
                    }
                }
            }
            GitCommand::UnwatchDir(dir) => {
                let canonical_dir = std::fs::canonicalize(&dir).ok();
                let removed_root = {
                    let mut reg = registry
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    reg.find_root_index(&dir, canonical_dir.as_deref())
                        .and_then(|idx| reg.entries.remove(idx))
                        .map(|entry| entry.worktree_root)
                };
                if let Some(root) = removed_root
                    && let Err(err) = watcher.unwatch(&root)
                {
                    let safe_path = sanitize_log_path(redactor.as_ref(), &root);
                    let safe_err = sanitize_log_error(redactor.as_ref(), &err);
                    tracing::debug!(path = %safe_path, error = %safe_err, "unwatch failed");
                }
            }
            GitCommand::RefreshDir(dir) => {
                let canonical_dir = std::fs::canonicalize(&dir).ok();
                let target = {
                    let reg = registry
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    reg.find_owner_index(&dir, canonical_dir.as_deref())
                        .and_then(|idx| reg.entries.get(idx))
                        .map(|entry| entry.worktree_root.clone())
                }
                .unwrap_or(dir);
                watcher.trigger_refresh(&target);
            }
        }
    }

    drop(watcher);
}

fn run_pump_loop(
    watch_rx: mpsc::Receiver<WatchEvent>,
    event_tx: async_channel::Sender<GitUiEvent>,
    registry: &StdMutex<WatchRegistry>,
    shutdown: &AtomicBool,
) {
    while let Ok(event) = watch_rx.recv() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let ui_event = match event {
            WatchEvent::Snapshot(snapshot) => {
                let canonical_worktree_root = std::fs::canonicalize(&snapshot.worktree_root).ok();
                let watch_keys = {
                    let reg = registry
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    reg.find_root_index(&snapshot.worktree_root, canonical_worktree_root.as_deref())
                        .and_then(|idx| reg.entries.get(idx))
                        .map(WatchedRepoEntry::collect_watch_keys)
                }
                .unwrap_or_else(|| {
                    let mut keys = vec![snapshot.worktree_root.clone()];
                    if let Some(canon) = canonical_worktree_root.as_ref()
                        && canon != &snapshot.worktree_root
                    {
                        keys.push(canon.clone());
                    }
                    keys
                });
                GitUiEvent::Snapshot {
                    watch_keys,
                    canonical_worktree_root,
                    snapshot: Box::new(snapshot),
                }
            }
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

#[cfg(test)]
mod tests {
    use termoth_git::WorktreeKind;

    use super::*;

    fn fake_snapshot(root: &str, branch: &str) -> RepoSnapshot {
        let path = PathBuf::from(root);
        RepoSnapshot {
            repo_root: path.clone(),
            worktree_root: path,
            head_ref: HeadRef::Branch(branch.to_owned()),
            worktree_kind: WorktreeKind::Main,
            worktree_health: WorktreeHealth::NotPresent,
            staged: 0,
            unstaged: 0,
            untracked: 0,
            is_dirty: false,
        }
    }

    #[test]
    fn snapshot_cache_caps_entries_and_resolves_watched_subdirectories() {
        let mut cache = GitSnapshotCache::default();
        for idx in 0..(MAX_WATCHED_REPOS + 10) {
            let root = format!("/repo-{idx}");
            let subdir = PathBuf::from(format!("/repo-{idx}/src"));
            cache.insert(
                vec![PathBuf::from(&root), subdir],
                None,
                fake_snapshot(&root, "main"),
            );
        }

        assert_eq!(cache.len(), MAX_WATCHED_REPOS);
        assert!(cache.lookup(Path::new("/repo-0")).is_none());
        let latest = format!("/repo-{}/src/nested", MAX_WATCHED_REPOS + 9);
        assert_eq!(
            cache
                .lookup(Path::new(&latest))
                .map(|s| format_head_ref(&s.head_ref)),
            Some("main".to_owned())
        );
    }
}
