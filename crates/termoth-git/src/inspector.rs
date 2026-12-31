use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use gix::bstr::ByteSlice;
use gix::status::index_worktree::BuiltinSubmoduleStatus;
use gix::status::plumbing::index_as_worktree::EntryStatus;
use gix::status::plumbing::index_as_worktree::traits::FastEq;
use gix::status::plumbing::index_as_worktree_with_renames::{Entry, VisitEntry};

use crate::diff::worktree_diff;
use crate::health::check_worktree_link_health;
use crate::types::{
    DiffOptions, GitError, HeadRef, InspectOptions, RepoSnapshot, WorktreeDiff, WorktreeKind,
};

/// Pure-Rust git repository inspector powered by `gix` (zero `git` subprocesses).
#[derive(Debug, Clone, Default)]
pub struct RepoInspector {
    options: InspectOptions,
}

impl RepoInspector {
    /// Creates an inspector with default bounded status options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an inspector with custom status bounds and traversal options.
    pub fn with_options(options: InspectOptions) -> Self {
        Self { options }
    }

    /// Returns the active inspection options.
    pub fn options(&self) -> &InspectOptions {
        &self.options
    }

    /// Discovers the repository containing `path` and captures a bounded [`RepoSnapshot`].
    pub fn inspect(&self, path: impl AsRef<Path>) -> Result<RepoSnapshot, GitError> {
        let repo = discover_repo(path.as_ref())?;
        let head_ref = resolve_head_ref(&repo)?;
        let (repo_root, worktree_root, worktree_kind) = resolve_roots_and_kind(&repo)?;
        let worktree_health = check_worktree_link_health(&repo_root);
        let (staged, unstaged, untracked) = count_status(&repo, &self.options)?;
        let is_dirty = staged > 0 || unstaged > 0 || untracked > 0;

        Ok(RepoSnapshot {
            repo_root,
            worktree_root,
            head_ref,
            worktree_kind,
            worktree_health,
            staged,
            unstaged,
            untracked,
            is_dirty,
        })
    }

    /// Computes a capped, optionally secret-redacted unified diff for modified
    /// worktree files in the repository containing `path`.
    pub fn diff(
        &self,
        path: impl AsRef<Path>,
        options: &DiffOptions,
    ) -> Result<WorktreeDiff, GitError> {
        worktree_diff(path, options)
    }
}

pub(crate) fn discover_repo(path: &Path) -> Result<gix::Repository, GitError> {
    let start = if path.is_file() {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    let mut repo = gix::discover(start).map_err(|err| GitError::Discover {
        path: path.to_path_buf(),
        detail: err.to_string(),
    })?;
    repo.make_paths_absolute()
        .map_err(|err| GitError::Repository {
            context: "make_paths_absolute",
            detail: err.to_string(),
        })?;
    Ok(repo)
}

fn resolve_head_ref(repo: &gix::Repository) -> Result<HeadRef, GitError> {
    let head = repo.head().map_err(|err| GitError::Repository {
        context: "head",
        detail: err.to_string(),
    })?;
    let resolved = match head.kind {
        gix::head::Kind::Symbolic(reference) => {
            HeadRef::Branch(reference.name.shorten().to_str_lossy().into_owned())
        }
        gix::head::Kind::Detached { target, peeled } => {
            HeadRef::Detached(peeled.unwrap_or(target).to_hex().to_string())
        }
        gix::head::Kind::Unborn(full_name) => {
            let short = full_name.shorten().to_str_lossy().into_owned();
            HeadRef::Unborn((!short.is_empty()).then_some(short))
        }
    };
    Ok(resolved)
}

fn resolve_roots_and_kind(
    repo: &gix::Repository,
) -> Result<(PathBuf, PathBuf, WorktreeKind), GitError> {
    let worktree_root = repo
        .workdir()
        .unwrap_or_else(|| repo.git_dir())
        .to_path_buf();

    if repo.kind() == gix::repository::Kind::LinkedWorkTree {
        let name = repo
            .worktree()
            .and_then(|wt| {
                wt.id()
                    .ok()
                    .flatten()
                    .map(|id| id.to_str_lossy().into_owned())
            })
            .or_else(|| {
                repo.git_dir()
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "linked".to_owned());

        let main_repo = repo.main_repo().map_err(|err| GitError::Repository {
            context: "main_repo",
            detail: err.to_string(),
        })?;
        let repo_root = main_repo
            .workdir()
            .unwrap_or_else(|| main_repo.git_dir())
            .to_path_buf();

        Ok((repo_root, worktree_root, WorktreeKind::Linked { name }))
    } else {
        Ok((worktree_root.clone(), worktree_root, WorktreeKind::Main))
    }
}

fn count_status(
    repo: &gix::Repository,
    options: &InspectOptions,
) -> Result<(u32, u32, u32), GitError> {
    if repo.workdir().is_none() || options.max_status_entries == 0 {
        return Ok((0, 0, 0));
    }

    let limit = options.max_status_entries;
    let index = repo.index_or_empty().map_err(|err| GitError::Repository {
        context: "index_or_empty",
        detail: err.to_string(),
    })?;
    let head_tree_id = repo
        .head_tree_id_or_empty()
        .map_err(|err| GitError::Repository {
            context: "head_tree_id_or_empty",
            detail: err.to_string(),
        })?;

    // Phase 1: staged changes (HEAD tree vs index), strictly capped.
    let mut staged: u32 = 0;
    let mut pathspec = repo
        .pathspec(
            false,
            None::<&str>,
            false,
            &gix::index::State::new(repo.object_hash()),
            gix::worktree::stack::state::attributes::Source::IdMapping,
        )
        .map_err(|err| GitError::Repository {
            context: "tree_index_pathspec",
            detail: err.to_string(),
        })?;

    repo.tree_index_status(
        &head_tree_id,
        &index,
        Some(&mut pathspec),
        gix::status::tree_index::TrackRenames::Disabled,
        |_change, _, _| {
            staged = staged.saturating_add(1);
            if (staged as usize) >= limit {
                Ok(ControlFlow::Break(()))
            } else {
                Ok(ControlFlow::Continue(()))
            }
        },
    )
    .map_err(|err| GitError::Repository {
        context: "tree_index_status",
        detail: err.to_string(),
    })?;

    // Phase 2: unstaged tracked changes + untracked entries (index vs worktree), strictly capped.
    let dirwalk_options = if options.include_untracked {
        let mut opts = repo.dirwalk_options().map_err(|err| GitError::Repository {
            context: "dirwalk_options",
            detail: err.to_string(),
        })?;
        opts.set_empty_patterns_match_prefix(false);
        opts.set_emit_untracked(gix::dir::walk::EmissionMode::CollapseDirectory);
        Some(opts)
    } else {
        None
    };

    let should_interrupt = AtomicBool::new(false);
    let hit_limit = AtomicBool::new(false);
    let mut counter = StatusCounter {
        unstaged: 0,
        untracked: 0,
        limit,
        should_interrupt: &should_interrupt,
        hit_limit: &hit_limit,
    };

    let submodule = BuiltinSubmoduleStatus::new(
        repo.clone().into_sync(),
        gix::status::Submodule::Given {
            ignore: gix::submodule::config::Ignore::Dirty,
            check_dirty: false,
        },
    )
    .map_err(|err| GitError::Repository {
        context: "submodule_status",
        detail: err.to_string(),
    })?;

    let mut progress = gix::progress::Discard;
    let status_res = repo.index_worktree_status(
        &index,
        std::iter::empty::<&gix::bstr::BStr>(),
        &mut counter,
        FastEq,
        submodule,
        &mut progress,
        &should_interrupt,
        gix::status::index_worktree::Options {
            sorting: None,
            dirwalk_options,
            rewrites: None,
            thread_limit: Some(1),
        },
    );

    if let Err(err) = status_res
        && !hit_limit.load(Ordering::Acquire)
    {
        return Err(GitError::Repository {
            context: "index_worktree_status",
            detail: err.to_string(),
        });
    }

    Ok((staged, counter.unstaged, counter.untracked))
}

struct StatusCounter<'a> {
    unstaged: u32,
    untracked: u32,
    limit: usize,
    should_interrupt: &'a AtomicBool,
    hit_limit: &'a AtomicBool,
}

impl<'index> VisitEntry<'index> for StatusCounter<'_> {
    type ContentChange = ();
    type SubmoduleStatus = gix::submodule::Status;

    fn visit_entry(&mut self, entry: Entry<'index, Self::ContentChange, Self::SubmoduleStatus>) {
        if self.hit_limit.load(Ordering::Relaxed) {
            return;
        }
        match entry {
            Entry::Modification { status, .. } => {
                if matches!(status, EntryStatus::NeedsUpdate(_)) {
                    return;
                }
                self.unstaged = self.unstaged.saturating_add(1);
            }
            Entry::DirectoryContents { entry, .. } => {
                if matches!(entry.status, gix::dir::entry::Status::Untracked) {
                    self.untracked = self.untracked.saturating_add(1);
                } else {
                    return;
                }
            }
            Entry::Rewrite { .. } => {
                self.unstaged = self.unstaged.saturating_add(1);
            }
        }

        let seen = (self.unstaged as usize).saturating_add(self.untracked as usize);
        if seen >= self.limit {
            self.hit_limit.store(true, Ordering::Release);
            self.should_interrupt.store(true, Ordering::Release);
        }
    }
}
