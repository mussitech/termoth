use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Hard ceiling on total lines emitted by [`crate::worktree_diff`].
pub const MAX_DIFF_LINES: usize = 2_000;

/// Hard ceiling on total UTF-8 bytes emitted by [`crate::worktree_diff`] (512 KiB).
pub const MAX_DIFF_BYTES: usize = 512 * 1024;

/// Default upper bound on status entries scanned per repository snapshot.
pub const DEFAULT_STATUS_ENTRY_LIMIT: usize = 10_000;

/// Default filesystem event debounce window for [`crate::RepoWatcher`].
pub const DEFAULT_DEBOUNCE_WINDOW: Duration = Duration::from_millis(150);

/// Typed errors returned by `termoth-git` operations.
///
/// Error messages carry paths and diagnostic context only, never raw secret material.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// Failed to discover a git repository from the provided path.
    #[error("failed to discover git repository at '{}': {detail}", path.display())]
    Discover { path: PathBuf, detail: String },

    /// A repository inspection or metadata lookup failed.
    #[error("git repository error ({context}): {detail}")]
    Repository {
        context: &'static str,
        detail: String,
    },

    /// Operation requires a working tree, but the discovered repository is bare.
    #[error("repository at '{}' is bare and has no working tree", path.display())]
    BareRepository { path: PathBuf },

    /// Failed while computing a blob diff for a file.
    #[error("failed to compute diff for '{path}': {detail}")]
    Diff { path: String, detail: String },

    /// Failed to initialize the secret redactor for diff output.
    #[error("failed to initialize diff secret redactor: {0}")]
    Redactor(#[from] termoth_redact::RedactError),

    /// Filesystem watcher setup or update failed.
    #[error("filesystem watcher error: {0}")]
    Watch(#[from] notify::Error),

    /// Underlying filesystem I/O error.
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Failed to spawn a background worker or debouncer thread.
    #[error("failed to spawn background thread: {0}")]
    WorkerSpawn(String),
}

/// Current state of `HEAD` inside a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeadRef {
    /// `HEAD` points symbolically to a born local branch (short name, e.g. `"main"`).
    Branch(String),
    /// `HEAD` is detached at a commit object ID (hex).
    Detached(String),
    /// `HEAD` points to a branch that has no commits yet.
    Unborn(Option<String>),
}

/// Whether the discovered checkout is the main repository checkout or a linked worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeKind {
    /// Main repository worktree (or bare main repository).
    Main,
    /// Linked worktree created via `git worktree add`.
    Linked { name: String },
}

/// Health of `<repo_root>/.worktrees` (including symlinked external worktree volumes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeHealth {
    /// `.worktrees` exists and resolves to a readable directory.
    Healthy,
    /// `.worktrees` is a dangling/unreadable symlink, unmounted volume target, or non-directory.
    UnmountedOrBroken {
        link_path: PathBuf,
        target_path: PathBuf,
    },
    /// `.worktrees` does not exist under the repository root.
    NotPresent,
}

/// Point-in-time pure-Rust snapshot of repository status and worktree health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSnapshot {
    /// Main repository root directory (shared across linked worktrees).
    pub repo_root: PathBuf,
    /// Active working tree root for the inspected path.
    pub worktree_root: PathBuf,
    /// Resolved `HEAD` reference state.
    pub head_ref: HeadRef,
    /// Whether this checkout is main or a linked worktree.
    pub worktree_kind: WorktreeKind,
    /// Health status of `<repo_root>/.worktrees`.
    pub worktree_health: WorktreeHealth,
    /// Number of staged changes (`HEAD` tree vs index), bounded by [`InspectOptions::max_status_entries`].
    pub staged: u32,
    /// Number of unstaged tracked changes (index vs worktree), bounded by [`InspectOptions::max_status_entries`].
    pub unstaged: u32,
    /// Number of untracked entries in the worktree, bounded by [`InspectOptions::max_status_entries`].
    pub untracked: u32,
    /// `true` when any staged, unstaged, or untracked entry is present.
    pub is_dirty: bool,
}

/// Configuration for [`crate::RepoInspector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectOptions {
    /// Maximum status entries counted before interrupting traversal cleanly.
    pub max_status_entries: usize,
    /// Whether untracked files are scanned during status inspection.
    pub include_untracked: bool,
}

impl Default for InspectOptions {
    fn default() -> Self {
        Self {
            max_status_entries: DEFAULT_STATUS_ENTRY_LIMIT,
            include_untracked: true,
        }
    }
}

/// Options controlling [`crate::worktree_diff`].
///
/// Effective `max_lines` and `max_bytes` are always clamped to [`MAX_DIFF_LINES`] and
/// [`MAX_DIFF_BYTES`] so diff output can never exceed the hard safety caps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffOptions {
    /// Maximum number of unified diff lines to emit (clamped to [`MAX_DIFF_LINES`]).
    pub max_lines: usize,
    /// Maximum number of UTF-8 bytes to emit (clamped to [`MAX_DIFF_BYTES`]).
    pub max_bytes: usize,
    /// Symmetrical context lines included around each changed hunk.
    pub context_lines: u32,
    /// Redact secrets via `termoth-redact` before emitting diff lines (defaults to `true`).
    pub redact_secrets: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            max_lines: MAX_DIFF_LINES,
            max_bytes: MAX_DIFF_BYTES,
            context_lines: 3,
            redact_secrets: true,
        }
    }
}

/// A single unified diff hunk for a modified worktree file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    /// 1-based start line in the old (index) file.
    pub old_start: u32,
    /// Number of lines covered in the old (index) file.
    pub old_lines: u32,
    /// 1-based start line in the new (worktree) file.
    pub new_start: u32,
    /// Number of lines covered in the new (worktree) file.
    pub new_lines: u32,
    /// Unified hunk header line (e.g. `@@ -1,3 +1,4 @@`).
    pub header: String,
    /// Prefixed diff lines (`' '`, `'+'`, or `'-'`), without trailing newlines.
    pub lines: Vec<String>,
}

/// Unified diff output for a single tracked worktree file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    /// Repository-relative POSIX-style path of the file.
    pub path: String,
    /// `true` when either side was detected as binary.
    pub is_binary: bool,
    /// Structured unified diff hunks (empty for binary files).
    pub hunks: Vec<DiffHunk>,
}

/// Bounded unified diff across modified tracked files in a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeDiff {
    /// Structured per-file diffs that fit within the line and byte budgets.
    pub files: Vec<FileDiff>,
    /// Combined unified diff text, strictly bounded by `max_lines` and `max_bytes`.
    pub unified_text: String,
    /// Total lines emitted into `unified_text`.
    pub line_count: usize,
    /// Total UTF-8 bytes emitted into `unified_text` (`== unified_text.len()`).
    pub byte_len: usize,
    /// `true` when output was truncated due to line, byte, or file-size limits.
    pub truncated: bool,
    /// Number of modified files completely omitted because limits were reached or exceeded.
    pub omitted_files: usize,
}
