use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::types::WorktreeHealth;

/// Checks the health of `<repo_root>/.worktrees`, including symlinked external
/// worktree volumes and broken directory links, without hardcoding OS-specific
/// mount points or volume names.
pub fn check_worktree_link_health(repo_root: &Path) -> WorktreeHealth {
    let link_path = repo_root.join(".worktrees");
    let meta = match fs::symlink_metadata(&link_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return WorktreeHealth::NotPresent,
        Err(_) => {
            return WorktreeHealth::UnmountedOrBroken {
                target_path: link_path.clone(),
                link_path,
            };
        }
    };

    if meta.file_type().is_symlink() {
        let target_path = resolve_link_target(repo_root, &link_path);
        return if is_readable_directory(&link_path) {
            WorktreeHealth::Healthy
        } else {
            WorktreeHealth::UnmountedOrBroken {
                link_path,
                target_path,
            }
        };
    }

    if meta.file_type().is_dir() {
        return if fs::read_dir(&link_path).is_ok() {
            WorktreeHealth::Healthy
        } else {
            // Also handles broken directory junctions on platforms where junctions
            // report `is_dir() == true` instead of `is_symlink() == true`.
            let target_path = resolve_link_target(repo_root, &link_path);
            WorktreeHealth::UnmountedOrBroken {
                link_path,
                target_path,
            }
        };
    }

    WorktreeHealth::UnmountedOrBroken {
        target_path: link_path.clone(),
        link_path,
    }
}

fn resolve_link_target(repo_root: &Path, link_path: &Path) -> PathBuf {
    match fs::read_link(link_path) {
        Ok(raw_target) if raw_target.is_absolute() => raw_target,
        Ok(raw_target) => repo_root.join(raw_target),
        Err(_) => link_path.to_path_buf(),
    }
}

fn is_readable_directory(path: &Path) -> bool {
    matches!(fs::metadata(path), Ok(meta) if meta.is_dir()) && fs::read_dir(path).is_ok()
}
