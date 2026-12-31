use std::ffi::OsStr;
use std::fs;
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

/// Restricts sensitive `gix` config reads (external filters, diff drivers, `core.worktree`,
/// `core.fsmonitor`, `core.attributesFile`, `core.excludesFile`, etc.) to caller-supplied
/// in-memory API/CLI overrides only, ignoring all untrusted repository-local config sections.
fn untrusted_repo_config_filter(meta: &gix::config::file::Metadata) -> bool {
    matches!(
        meta.source,
        gix::config::Source::Api | gix::config::Source::Cli
    )
}

/// Builds the hardened base `gix` open options: isolated permissions (explicitly
/// disabling `include` / `includeIf` config includes), reduced trust, repository-local
/// config section filtering, and explicit overrides for external-command/redirect keys.
fn build_hardened_open_options() -> gix::open::Options {
    let permissions = gix::open::Permissions {
        config: gix::open::permissions::Config {
            includes: false,
            ..gix::open::permissions::Config::isolated()
        },
        ..gix::open::Permissions::isolated()
    };
    gix::open::Options::isolated()
        .permissions(permissions)
        .with_enforced_trust(gix::sec::Trust::Reduced)
        .filter_config_section(untrusted_repo_config_filter)
        .config_overrides([
            "core.attributesFile=",
            "core.excludesFile=",
            "core.fsmonitor=false",
            "diff.external=",
        ])
}

/// Builds isolated, reduced-trust `gix` open options so malicious `.git/config` files
/// cannot execute external commands (`filter.*`, `diff.*.external`, `diff.*.textconv`,
/// `core.fsmonitor`), load arbitrary includes (`include.path` / `includeIf.*`), or
/// redirect paths — including when opening related repositories (main repo, linked
/// worktrees, or submodules).
fn safe_open_options() -> gix::open::Options {
    build_hardened_open_options().configure_related_repository(|_related, _opts| {
        Ok(ControlFlow::Continue(build_hardened_open_options()))
    })
}

pub(crate) fn discover_repo(path: &Path) -> Result<gix::Repository, GitError> {
    let start = if path.is_file() {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    } else if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };

    let (discovered_path, _trust) =
        gix::discover::upwards(start).map_err(|err| GitError::Discover {
            path: path.to_path_buf(),
            detail: err.to_string(),
        })?;
    let (discovered_git_dir, discovered_workdir) =
        discovered_path.into_repository_and_work_tree_directories();

    let mut repo = safe_open_options()
        .discover(start)
        .map_err(|err| GitError::Discover {
            path: path.to_path_buf(),
            detail: err.to_string(),
        })?;
    repo.make_paths_absolute()
        .map_err(|err| GitError::Repository {
            context: "make_paths_absolute",
            detail: err.to_string(),
        })?;

    validate_worktree_containment(&repo, &discovered_git_dir, discovered_workdir.as_deref())?;
    Ok(repo)
}

fn validate_worktree_containment(
    repo: &gix::Repository,
    discovered_git_dir: &Path,
    discovered_workdir: Option<&Path>,
) -> Result<(), GitError> {
    // Freshly initialized non-bare repositories without an index yet can be reported by
    // `gix::discover::upwards` without an explicit workdir even though their git_dir is `.git`.
    let expected_workdir = discovered_workdir.map(Path::to_path_buf).or_else(|| {
        (discovered_git_dir.file_name() == Some(OsStr::new(".git"))).then(|| {
            discovered_git_dir
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf()
        })
    });

    let canon_expected = match expected_workdir.as_deref() {
        Some(expected) => {
            let canon = fs::canonicalize(expected).map_err(|err| GitError::Repository {
                context: "validate_worktree_containment",
                detail: format!("failed to canonicalize discovered repository root: {err}"),
            })?;
            if canon.parent().is_none() {
                return Err(GitError::Repository {
                    context: "validate_worktree_containment",
                    detail: "repository root resolved to filesystem root".to_owned(),
                });
            }
            Some(canon)
        }
        None => None,
    };

    if let Some(actual_workdir) = repo.workdir() {
        let Some(expected_root) = canon_expected.as_deref() else {
            return Err(GitError::Repository {
                context: "validate_worktree_containment",
                detail: "bare repository resolved an unexpected working tree".to_owned(),
            });
        };

        let canon_actual =
            fs::canonicalize(actual_workdir).map_err(|err| GitError::Repository {
                context: "validate_worktree_containment",
                detail: format!("failed to canonicalize working tree: {err}"),
            })?;

        if canon_actual.parent().is_none() || canon_actual != expected_root {
            return Err(GitError::Repository {
                context: "validate_worktree_containment",
                detail: "repository working tree escapes discovered repository root".to_owned(),
            });
        }
    }

    validate_configured_core_worktree(repo, canon_expected.as_deref())?;
    Ok(())
}

/// Rejects repositories whose `.git/config` declares a `core.worktree` pointing outside
/// the discovered repository root (such as `/` or a parent home directory).
fn validate_configured_core_worktree(
    repo: &gix::Repository,
    canon_expected: Option<&Path>,
) -> Result<(), GitError> {
    let Some(raw_worktree) = repo.config_snapshot().string("core.worktree") else {
        return Ok(());
    };

    let Some(expected_root) = canon_expected else {
        return Err(GitError::Repository {
            context: "validate_worktree_containment",
            detail: "bare repository declares untrusted core.worktree redirect".to_owned(),
        });
    };

    let parsed =
        gix::path::from_bstr(raw_worktree.as_bstr()).map_err(|_| GitError::Repository {
            context: "validate_worktree_containment",
            detail: "invalid core.worktree path in repository config".to_owned(),
        })?;
    let resolved = if parsed.is_absolute() {
        parsed.into_owned()
    } else {
        repo.git_dir().join(parsed.as_ref())
    };
    let canon_configured = fs::canonicalize(&resolved).map_err(|_| GitError::Repository {
        context: "validate_worktree_containment",
        detail: "core.worktree path could not be resolved inside repository root".to_owned(),
    })?;

    if canon_configured.parent().is_none() || !canon_configured.starts_with(expected_root) {
        return Err(GitError::Repository {
            context: "validate_worktree_containment",
            detail: "core.worktree escapes discovered repository root".to_owned(),
        });
    }

    Ok(())
}

fn resolve_head_ref(repo: &gix::Repository) -> Result<HeadRef, GitError> {
    let head = repo.head().map_err(|err| GitError::Repository {
        context: "head",
        detail: err.to_string(),
    })?;
    let resolved = match head.detach_repo() {
        gix::HeadOwned::Symbolic(reference) => {
            HeadRef::Branch(reference.name.shorten().to_str_lossy().into_owned())
        }
        gix::HeadOwned::Detached { target, peeled } => {
            HeadRef::Detached(peeled.unwrap_or(target).to_hex().to_string())
        }
        gix::HeadOwned::Unborn(full_name) => {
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
        validate_worktree_containment(&main_repo, main_repo.git_dir(), None)?;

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
