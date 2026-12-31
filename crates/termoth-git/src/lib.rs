#![forbid(unsafe_code)]

//! Pure-Rust git repository intelligence, worktree volume health checks,
//! bounded unified diffs with secret redaction, and coalesced filesystem
//! watching — with zero `git` subprocess storms.

mod diff;
mod health;
mod inspector;
mod types;
mod watcher;

pub use diff::worktree_diff;
pub use health::check_worktree_link_health;
pub use inspector::RepoInspector;
pub use types::{
    DEFAULT_DEBOUNCE_WINDOW, DEFAULT_STATUS_ENTRY_LIMIT, DiffHunk, DiffOptions, FileDiff, GitError,
    HeadRef, InspectOptions, MAX_DIFF_BYTES, MAX_DIFF_LINES, RepoSnapshot, WorktreeDiff,
    WorktreeHealth, WorktreeKind,
};
pub use watcher::{
    DEFAULT_MAX_COALESCE_DELAY, MAX_WATCHED_REPOS, MAX_WORKER_THREADS, RepoWatcher, WatchConfig,
    WatchEvent, WorkerPool, default_worker_threads, should_ignore_path,
};
